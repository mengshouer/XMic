//! Delivery scenarios for the realtime loop's reference scheduler.
//! Exercises queue/timestamp handling and the pinned native AEC without audio devices.

use super::*;
use rtrb::{Consumer, Producer, RingBuffer};
use xmic_engine_core::FrameTimestamp;

const BASE_QPC_100NS: u64 = 10_000_000;
const FRAME_QPC_100NS: u64 = DSP_FRAME_DURATION_MS as u64 * 10_000;
const CAPTURE_OFFSET_MS: u64 = 6;
const WARMUP_BLOCKS: u64 = 40;

fn render_qpc(index: u64) -> u64 {
    BASE_QPC_100NS + index * FRAME_QPC_100NS
}

fn reference_sample(index: u64, sample: usize, channel: usize) -> f32 {
    let value = 0.125 + index as f32 / 10_000.0 + sample as f32 / 1_000_000.0;
    if channel == 0 {
        value
    } else {
        -value
    }
}

fn render_frame(index: u64, channels: usize) -> RenderFrame {
    RenderFrame {
        timestamp: FrameTimestamp {
            device_position_frames: index * DSP_SAMPLES_PER_FRAME as u64,
            qpc_position_100ns: render_qpc(index),
        },
        channels,
        samples: std::array::from_fn(|channel| {
            std::array::from_fn(|sample| reference_sample(index, sample, channel))
        }),
    }
}

struct ReferenceSchedule {
    producer: Producer<RenderFrame>,
    consumer: Consumer<RenderFrame>,
    scheduler: RenderReferenceScheduler,
    channels: usize,
    output: [f32; DSP_SAMPLES_PER_FRAME * MAX_RENDER_CHANNELS],
    underruns: u64,
    late_frames_dropped: u64,
    delay: HostDelayEstimator,
    reset_requests: u64,
}

impl ReferenceSchedule {
    fn new(channels: usize) -> Self {
        let (producer, consumer) = RingBuffer::new(16);
        Self {
            producer,
            consumer,
            scheduler: RenderReferenceScheduler::default(),
            channels,
            output: [0.0; DSP_SAMPLES_PER_FRAME * MAX_RENDER_CHANNELS],
            underruns: 0,
            late_frames_dropped: 0,
            delay: HostDelayEstimator::default(),
            reset_requests: 0,
        }
    }

    fn primed(channels: usize) -> Self {
        let mut schedule = Self::new(channels);
        for index in 0..WARMUP_BLOCKS {
            schedule.deliver(index);
            let observation = schedule.capture(index, &[index]);
            assert_eq!(observation.raw_skew_ms, Some(CAPTURE_OFFSET_MS as f32));
        }
        assert_eq!(
            schedule.delay.current().state,
            CoreDelayCalibrationState::Calibrated
        );
        schedule
    }

    fn with_one_frame_lead() -> Self {
        let mut schedule = Self::new(1);
        let interval = u64::from(STABLE_SUCCESSOR_FRAMES);
        schedule.deliver(0);
        for index in 0..=interval {
            schedule.deliver(index + 1);
            schedule.capture(index, &[index + u64::from(index == interval)]);
        }
        schedule
    }

    fn deliver(&mut self, index: u64) {
        self.producer
            .push(render_frame(index, self.channels))
            .unwrap();
    }

    fn begin_capture(&mut self, capture_qpc: u64) -> u64 {
        self.scheduler
            .begin_capture(capture_qpc, self.consumer.slots(), 0, || {
                self.consumer.pop().ok()
            })
    }

    fn capture(&mut self, index: u64, expected_references: &[u64]) -> HostDelayObservation {
        self.capture_with_phase(index, CAPTURE_OFFSET_MS * 10_000, expected_references)
    }

