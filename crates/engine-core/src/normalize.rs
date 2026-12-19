use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable, Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};
use serde::Serialize;

use crate::{DSP_SAMPLES_PER_FRAME, DSP_SAMPLE_RATE_HZ, MAX_RENDER_CHANNELS};

const MAX_RELATIVE_RATIO: f64 = 1.01;
const MAX_CLOCK_DRIFT_RATIO: f64 = 1.0002;
const CLOCK_ESTIMATE_INTERVAL_100NS: u64 = 5_000_000;
const PHASE_CORRECTION_HORIZON_MS: f64 = 2_000.0;
const MAX_CLOCK_GAP_100NS: u64 = 500_000;
const SINC_LENGTH: usize = 64;
const SINC_OVERSAMPLING: usize = 128;
pub const DEFAULT_QUEUE_CAPACITY_FRAMES: usize = DSP_SAMPLES_PER_FRAME * 16;

#[derive(Debug, Clone)]
pub struct NormalizedBlock {
    pub channels: usize,
    pub samples: [[f32; DSP_SAMPLES_PER_FRAME]; MAX_RENDER_CHANNELS],
}

impl NormalizedBlock {
    pub fn silence(channels: usize) -> Result<Self, NormalizerError> {
        validate_channels(channels)?;
        Ok(Self {
            channels,
            samples: [[0.0; DSP_SAMPLES_PER_FRAME]; MAX_RENDER_CHANNELS],
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ClockObservation {
    pub device_position_frames: u64,
    pub qpc_position_100ns: u64,
    pub discontinuity: bool,
    pub timestamp_error: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockUpdate {
    Stable,
    Reanchored,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizerMetrics {
    pub input_rate_hz: u32,
    pub output_rate_hz: u32,
    pub channels: usize,
    pub queue_capacity_frames: usize,
    pub queue_fill_frames: usize,
    pub minimum_queue_fill_frames: usize,
    pub maximum_queue_fill_frames: usize,
    pub input_frames_received: u64,
    pub input_frames_consumed: u64,
    pub output_frames: u64,
    pub output_blocks: u64,
    pub underrun_events: u64,
    pub overflow_events: u64,
    pub dropped_input_frames: u64,
    pub non_finite_samples_replaced: u64,
    pub clock_discontinuities: u64,
    pub clock_updates: u64,
    pub nominal_resample_ratio: f64,
    pub current_resample_ratio: f64,
    pub measured_input_rate_hz: Option<f64>,
    pub measured_drift_ppm: Option<f64>,
    /// Normalized audio timeline minus elapsed QPC time since the active anchor. Positive means ahead.
    pub normalized_time_error_ms: Option<f64>,
}

#[derive(Clone, Copy)]
struct NormalizedTimeAnchor {
    qpc_position_100ns: u64,
    output_timeline_frames: f64,
}

pub struct AdaptiveNormalizer {
    channels: usize,
    nominal_input_rate_hz: u32,
    resampler: Async<f32>,
    queue: InterleavedRing,
    input_scratch: Vec<f32>,
    output_scratch: Vec<f32>,
    clock_anchor: Option<(u64, u64)>,
    time_anchor: Option<NormalizedTimeAnchor>,
    smoothed_input_rate_hz: Option<f64>,
    metrics: NormalizerMetrics,
}

impl AdaptiveNormalizer {
    pub fn new(
        input_rate_hz: u32,
        channels: usize,
        queue_capacity_frames: usize,
    ) -> Result<Self, NormalizerError> {
        validate_channels(channels)?;
        if !(8_000..=384_000).contains(&input_rate_hz) {
            return Err(NormalizerError::UnsupportedInputRate(input_rate_hz));
        }
        if queue_capacity_frames < DSP_SAMPLES_PER_FRAME * 2 {
            return Err(NormalizerError::QueueTooSmall(queue_capacity_frames));
        }

        let nominal_ratio = DSP_SAMPLE_RATE_HZ as f64 / input_rate_hz as f64;
        let parameters = SincInterpolationParameters::new(SINC_LENGTH, WindowFunction::Blackman2)
            .oversampling_factor(SINC_OVERSAMPLING)
            .interpolation(SincInterpolationType::Cubic);
        let resampler = Async::<f32>::new_sinc(
            nominal_ratio,
            MAX_RELATIVE_RATIO,
            &parameters,
            DSP_SAMPLES_PER_FRAME,
            channels,
            FixedAsync::Output,
        )
        .map_err(|error| NormalizerError::CreateResampler(error.to_string()))?;
        let maximum_input_frames = resampler.input_frames_max();
        if queue_capacity_frames < maximum_input_frames {
            return Err(NormalizerError::QueueBelowResamplerInput {
                capacity: queue_capacity_frames,
                required: maximum_input_frames,
            });
        }
        let input_scratch = vec![0.0; maximum_input_frames * channels];
        let output_scratch = vec![0.0; resampler.output_frames_max() * channels];

        Ok(Self {
            channels,
            nominal_input_rate_hz: input_rate_hz,
            resampler,
            queue: InterleavedRing::new(queue_capacity_frames, channels)?,
            input_scratch,
            output_scratch,
            clock_anchor: None,
            time_anchor: None,
            smoothed_input_rate_hz: None,
            metrics: NormalizerMetrics {
                input_rate_hz,
                output_rate_hz: DSP_SAMPLE_RATE_HZ as u32,
                channels,
                queue_capacity_frames,
                queue_fill_frames: 0,
                minimum_queue_fill_frames: queue_capacity_frames,
                maximum_queue_fill_frames: 0,
                input_frames_received: 0,
                input_frames_consumed: 0,
                output_frames: 0,
                output_blocks: 0,
                underrun_events: 0,
                overflow_events: 0,
                dropped_input_frames: 0,
                non_finite_samples_replaced: 0,
                clock_discontinuities: 0,
                clock_updates: 0,
                nominal_resample_ratio: nominal_ratio,
                current_resample_ratio: nominal_ratio,
                measured_input_rate_hz: None,
                measured_drift_ppm: None,
                normalized_time_error_ms: None,
            },
        })
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn input_frames_needed(&self) -> usize {
        self.resampler.input_frames_next()
    }

    pub fn queue_fill_frames(&self) -> usize {
        self.queue.len_frames()
    }

    pub fn push_interleaved(&mut self, input: &[f32]) -> Result<(), NormalizerError> {
        if !input.len().is_multiple_of(self.channels) {
            return Err(NormalizerError::InputNotFrameAligned {
                samples: input.len(),
                channels: self.channels,
            });
        }
        let input_frames = input.len() / self.channels;
        let result = self.queue.push_overwrite(input);
        self.metrics.input_frames_received += input_frames as u64;
        self.metrics.non_finite_samples_replaced += result.non_finite_samples_replaced;
        if result.dropped_frames > 0 {
            self.metrics.overflow_events += 1;
            self.metrics.dropped_input_frames += result.dropped_frames as u64;
        }
        self.update_fill_metrics();
        Ok(())
    }

    pub fn observe_clock(
        &mut self,
        observation: ClockObservation,
    ) -> Result<ClockUpdate, NormalizerError> {
        if observation.timestamp_error || observation.qpc_position_100ns == 0 {
            self.clock_anchor = None;
            self.reset_normalized_time_anchor();
            self.metrics.clock_discontinuities += 1;
            return Ok(ClockUpdate::Stable);
        }

        let Some((anchor_device, anchor_qpc)) = self.clock_anchor else {
            self.clock_anchor = Some((
                observation.device_position_frames,
                observation.qpc_position_100ns,
            ));
            self.update_normalized_time_error(observation.qpc_position_100ns);
            if observation.discontinuity {
                self.metrics.clock_discontinuities += 1;
                return Ok(ClockUpdate::Reanchored);
            }
            return Ok(ClockUpdate::Stable);
        };
        if observation.device_position_frames < anchor_device
            || observation.qpc_position_100ns < anchor_qpc
        {
            self.reanchor_clock(
                observation.device_position_frames,
                observation.qpc_position_100ns,
            );
            return Ok(ClockUpdate::Reanchored);
        }

        let qpc_delta = observation.qpc_position_100ns - anchor_qpc;
        let device_delta = observation.device_position_frames - anchor_device;
        let expected_qpc_delta = u128::from(device_delta).saturating_mul(10_000_000)
            / u128::from(self.nominal_input_rate_hz);
        let expected_qpc_delta = u64::try_from(expected_qpc_delta).unwrap_or(u64::MAX);
        let allowed_drift_100ns = (expected_qpc_delta / 20).max(MAX_CLOCK_GAP_100NS);
        if qpc_delta.abs_diff(expected_qpc_delta) > allowed_drift_100ns {
            self.reanchor_clock(
                observation.device_position_frames,
                observation.qpc_position_100ns,
            );
            return Ok(ClockUpdate::Reanchored);
        }
        if observation.discontinuity && device_delta == 0 {
            self.reanchor_clock(
                observation.device_position_frames,
                observation.qpc_position_100ns,
            );
            return Ok(ClockUpdate::Reanchored);
        }
        self.update_normalized_time_error(observation.qpc_position_100ns);
        if qpc_delta < CLOCK_ESTIMATE_INTERVAL_100NS || device_delta == 0 {
            return Ok(ClockUpdate::Stable);
        }
        let measured_rate = device_delta as f64 * 10_000_000.0 / qpc_delta as f64;
        if !is_plausible_clock_rate(measured_rate, self.nominal_input_rate_hz) {
            self.reanchor_clock(
                observation.device_position_frames,
                observation.qpc_position_100ns,
            );
            return Ok(ClockUpdate::Reanchored);
        }
        // A short measurement window still looks like thousands of ppm of drift when the driver
        // jitters its packet timestamps. Only crystal drift is physically possible, so bound the
        // sample before it reaches the smoothed estimate; the applied ratio is clamped the same way.
        let nominal_rate = f64::from(self.nominal_input_rate_hz);
        let measured_rate = measured_rate.clamp(
            nominal_rate / MAX_CLOCK_DRIFT_RATIO,
            nominal_rate * MAX_CLOCK_DRIFT_RATIO,
        );
        let smoothed_rate = match self.smoothed_input_rate_hz {
            Some(current) => current * 0.8 + measured_rate * 0.2,
            None => measured_rate,
        };
        self.smoothed_input_rate_hz = Some(smoothed_rate);
        // When normalized audio runs ahead of QPC, consume more input per output block.
        // Keep this feedback out of the measured hardware drift.
        let phase_correction = self
            .metrics
            .normalized_time_error_ms
            .map(|error_ms| {
                (error_ms / PHASE_CORRECTION_HORIZON_MS).clamp(
                    1.0 / MAX_CLOCK_DRIFT_RATIO - 1.0,
                    MAX_CLOCK_DRIFT_RATIO - 1.0,
                )
            })
            .unwrap_or(0.0);
        let corrected_rate = smoothed_rate * (1.0 + phase_correction);
        let minimum_ratio = self.metrics.nominal_resample_ratio / MAX_CLOCK_DRIFT_RATIO;
        let maximum_ratio = self.metrics.nominal_resample_ratio * MAX_CLOCK_DRIFT_RATIO;
        let ratio =
            (DSP_SAMPLE_RATE_HZ as f64 / corrected_rate).clamp(minimum_ratio, maximum_ratio);
        self.resampler
            .set_resample_ratio(ratio, true)
            .map_err(|error| NormalizerError::AdjustRatio(error.to_string()))?;

        self.metrics.clock_updates += 1;
        self.metrics.current_resample_ratio = ratio;
        self.metrics.measured_input_rate_hz = Some(smoothed_rate);
        self.metrics.measured_drift_ppm =
            Some((smoothed_rate / self.nominal_input_rate_hz as f64 - 1.0) * 1_000_000.0);
        self.clock_anchor = Some((
            observation.device_position_frames,
            observation.qpc_position_100ns,
        ));
        Ok(ClockUpdate::Stable)
    }

    pub fn process_next(&mut self, output: &mut NormalizedBlock) -> Result<bool, NormalizerError> {
        if output.channels != self.channels {
            return Err(NormalizerError::OutputChannelMismatch {
                expected: self.channels,
                actual: output.channels,
            });
        }
        let input_frames = self.resampler.input_frames_next();
        let output_frames = self.resampler.output_frames_next();
        if output_frames != DSP_SAMPLES_PER_FRAME {
            return Err(NormalizerError::UnexpectedOutputFrames(output_frames));
        }
        if self.queue.len_frames() < input_frames {
            self.metrics.underrun_events += 1;
            for channel in &mut output.samples {
                channel.fill(0.0);
            }
            self.update_fill_metrics();
            return Ok(false);
        }

        self.queue.copy_front(
            input_frames,
            &mut self.input_scratch[..input_frames * self.channels],
        );
        self.output_scratch[..output_frames * self.channels].fill(0.0);
        let input_adapter = InterleavedSlice::new(
            &self.input_scratch[..input_frames * self.channels],
            self.channels,
            input_frames,
        )
        .map_err(|error| NormalizerError::Adapter(error.to_string()))?;
        let mut output_adapter = InterleavedSlice::new_mut(
            &mut self.output_scratch[..output_frames * self.channels],
            self.channels,
            output_frames,
        )
        .map_err(|error| NormalizerError::Adapter(error.to_string()))?;
        let (consumed, written) = self
            .resampler
            .process_into_buffer(&input_adapter, &mut output_adapter, None)
            .map_err(|error| NormalizerError::Process(error.to_string()))?;
        if written != DSP_SAMPLES_PER_FRAME {
            return Err(NormalizerError::UnexpectedOutputFrames(written));
        }
        self.queue.discard(consumed);

        for frame in 0..DSP_SAMPLES_PER_FRAME {
            for channel in 0..self.channels {
                output.samples[channel][frame] =
                    self.output_scratch[frame * self.channels + channel];
            }
        }
        for channel in self.channels..MAX_RENDER_CHANNELS {
            output.samples[channel].fill(0.0);
        }

        self.metrics.input_frames_consumed += consumed as u64;
        self.metrics.output_frames += written as u64;
        self.metrics.output_blocks += 1;
        self.update_fill_metrics();
        Ok(true)
    }

    pub fn metrics(&self) -> &NormalizerMetrics {
        &self.metrics
    }

    // QPC timestamps describe the next packet's first frame. Include all pending input
    // so that a partially filled resampling block does not look like clock drift.
    fn normalized_timeline_frames(&self) -> f64 {
        let input_rate_hz = self
            .smoothed_input_rate_hz
            .unwrap_or(f64::from(self.nominal_input_rate_hz));
        self.metrics.output_frames as f64
            + self.queue.len_frames() as f64 * DSP_SAMPLE_RATE_HZ as f64 / input_rate_hz
    }

    fn reset_normalized_time_anchor(&mut self) {
        self.time_anchor = None;
        self.metrics.normalized_time_error_ms = None;
    }

    fn anchor_normalized_time(&mut self, qpc_position_100ns: u64) {
        if self.metrics.output_blocks == 0 {
            self.reset_normalized_time_anchor();
            return;
        }
        self.time_anchor = Some(NormalizedTimeAnchor {
            qpc_position_100ns,
            output_timeline_frames: self.normalized_timeline_frames(),
        });
        self.metrics.normalized_time_error_ms = Some(0.0);
    }

    fn update_normalized_time_error(&mut self, qpc_position_100ns: u64) {
        if self.metrics.output_blocks == 0 {
            self.reset_normalized_time_anchor();
            return;
        }
        let output_timeline_frames = self.normalized_timeline_frames();
        let Some(anchor) = self.time_anchor else {
            self.anchor_normalized_time(qpc_position_100ns);
            return;
        };
        let Some(elapsed_100ns) = qpc_position_100ns.checked_sub(anchor.qpc_position_100ns) else {
            self.anchor_normalized_time(qpc_position_100ns);
            return;
        };
        let expected_frames = elapsed_100ns as f64 * DSP_SAMPLE_RATE_HZ as f64 / 10_000_000.0;
        let actual_frames = output_timeline_frames - anchor.output_timeline_frames;
        self.metrics.normalized_time_error_ms =
            Some((actual_frames - expected_frames) * 1_000.0 / DSP_SAMPLE_RATE_HZ as f64);
    }

    fn update_fill_metrics(&mut self) {
        let fill = self.queue.len_frames();
        self.metrics.queue_fill_frames = fill;
        self.metrics.minimum_queue_fill_frames = self.metrics.minimum_queue_fill_frames.min(fill);
        self.metrics.maximum_queue_fill_frames = self.metrics.maximum_queue_fill_frames.max(fill);
    }

    fn reanchor_clock(&mut self, device_position_frames: u64, qpc_position_100ns: u64) {
        self.clock_anchor = Some((device_position_frames, qpc_position_100ns));
        self.anchor_normalized_time(qpc_position_100ns);
        self.metrics.clock_discontinuities += 1;
    }
}

fn validate_channels(channels: usize) -> Result<(), NormalizerError> {
    if (1..=MAX_RENDER_CHANNELS).contains(&channels) {
        Ok(())
    } else {
        Err(NormalizerError::UnsupportedChannelCount(channels))
    }
}

fn is_plausible_clock_rate(measured_rate: f64, nominal_rate_hz: u32) -> bool {
    if !measured_rate.is_finite() || nominal_rate_hz == 0 {
        return false;
    }
    let nominal = f64::from(nominal_rate_hz);
    let min_rate = nominal * 0.95;
    let max_rate = nominal * 1.05;
    (min_rate..=max_rate).contains(&measured_rate)
}

struct InterleavedRing {
    data: Vec<f32>,
    capacity_frames: usize,
    channels: usize,
    head_frame: usize,
    len_frames: usize,
}

impl InterleavedRing {
    fn new(capacity_frames: usize, channels: usize) -> Result<Self, NormalizerError> {
        let sample_capacity = capacity_frames
            .checked_mul(channels)
            .ok_or(NormalizerError::QueueSizeOverflow)?;
        Ok(Self {
            data: vec![0.0; sample_capacity],
            capacity_frames,
            channels,
            head_frame: 0,
            len_frames: 0,
        })
    }

    fn len_frames(&self) -> usize {
        self.len_frames
    }

    fn push_overwrite(&mut self, input: &[f32]) -> PushResult {
        let mut input = input;
        let mut input_frames = input.len() / self.channels;
        let mut dropped_frames = 0usize;
        if input_frames > self.capacity_frames {
            let skip_frames = input_frames - self.capacity_frames;
            input = &input[skip_frames * self.channels..];
            input_frames = self.capacity_frames;
            dropped_frames += skip_frames;
        }
        let overflow = self
            .len_frames
            .saturating_add(input_frames)
            .saturating_sub(self.capacity_frames);
        if overflow > 0 {
            self.discard(overflow);
            dropped_frames += overflow;
        }

        let mut non_finite_samples_replaced = 0u64;
        for frame in 0..input_frames {
            let destination_frame =
                (self.head_frame + self.len_frames + frame) % self.capacity_frames;
            let destination_offset = destination_frame * self.channels;
            let source_offset = frame * self.channels;
            for channel in 0..self.channels {
                let sample = input[source_offset + channel];
                if sample.is_finite() {
                    self.data[destination_offset + channel] = sample;
                } else {
                    self.data[destination_offset + channel] = 0.0;
                    non_finite_samples_replaced += 1;
                }
            }
        }
        self.len_frames += input_frames;
        PushResult {
            dropped_frames,
            non_finite_samples_replaced,
        }
    }

    fn copy_front(&self, frames: usize, output: &mut [f32]) {
        debug_assert!(frames <= self.len_frames);
        debug_assert!(output.len() >= frames * self.channels);
        for frame in 0..frames {
            let source_frame = (self.head_frame + frame) % self.capacity_frames;
            let source_offset = source_frame * self.channels;
            let destination_offset = frame * self.channels;
            output[destination_offset..destination_offset + self.channels]
                .copy_from_slice(&self.data[source_offset..source_offset + self.channels]);
        }
    }

    fn discard(&mut self, frames: usize) {
        debug_assert!(frames <= self.len_frames);
        self.head_frame = (self.head_frame + frames) % self.capacity_frames;
        self.len_frames -= frames;
    }
}

struct PushResult {
    dropped_frames: usize,
    non_finite_samples_replaced: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum NormalizerError {
    #[error("normalizer channel count {0} is unsupported")]
    UnsupportedChannelCount(usize),
    #[error("normalizer input rate {0} Hz is unsupported")]
    UnsupportedInputRate(u32),
    #[error("normalizer queue capacity {0} frames is too small")]
    QueueTooSmall(usize),
    #[error("normalizer queue has {capacity} frames but resampler may require {required}")]
    QueueBelowResamplerInput { capacity: usize, required: usize },
    #[error("normalizer queue size overflow")]
    QueueSizeOverflow,
    #[error("{samples} samples are not aligned to {channels} channels")]
    InputNotFrameAligned { samples: usize, channels: usize },
    #[error("create asynchronous resampler: {0}")]
    CreateResampler(String),
    #[error("adjust asynchronous resampler ratio: {0}")]
    AdjustRatio(String),
    #[error("audio adapter error: {0}")]
    Adapter(String),
    #[error("resample audio: {0}")]
    Process(String),
    #[error("normalizer produced {0} frames instead of 480")]
    UnexpectedOutputFrames(usize),
    #[error("output block has {actual} channels; expected {expected}")]
    OutputChannelMismatch { expected: usize, actual: usize },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_48khz_to_fixed_blocks() {
        let mut normalizer =
            AdaptiveNormalizer::new(48_000, 1, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();
        let mut output = NormalizedBlock::silence(1).unwrap();
        let mut blocks = 0;

        for packet in 0..100 {
            let input = (0..DSP_SAMPLES_PER_FRAME)
                .map(|frame| {
                    let sample = packet * DSP_SAMPLES_PER_FRAME + frame;
                    (sample as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.25
                })
                .collect::<Vec<_>>();
            normalizer.push_interleaved(&input).unwrap();
            while normalizer.queue_fill_frames() >= normalizer.input_frames_needed() {
                assert!(normalizer.process_next(&mut output).unwrap());
                blocks += 1;
            }
        }

        assert!(blocks >= 98);
        assert_eq!(normalizer.metrics().overflow_events, 0);
        assert_eq!(normalizer.metrics().output_frames, blocks * 480);
    }

    #[test]
    fn reports_output_underrun() {
        let mut normalizer =
            AdaptiveNormalizer::new(48_000, 1, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();
        let mut output = NormalizedBlock::silence(1).unwrap();

        assert!(!normalizer.process_next(&mut output).unwrap());
        assert_eq!(normalizer.metrics().underrun_events, 1);
    }

    #[test]
    fn estimates_input_clock_rate() {
        let mut normalizer =
            AdaptiveNormalizer::new(48_000, 1, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();
        normalizer
            .observe_clock(ClockObservation {
                device_position_frames: 0,
                qpc_position_100ns: 1_000_000,
                discontinuity: false,
                timestamp_error: false,
            })
            .unwrap();
        normalizer
            .observe_clock(ClockObservation {
                device_position_frames: 48_000,
                qpc_position_100ns: 11_000_000,
                discontinuity: false,
                timestamp_error: false,
            })
            .unwrap();

        assert_eq!(normalizer.metrics().clock_updates, 1);
        assert_eq!(normalizer.metrics().measured_input_rate_hz, Some(48_000.0));
        assert_eq!(normalizer.metrics().measured_drift_ppm, Some(0.0));
    }

    #[test]
    fn discontinuity_reanchors_without_discarding_queued_audio_or_starving_resampler() {
        let mut normalizer =
            AdaptiveNormalizer::new(48_000, 1, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();
        let mut output = NormalizedBlock::silence(1).unwrap();
        let mut blocks = 0;

        // Even if a buggy audio driver sets AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY on every
        // 10 ms packet (480 frames < 512 initial sinc window), the normalizer must preserve
        // queued audio across packets and produce a steady stream of 480-sample blocks.
        for packet in 0..20 {
            let update = normalizer
                .observe_clock(ClockObservation {
                    device_position_frames: packet * 480,
                    qpc_position_100ns: 1_000_000 + packet * 100_000,
                    discontinuity: true,
                    timestamp_error: false,
                })
                .unwrap();
            if packet == 0 {
                assert_eq!(update, ClockUpdate::Reanchored);
            } else {
                assert_eq!(update, ClockUpdate::Stable);
            }
            normalizer
                .push_interleaved(&[0.25; DSP_SAMPLES_PER_FRAME])
                .unwrap();
            while normalizer.queue_fill_frames() >= normalizer.input_frames_needed() {
                assert!(normalizer.process_next(&mut output).unwrap());
                blocks += 1;
            }
        }

        assert!(blocks >= 18);
        assert_eq!(normalizer.metrics().dropped_input_frames, 0);
    }

    #[test]
    fn default_queue_supports_maximum_input_rate() {
        let normalizer =
            AdaptiveNormalizer::new(384_000, 2, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();

        assert!(normalizer.input_frames_needed() <= DEFAULT_QUEUE_CAPACITY_FRAMES);
    }

    #[test]
    fn idle_clock_gap_reanchors_without_discarding_queued_audio_or_corrupting_rate() {
        let mut normalizer =
            AdaptiveNormalizer::new(48_000, 1, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();
        normalizer
            .observe_clock(ClockObservation {
                device_position_frames: 0,
                qpc_position_100ns: 1_000_000,
                discontinuity: false,
                timestamp_error: false,
            })
            .unwrap();
        normalizer
            .push_interleaved(&[0.25; DSP_SAMPLES_PER_FRAME])
            .unwrap();

        let update = normalizer
            .observe_clock(ClockObservation {
                device_position_frames: 480,
                qpc_position_100ns: 4_000_000,
                discontinuity: false,
                timestamp_error: false,
            })
            .unwrap();

        assert_eq!(update, ClockUpdate::Reanchored);
        assert_eq!(normalizer.queue_fill_frames(), DSP_SAMPLES_PER_FRAME);
        assert_eq!(normalizer.metrics().dropped_input_frames, 0);
        assert_eq!(normalizer.metrics().measured_input_rate_hz, None);
    }

    #[test]
    fn timestamp_error_skips_clock_anchor_without_dropping_audio() {
        let mut normalizer =
            AdaptiveNormalizer::new(48_000, 1, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();
        normalizer
            .push_interleaved(&[0.25; DSP_SAMPLES_PER_FRAME])
            .unwrap();

        let update = normalizer
            .observe_clock(ClockObservation {
                device_position_frames: 480,
                qpc_position_100ns: 0,
                discontinuity: false,
                timestamp_error: true,
            })
            .unwrap();

        assert_eq!(update, ClockUpdate::Stable);
        assert_eq!(normalizer.queue_fill_frames(), DSP_SAMPLES_PER_FRAME);
        assert_eq!(normalizer.metrics().dropped_input_frames, 0);
        assert_eq!(normalizer.metrics().normalized_time_error_ms, None);
    }

    #[test]
    fn normalized_time_error_reanchors_after_timestamp_error_and_elapsed_gap() {
        let mut normalizer =
            AdaptiveNormalizer::new(48_000, 1, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();
        let mut block = NormalizedBlock::silence(1).unwrap();
        for packet in 0..80_u64 {
            normalizer
                .observe_clock(ClockObservation {
                    device_position_frames: packet * DSP_SAMPLES_PER_FRAME as u64,
                    qpc_position_100ns: 10_000_000 + packet * 100_000,
                    discontinuity: false,
                    timestamp_error: false,
                })
                .unwrap();
            normalizer
                .push_interleaved(&[0.0; DSP_SAMPLES_PER_FRAME])
                .unwrap();
            while normalizer.queue_fill_frames() >= normalizer.input_frames_needed() {
                assert!(normalizer.process_next(&mut block).unwrap());
            }
        }
        assert!(normalizer.metrics().normalized_time_error_ms.is_some());

        normalizer
            .observe_clock(ClockObservation {
                device_position_frames: 80 * DSP_SAMPLES_PER_FRAME as u64,
                qpc_position_100ns: 0,
                discontinuity: false,
                timestamp_error: true,
            })
            .unwrap();
        assert_eq!(normalizer.metrics().normalized_time_error_ms, None);

        assert_eq!(
            normalizer
                .observe_clock(ClockObservation {
                    device_position_frames: 80 * DSP_SAMPLES_PER_FRAME as u64,
                    qpc_position_100ns: 18_000_000,
                    discontinuity: false,
                    timestamp_error: false,
                })
                .unwrap(),
            ClockUpdate::Stable
        );
        assert_eq!(normalizer.metrics().normalized_time_error_ms, Some(0.0));

        assert_eq!(
            normalizer
                .observe_clock(ClockObservation {
                    device_position_frames: 81 * DSP_SAMPLES_PER_FRAME as u64,
                    qpc_position_100ns: 28_000_000,
                    discontinuity: false,
                    timestamp_error: false,
                })
                .unwrap(),
            ClockUpdate::Reanchored
        );
        assert_eq!(normalizer.metrics().normalized_time_error_ms, Some(0.0));
    }

    fn check_normalized_time(rate: u32, drift_ppm: f64, jitter: impl Fn(u64) -> i64) {
        let mut normalizer =
            AdaptiveNormalizer::new(rate, 1, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();
        let mut block = NormalizedBlock::silence(1).unwrap();
        let packet_frames = rate as usize / 100;
        let samples = vec![0.0; packet_frames];
        let mut timing_anchor: Option<(f64, f64)> = None;
        let mut peak_error_ms = 0.0_f64;
        let mut final_error_ms = 0.0_f64;
        // The packet timestamp describes its first frame, before pushing this packet.
        for packet in 0..=3_000 {
            let elapsed_ms = packet as f64 * 10.0 / (1.0 + drift_ppm * 1e-6);
            let qpc = 10_000_000_i64 + (elapsed_ms * 10_000.0).round() as i64 + jitter(packet);
            let update = normalizer
                .observe_clock(ClockObservation {
                    device_position_frames: packet * packet_frames as u64,
                    qpc_position_100ns: u64::try_from(qpc).unwrap(),
                    discontinuity: false,
                    timestamp_error: false,
                })
                .unwrap();
            assert_eq!(update, ClockUpdate::Stable);
            let output_ms =
                normalizer.metrics().output_frames as f64 * 1_000.0 / DSP_SAMPLE_RATE_HZ as f64;
            let queued_ms = normalizer.queue_fill_frames() as f64 * 1_000.0 / f64::from(rate);
            if normalizer.metrics().output_blocks > 0 {
                let timeline_ms = output_ms + queued_ms;
                let reported_error_ms = normalizer
                    .metrics()
                    .normalized_time_error_ms
                    .expect("processed streams expose normalized time error");
                assert!(
                    reported_error_ms.abs() < 0.5,
                    "{rate} Hz, {drift_ppm} ppm, reported error {reported_error_ms} ms"
                );
                if let Some((anchor_elapsed_ms, anchor_timeline_ms)) = timing_anchor {
                    final_error_ms =
                        timeline_ms - anchor_timeline_ms - (elapsed_ms - anchor_elapsed_ms);
                    peak_error_ms = peak_error_ms.max(final_error_ms.abs());
                } else {
                    timing_anchor = Some((elapsed_ms, timeline_ms));
                }
            }
            let relative_ratio = normalizer.metrics().current_resample_ratio
                / normalizer.metrics().nominal_resample_ratio;
            assert!((relative_ratio - 1.0).abs() <= MAX_CLOCK_DRIFT_RATIO - 1.0 + 1e-9);
            normalizer.push_interleaved(&samples).unwrap();
            while normalizer.queue_fill_frames() >= normalizer.input_frames_needed() {
                assert!(normalizer.process_next(&mut block).unwrap());
            }
        }
        assert_eq!(normalizer.metrics().overflow_events, 0);
        assert!(
            peak_error_ms < 0.5,
            "{rate} Hz, {drift_ppm} ppm, peak {peak_error_ms} ms, end {final_error_ms} ms, estimated {:?} ppm",
            normalizer.metrics().measured_drift_ppm
        );
    }

    #[test]
    fn normalized_time_stays_bounded_across_periodic_timestamp_resets() {
        // A 0.5 microsecond increment per packet wraps every five seconds.
        check_normalized_time(48_000, 0.0, |packet| (5 * (packet % 500)) as i64);
    }

    #[test]
    fn normalized_time_stays_bounded_with_correlated_timestamp_jitter() {
        check_normalized_time(48_000, 0.0, |packet| {
            (2_000.0 * (packet as f64 * 0.07).sin()).round() as i64
        });
    }

    #[test]
    fn normalized_time_tracks_clock_drift_with_alternating_timestamp_jitter() {
        for (rate, drift) in [(44_100, 100.0), (48_000, -100.0)] {
            check_normalized_time(rate, drift, |packet| 2_000 * (packet % 2) as i64);
        }
    }

    #[test]
    fn resample_ratio_adjustment_is_clamped_to_crystal_drift_tolerance() {
        let mut normalizer =
            AdaptiveNormalizer::new(48_000, 1, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();
        normalizer
            .observe_clock(ClockObservation {
                device_position_frames: 0,
                qpc_position_100ns: 1_000_000,
                discontinuity: false,
                timestamp_error: false,
            })
            .unwrap();
        // Simulate 5 ms of WASAPI QPC timestamp jitter over a 500 ms interval (10,000 ppm apparent skew).
        normalizer
            .observe_clock(ClockObservation {
                device_position_frames: 24_000,
                qpc_position_100ns: 6_050_000,
                discontinuity: false,
                timestamp_error: false,
            })
            .unwrap();

        let ratio_deviation = (normalizer.metrics().current_resample_ratio - 1.0).abs();
        assert!(ratio_deviation <= (MAX_CLOCK_DRIFT_RATIO - 1.0) + 1e-9);
    }
}