    fn capture_with_phase(
        &mut self,
        index: u64,
        phase_ticks: u64,
        expected_references: &[u64],
    ) -> HostDelayObservation {
        let unchanged_output = self.output;
        let capture_qpc = render_qpc(index) + phase_ticks;
        let mut delivered = 0;
        let mut latest_qpc = None;
        self.begin_capture(capture_qpc);
        while let RenderReferenceStep::Ready(qpc) = self.scheduler.prepare_next(
            || self.consumer.pop().ok(),
            capture_qpc,
            &mut self.output,
            &mut self.underruns,
            &mut self.late_frames_dropped,
        ) {
            let expected = expected_references[delivered];
            assert_eq!(qpc, render_qpc(expected));
            for sample in 0..DSP_SAMPLES_PER_FRAME {
                for channel in 0..self.channels {
                    assert_eq!(
                        self.output[sample * self.channels + channel],
                        reference_sample(expected, sample, channel),
                    );
                }
            }
            latest_qpc = Some(qpc);
            delivered += 1;
        }
        assert_eq!(delivered, expected_references.len());
        assert_eq!(self.scheduler.capture_has_reference, delivered > 0);
        if delivered == 0 {
            assert_eq!(self.output, unchanged_output);
        }
        let observation = match latest_qpc {
            Some(qpc) => self.delay.observe(capture_qpc, qpc),
            None => self.delay.current(),
        };
        self.reset_requests += u64::from(observation.reset_required);
        observation
    }
}

#[test]
fn on_time_reference_keeps_an_empty_queue_and_stable_delay() {
    for channels in 1..=MAX_RENDER_CHANNELS {
        let mut schedule = ReferenceSchedule::new(channels);
        for index in 0..64 {
            schedule.deliver(index);
            let observation = schedule.capture(index, &[index]);
            assert_eq!(observation.raw_skew_ms, Some(CAPTURE_OFFSET_MS as f32));
            assert_eq!(observation.stream_delay_ms, CAPTURE_OFFSET_MS as i32);
            assert_eq!(schedule.consumer.slots(), 0);
        }
        assert_eq!(schedule.underruns, 0);
        assert_eq!(schedule.reset_requests, 0);
    }
}

#[test]
fn matching_render_and_capture_bursts_preserve_frame_order_and_delay() {
    for channels in 1..=MAX_RENDER_CHANNELS {
        let mut schedule = ReferenceSchedule::new(channels);
        let mut first = 0;
        for burst_size in [1, 4, 2, 5, 3, 6].into_iter().cycle().take(60) {
            let end = first + burst_size;
            for index in first..end {
                schedule.deliver(index);
            }
            for index in first..end {
                let observation = schedule.capture(index, &[index]);
                assert_eq!(observation.raw_skew_ms, Some(CAPTURE_OFFSET_MS as f32));
            }
            first = end;
        }
        assert_eq!(schedule.consumer.slots(), 0);
        assert_eq!(schedule.underruns, 0);
        assert_eq!(schedule.reset_requests, 0);
    }
}

#[test]
fn delayed_render_bursts_skip_only_expired_reference_slots() {
    for channels in 1..=MAX_RENDER_CHANNELS {
        for late_blocks in [1, 3] {
            let mut schedule = ReferenceSchedule::primed(channels);
            let resume_index = WARMUP_BLOCKS + late_blocks;
            for index in WARMUP_BLOCKS..resume_index {
                schedule.capture(index, &[]);
            }
            assert_eq!(schedule.underruns, late_blocks);
            for index in WARMUP_BLOCKS..=resume_index {
                schedule.deliver(index);
            }
            schedule.capture(resume_index, &[resume_index]);
            assert_eq!(schedule.late_frames_dropped, late_blocks);
            for index in resume_index + 1..resume_index + 201 {
                schedule.deliver(index);
                let observation = schedule.capture(index, &[index]);
                assert_eq!(observation.raw_skew_ms, Some(CAPTURE_OFFSET_MS as f32));
                assert_eq!(schedule.consumer.slots(), 0);
            }
            assert_eq!(schedule.underruns, late_blocks);
            assert_eq!(schedule.reset_requests, 0);
        }
    }
}

#[test]
fn repeated_delivery_stalls_replace_only_expired_references() {
    let mut schedule = ReferenceSchedule::primed(2);
    for index in WARMUP_BLOCKS..WARMUP_BLOCKS + 200 {
        if (index - WARMUP_BLOCKS).is_multiple_of(10) {
            schedule.capture(index, &[]);
        } else if (index - WARMUP_BLOCKS - 1).is_multiple_of(10) {
            schedule.deliver(index - 1);
            schedule.deliver(index);
            schedule.capture(index, &[index]);
        } else {
            schedule.deliver(index);
            schedule.capture(index, &[index]);
        }
    }
    assert_eq!(schedule.underruns, 20);
    assert_eq!(schedule.late_frames_dropped, 20);
    assert_eq!(schedule.reset_requests, 0);
}

#[test]
fn permanently_missing_reference_does_not_delay_later_frames() {
    for channels in 1..=MAX_RENDER_CHANNELS {
        let mut schedule = ReferenceSchedule::primed(channels);
        schedule.capture(WARMUP_BLOCKS, &[]);
        for index in WARMUP_BLOCKS + 1..WARMUP_BLOCKS + 201 {
            schedule.deliver(index);
            let observation = schedule.capture(index, &[index]);
            assert_eq!(observation.raw_skew_ms, Some(CAPTURE_OFFSET_MS as f32));
            assert_eq!(observation.stream_delay_ms, CAPTURE_OFFSET_MS as i32);
            assert_eq!(schedule.consumer.slots(), 0);
        }
        assert_eq!(schedule.underruns, 1);
        assert_eq!(schedule.late_frames_dropped, 0);
        assert_eq!(schedule.reset_requests, 0);
    }
}

#[test]
fn future_reference_does_not_force_dropping_the_only_available_late_frame() {
    let mut schedule = ReferenceSchedule::primed(1);
    schedule.capture(WARMUP_BLOCKS, &[]);
    schedule.deliver(WARMUP_BLOCKS);
    schedule.deliver(WARMUP_BLOCKS + 3);
    schedule.capture(WARMUP_BLOCKS + 1, &[WARMUP_BLOCKS]);
    schedule.capture(WARMUP_BLOCKS + 2, &[]);
    schedule.capture(WARMUP_BLOCKS + 3, &[WARMUP_BLOCKS + 3]);
    assert_eq!(schedule.late_frames_dropped, 0);
}

#[test]
fn sustained_late_delivery_keeps_a_reference_available_to_aec() {
    let mut schedule = ReferenceSchedule::primed(1);
    schedule.capture(WARMUP_BLOCKS, &[]);
    for index in WARMUP_BLOCKS + 1..WARMUP_BLOCKS + 100 {
        schedule.deliver(index - 1);
        schedule.capture(index, &[index - 1]);
    }
    assert_eq!(schedule.underruns, 1);
    assert_eq!(schedule.late_frames_dropped, 0);
}

#[test]
fn unavailable_startup_does_not_expire_unanchored_reference_history() {
    let mut schedule = ReferenceSchedule::new(2);
    for index in 0..3 {
        schedule.capture(index, &[]);
    }
    for index in 0..4 {
        schedule.deliver(index);
    }
    schedule.capture(3, &[0, 1, 2, 3]);
    assert_eq!(schedule.underruns, 3);
    assert_eq!(schedule.late_frames_dropped, 0);
}

#[test]
fn timestamp_reanchor_after_unavailability_starts_a_new_reference_deadline() {
    let mut schedule = ReferenceSchedule::primed(1);
    schedule.capture(WARMUP_BLOCKS, &[]);
    schedule.deliver(10);
    schedule.capture(WARMUP_BLOCKS + 1, &[10]);
    schedule.deliver(11);
    schedule.capture(WARMUP_BLOCKS + 2, &[11]);
    assert_eq!(schedule.late_frames_dropped, 0);
}

#[test]
fn device_silence_advances_each_reference_without_an_underrun() {
    for channels in 1..=MAX_RENDER_CHANNELS {
        let mut schedule = ReferenceSchedule::primed(channels);
        for index in WARMUP_BLOCKS..WARMUP_BLOCKS + 60 {
            let mut silent = render_frame(index, channels);
            silent
                .samples
                .iter_mut()
                .for_each(|samples| samples.fill(0.0));
            schedule.producer.push(silent).unwrap();
            schedule.begin_capture(render_qpc(index));
            assert_eq!(
                schedule.scheduler.prepare_next(
                    || schedule.consumer.pop().ok(),
                    render_qpc(index),
                    &mut schedule.output,
                    &mut schedule.underruns,
                    &mut schedule.late_frames_dropped,
                ),
                RenderReferenceStep::Ready(render_qpc(index)),
            );
            assert!(schedule.output[..DSP_SAMPLES_PER_FRAME * channels]
                .iter()
                .all(|sample| *sample == 0.0));
            assert_eq!(
                schedule.scheduler.prepare_next(
                    || schedule.consumer.pop().ok(),
                    render_qpc(index),
                    &mut schedule.output,
                    &mut schedule.underruns,
                    &mut schedule.late_frames_dropped,
                ),
                RenderReferenceStep::Complete,
            );
        }
        assert_eq!(schedule.underruns, 0);
        schedule.deliver(WARMUP_BLOCKS + 60);
        schedule.capture(WARMUP_BLOCKS + 60, &[WARMUP_BLOCKS + 60]);
    }
}

#[test]
fn scheduler_retains_future_reference_without_inserting_silence() {
    let mut schedule = ReferenceSchedule::new(2);
    schedule.deliver(5);
    for index in 0..5 {
        schedule.capture(index, &[]);
    }
    schedule.capture(5, &[5]);
    assert_eq!(schedule.underruns, 0);
}

#[test]
fn future_timestamp_outlier_cannot_block_a_reanchored_render_stream() {
    let mut schedule = ReferenceSchedule::new(2);
    // A stable queued successor puts the last paired reference 1.9076 ms ahead.
    let phase = 80_924;
    let interval = u64::from(STABLE_SUCCESSOR_FRAMES);
    schedule.deliver(0);
    for index in 0..=interval {
        schedule.deliver(index + 1);
        schedule.capture_with_phase(index, phase, &[index + u64::from(index == interval)]);
    }
    assert_eq!(schedule.delay.current().raw_skew_ms, Some(-1.9076));
    let start = interval + 1;
    let mut outlier = render_frame(start + 1, 2);
    outlier.timestamp.qpc_position_100ns += 60 * 10_000_000;
    schedule.producer.push(outlier).unwrap();
    schedule.capture_with_phase(start, phase, &[]);

    let mut dropped = 0;
    let mut previous = render_qpc(start);
    for offset in 1..=1_000 {
        let index = start + offset;
        schedule.deliver(index + 1);
        let capture = render_qpc(index) + phase;
        dropped += schedule.begin_capture(capture);
        let mut received = false;
        while let RenderReferenceStep::Ready(qpc) = schedule.scheduler.prepare_next(
            || schedule.consumer.pop().ok(),
            capture,
            &mut schedule.output,
            &mut schedule.underruns,
            &mut schedule.late_frames_dropped,
        ) {
            assert!(qpc > previous && qpc <= capture + MAX_REFERENCE_LEAD_TICKS);
            previous = qpc;
            received = true;
        }
        if offset >= MAX_RENDER_LEAD_BLOCKS as u64 {
            assert!(received, "no reference at capture {index}");
        }
    }
    assert!(dropped > 0 && dropped <= MAX_RENDER_LEAD_BLOCKS as u64);
    assert_eq!(schedule.underruns, 0);
    assert_eq!(schedule.late_frames_dropped, 0);
}

#[test]
fn burst_preserves_the_pending_reference_and_its_successors() {
    let mut schedule = ReferenceSchedule::new(2);
    schedule.deliver(1);
    schedule.capture(0, &[]);
    for index in 2..=12 {
        schedule.deliver(index);
    }
    for index in 1..=12 {
        schedule.capture(index, &[index]);
    }
    assert_eq!(schedule.underruns, 0);
    assert_eq!(schedule.consumer.slots(), 0);
}

#[test]
fn backlog_trim_counts_only_discarded_heads_and_accounts_for_capture_queue() {
    let mut schedule = ReferenceSchedule::new(1);
    for index in 0..10 {
        schedule.deliver(index);
    }
    let capture = render_qpc(9);
    let dropped = schedule
        .scheduler
        .begin_capture(capture, schedule.consumer.slots(), 9, || {
            schedule.consumer.pop().ok()
        });
    assert_eq!(dropped, 0);
    assert_eq!(schedule.consumer.slots(), 10);
    assert_eq!(schedule.begin_capture(capture), 7);
    schedule.capture_with_phase(9, 0, &[7, 8, 9]);
    assert_eq!(schedule.consumer.slots(), 0);
    assert_eq!(schedule.late_frames_dropped, 0);
}

#[test]
fn scheduler_counts_unavailable_reference_once_without_replaying_audio() {
    let mut scheduler = RenderReferenceScheduler::default();
    let mut output = [0.75; DSP_SAMPLES_PER_FRAME * MAX_RENDER_CHANNELS];
    let mut underruns = 0;
    let mut late_frames_dropped = 0;
    let mut pops = 0;
    for index in 0..3 {
        scheduler.begin_capture(render_qpc(index), 0, 0, || None);
        for _ in 0..2 {
            assert_eq!(
                scheduler.prepare_next(
                    || {
                        pops += 1;
                        None
                    },
                    render_qpc(index),
                    &mut output,
                    &mut underruns,
                    &mut late_frames_dropped,
                ),
                RenderReferenceStep::Complete,
            );
        }
        assert!(!scheduler.capture_has_reference);
    }
    assert_eq!(output, [0.75; DSP_SAMPLES_PER_FRAME * MAX_RENDER_CHANNELS]);
    assert_eq!(pops, 3);
    assert_eq!(underruns, 3);
}

#[test]
fn scheduler_drains_eligible_frames_in_order_and_retains_the_next() {
    let mut schedule = ReferenceSchedule::new(1);
    for index in 0..3 {
        schedule.deliver(index);
    }
    schedule.capture(1, &[0, 1]);
    schedule.capture(2, &[2]);
    assert_eq!(schedule.underruns, 0);
}

#[test]
fn queued_lead_steps_once_per_stable_interval_and_stays_within_fifteen_ms() {
    let interval = u64::from(STABLE_SUCCESSOR_FRAMES);
    for (phase_ticks, max_steps) in [(31_079, 1), (49_999, 1), (50_000, 2), (95_612, 2)] {
        let mut schedule = ReferenceSchedule::new(2);
        for index in 0..5 {
            schedule.deliver(index);
        }
        for index in 0..4 * interval {
            schedule.deliver(index + 5);
            let steps = (index / interval).min(max_steps);
            let observed = schedule.capture_with_phase(index, phase_ticks, &[index + steps]);
            let expected_skew = (phase_ticks as i64 - (steps * FRAME_QPC_100NS) as i64) as f32
                / QPC_UNITS_PER_MILLISECOND;
            assert_eq!(observed.raw_skew_ms, Some(expected_skew));
            assert!(expected_skew >= -15.0);
        }
        assert_eq!(schedule.delay.current().stream_delay_ms, 0);
        assert_eq!(schedule.underruns, 0);
        assert_eq!(schedule.late_frames_dropped, 0);
        assert_eq!(schedule.reset_requests, 0);
    }
}

#[test]
fn a_reference_gap_restarts_successor_qualification() {
    let mut schedule = ReferenceSchedule::new(1);
    let qualification = u64::from(STABLE_SUCCESSOR_FRAMES);
    schedule.deliver(0);
    schedule.deliver(1);
    // Run a shorter burst than the required qualification interval.
    let interrupted_index = qualification / 2;
    for index in 0..interrupted_index {
        if index > 0 {
            schedule.deliver(index + 1);
        }
        schedule.capture(index, &[index]);
    }

    // The queue still contains the current frame. Withhold its successor for one call.
    schedule.capture(interrupted_index, &[interrupted_index]);
    assert_eq!(schedule.scheduler.consecutive_successors, 0);

    schedule.deliver(interrupted_index + 1);
    schedule.deliver(interrupted_index + 2);
    schedule.capture(interrupted_index + 1, &[interrupted_index + 1]);
    assert_eq!(schedule.scheduler.consecutive_successors, 1);
    assert_eq!(schedule.underruns, 0);
    assert_eq!(schedule.late_frames_dropped, 0);
}

#[test]
fn an_empty_queue_uses_previous_coverage_and_requalifies_before_advancing() {
    let mut schedule = ReferenceSchedule::with_one_frame_lead();
    let interval = u64::from(STABLE_SUCCESSOR_FRAMES);
    schedule.capture(interval + 1, &[]);
    assert_eq!(schedule.underruns, 0);
    schedule.deliver(interval + 2);
    for elapsed in 0..=interval {
        let index = interval + 2 + elapsed;
        schedule.deliver(index + 1);
        schedule.capture(index, &[index + u64::from(elapsed == interval)]);
    }
    assert_eq!(schedule.underruns, 0);
    assert_eq!(schedule.late_frames_dropped, 0);
}

#[test]
fn a_render_or_capture_timestamp_jump_cancels_the_lead() {
    let interval = u64::from(STABLE_SUCCESSOR_FRAMES);
    for jump_render in [false, true] {
        let mut schedule = ReferenceSchedule::with_one_frame_lead();
        let next = interval + 2 + u64::from(jump_render);
        schedule.deliver(next);
        // Each case moves one clock off cadence while the next render is in the future.
        let phase = if jump_render {
            CAPTURE_OFFSET_MS * 10_000
        } else {
            0
        };
        schedule.capture_with_phase(interval + 1, phase, &[]);
        schedule.capture(next, &[next]);
        assert_eq!(schedule.underruns, 0);
        assert_eq!(schedule.late_frames_dropped, 0);
    }
}

#[derive(Clone, Copy)]
enum ReferencePattern {
    Continuous,
    TimestampShiftBursts,
    Late { frames: usize },
    Lost { frames: usize },
    Queued { gap: usize },
}

#[derive(Clone, Copy)]
struct ReferenceDisruption {
    phase_ticks: u64,
    phase_samples: usize,
    pattern: ReferencePattern,
    timestamp_shift: Option<(usize, u64)>,
    expected_underruns: u64,
    expected_late_frames_dropped: u64,
}

impl ReferenceDisruption {
    fn continuous() -> Self {
        Self {
            phase_ticks: 67_548,
            phase_samples: 0,
            pattern: ReferencePattern::Continuous,
            timestamp_shift: None,
            expected_underruns: 0,
            expected_late_frames_dropped: 0,
        }
    }

    fn timestamp_shift(blocks: u64) -> Self {
        Self {
            pattern: ReferencePattern::TimestampShiftBursts,
            timestamp_shift: Some((400, blocks)),
            ..Self::continuous()
        }
    }

    fn late(frames: usize) -> Self {
        Self {
            pattern: ReferencePattern::Late { frames },
            expected_underruns: frames as u64,
            expected_late_frames_dropped: frames as u64,
            ..Self::continuous()
        }
    }

    fn lost(frames: usize) -> Self {
        Self {
            pattern: ReferencePattern::Lost { frames },
            expected_underruns: frames as u64,
            ..Self::continuous()
        }
    }

    fn queued(phase_ticks: u64, gap: usize) -> Self {
        let uncovered = gap.saturating_sub(1) as u64;
        Self {
            phase_ticks,
            phase_samples: (phase_ticks * DSP_SAMPLES_PER_FRAME as u64 / FRAME_QPC_100NS) as usize,
            pattern: ReferencePattern::Queued { gap },
            expected_underruns: uncovered,
            expected_late_frames_dropped: uncovered,
            ..Self::continuous()
        }
    }

    fn available(&self, index: usize, next_queued: &mut usize) -> std::ops::Range<usize> {
        match self.pattern {
            ReferencePattern::Queued { gap } => {
                let end = if gap > 0 && index < 400 + gap {
                    (index + 6).min(401)
                } else {
                    index + 6
                };
                let available = *next_queued..end;
                *next_queued = end;
                available
            }
            ReferencePattern::TimestampShiftBursts if index.is_multiple_of(6) => index..index + 6,
            ReferencePattern::TimestampShiftBursts => index..index,
            ReferencePattern::Late { frames } | ReferencePattern::Lost { frames }
                if (400..400 + frames).contains(&index) =>
            {
                index..index
            }
            ReferencePattern::Late { frames } if index == 400 + frames => 400..index + 1,
            _ => index..index + 1,
        }
    }

    fn timestamp_for(&self, render_index: usize, qpc: u64) -> u64 {
        self.timestamp_shift
            .filter(|(start, _)| render_index >= *start)
            .map_or(qpc, |(_, blocks)| {
                qpc.saturating_add(blocks.saturating_mul(FRAME_QPC_100NS))
            })
    }
}

fn native_echo_attenuation(disruption: ReferenceDisruption, echo_delay_ms: usize) -> f64 {
    let native_library = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../artifacts/webrtc/win-x64/xmic_webrtc_dsp.dll");
    assert!(
        native_library.is_file(),
        "locked native DSP artifact is required"
    );
    let mut settings = xmic_engine_protocol::DspSettings::default();
    settings.rnnoise.enabled = false;
    settings.agc2.enabled = false;
    settings.vad_gate.enabled = false;
    let mut processor = DspProcessor::load(&native_library, 1, &settings).unwrap();
    let total_frames = 1_200usize;
    let mut noise_state = 9_371u64;
    let history: Vec<[f32; DSP_SAMPLES_PER_FRAME]> = (0..total_frames + 6)
        .map(|index| {
            std::array::from_fn(|offset| {
                noise_state = noise_state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let noise = (noise_state >> 40) as f32 / 8_388_608.0 - 1.0;
                let time = (index * DSP_SAMPLES_PER_FRAME + offset) as f32 / 48_000.0;
                let envelope = 0.5 + 0.4 * (time * 6.0 * std::f32::consts::TAU).sin();
                noise * envelope * 0.35
            })
        })
        .collect();
    let (mut producer, mut consumer) = RingBuffer::new(16);
    let mut scheduler = RenderReferenceScheduler::default();
    let mut host_delay_estimator = HostDelayEstimator::default();
    let mut reference = [0.0; DSP_SAMPLES_PER_FRAME * MAX_RENDER_CHANNELS];
    let mut output = [0.0; DSP_SAMPLES_PER_FRAME];
    let mut underruns = 0;
    let mut late_frames_dropped = 0;
    let mut raw_energy = 0.0;
    let mut processed_energy = 0.0;
    let mut next_queued = 0;
    let echo_delay_samples = echo_delay_ms * DSP_SAMPLES_PER_FRAME / DSP_FRAME_DURATION_MS;
    let phase_ticks = disruption.phase_ticks;
    let phase_samples = disruption.phase_samples;
    for index in 0..total_frames {
        let available = disruption.available(index, &mut next_queued);
        for (reference_index, samples) in history
            .iter()
            .enumerate()
            .take(available.end)
            .skip(available.start)
        {
            let mut render = render_frame(reference_index as u64, 1);
            render.samples[0] = *samples;
            render.timestamp.qpc_position_100ns =
                disruption.timestamp_for(reference_index, render.timestamp.qpc_position_100ns);
            producer.push(render).unwrap();
        }
        let capture_qpc = render_qpc(index as u64) + phase_ticks;
        let mut latest_reference_qpc = None;
        scheduler.begin_capture(capture_qpc, consumer.slots(), 0, || consumer.pop().ok());
        while let RenderReferenceStep::Ready(selected_qpc) = scheduler.prepare_next(
            || consumer.pop().ok(),
            capture_qpc,
            &mut reference,
            &mut underruns,
            &mut late_frames_dropped,
        ) {
            latest_reference_qpc = Some(selected_qpc);
            processor
                .process_render(&reference[..DSP_SAMPLES_PER_FRAME])
                .unwrap();
        }
        let host_delay = match latest_reference_qpc {
            Some(reference_qpc) => host_delay_estimator.observe(capture_qpc, reference_qpc),
            None => host_delay_estimator.current(),
        };
        let capture: [f32; DSP_SAMPLES_PER_FRAME] = std::array::from_fn(|offset| {
            let position = index * DSP_SAMPLES_PER_FRAME + phase_samples + offset;
            position
                .checked_sub(echo_delay_samples)
                .map_or(0.0, |sample| {
                    history[sample / DSP_SAMPLES_PER_FRAME][sample % DSP_SAMPLES_PER_FRAME] * 0.25
                })
        });
        processor
            .process_capture(&capture, &mut output, host_delay.stream_delay_ms)
            .unwrap();
        if index >= 1_000 {
            raw_energy += capture
                .iter()
                .map(|sample| f64::from(*sample).powi(2))
                .sum::<f64>();
            processed_energy += output
                .iter()
                .map(|sample| f64::from(*sample).powi(2))
                .sum::<f64>();
        }
    }
    assert_eq!(underruns, disruption.expected_underruns);
    assert_eq!(late_frames_dropped, disruption.expected_late_frames_dropped);
    10.0 * (raw_energy / processed_energy.max(f64::MIN_POSITIVE)).log10()
}

#[test]
fn queued_reference_cancels_short_paths_across_capture_phases_and_delivery_gaps() {
    for phase_ticks in [31_079, 67_548, 95_612] {
        for gap in [0, 1, 3] {
            let db = native_echo_attenuation(ReferenceDisruption::queued(phase_ticks, gap), 2);
            eprintln!("phase={phase_ticks} ticks, gap={gap}, attenuation={db:.2} dB");
            assert!(db > 30.0, "phase={phase_ticks}, gap={gap}: {db:.2} dB");
        }
    }
}

#[test]
fn queued_reference_preserves_longer_echo_paths() {
    for phase_ticks in [31_079, 95_612] {
        for delay_ms in [10, 50, 110] {
            let db = native_echo_attenuation(ReferenceDisruption::queued(phase_ticks, 0), delay_ms);
            eprintln!("phase={phase_ticks} ticks, delay={delay_ms} ms, attenuation={db:.2} dB");
            assert!(
                db > 30.0,
                "phase={phase_ticks}, delay={delay_ms} ms: {db:.2} dB"
            );
        }
    }
}

#[test]
fn late_render_delivery_preserves_native_aec_reference_continuity() {
    for echo_delay_ms in [10, 20, 50] {
        let baseline_db = native_echo_attenuation(ReferenceDisruption::continuous(), echo_delay_ms);
        assert!(baseline_db > 13.0, "control needs useful echo cancellation");
        for late_blocks in [1, 3] {
            let delayed_db =
                native_echo_attenuation(ReferenceDisruption::late(late_blocks), echo_delay_ms);
            eprintln!(
                "Native AEC attenuation: echo delay={echo_delay_ms} ms, baseline={baseline_db:.2} dB, {late_blocks} late references={delayed_db:.2} dB"
            );
            assert!(
                delayed_db > 13.0,
                "temporary reference unavailability broke cancellation: {delayed_db:.2} dB"
            );
        }
    }
}

#[test]
fn lost_render_frames_allow_native_aec_to_recover() {
    for lost_frames in [1, 3] {
        let attenuation_db = native_echo_attenuation(ReferenceDisruption::lost(lost_frames), 10);
        eprintln!(
            "Native AEC attenuation after {lost_frames} lost references: {attenuation_db:.2} dB"
        );
        assert!(
            attenuation_db > 13.0,
            "AEC did not recover from reference loss"
        );
    }
}

#[test]
fn timestamp_shift_preserves_native_aec_reference_continuity() {
    let baseline_db = native_echo_attenuation(ReferenceDisruption::timestamp_shift(0), 50);
    let shifted_db = native_echo_attenuation(ReferenceDisruption::timestamp_shift(5), 50);
    eprintln!(
        "Native AEC attenuation: baseline={baseline_db:.2} dB, timestamp shift={shifted_db:.2} dB"
    );
    assert!(
        baseline_db > 13.0,
        "control needs useful echo cancellation: {baseline_db:.2} dB"
    );
    assert!(
        shifted_db > 13.0,
        "timestamp shift broke echo cancellation: {shifted_db:.2} dB"
    );
}
