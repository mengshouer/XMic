use std::{
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle, Thread},
    time::Instant,
};

use rtrb::{Consumer, Producer, RingBuffer};
use windows::Win32::{
    Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Media::Audio::{
        IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
        AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
        AUDCLNT_STREAMFLAGS_NOPERSIST, WAVEFORMATEX,
    },
    System::{
        Com::{CoCreateInstance, CLSCTX_ALL},
        Threading::WaitForSingleObject,
    },
};
use xmic_engine_core::{
    AdaptiveNormalizer, CaptureFrame, ChannelMapper, ClockObservation, ClockUpdate, FrameTimestamp,
    NormalizedBlock, RenderFrame, DEFAULT_QUEUE_CAPACITY_FRAMES, DSP_SAMPLES_PER_FRAME,
    DSP_SAMPLE_RATE_HZ,
};
use xmic_platform_api::{DataFlow, EndpointDescriptor, PlatformError};

use crate::{
    capture::{
        copy_wave_format, flag_is_set, select_endpoint, CoTaskMemWaveFormat, EventHandle,
        MmcssRegistration,
    },
    container_group_id, device_id, friendly_name, join_audio_worker, operation_error,
    smoothed_sample, AudioFormatDescriptor, ComApartment, QpcClock, WORKER_START_TIMEOUT,
};

const SOURCE_RING_BLOCKS: usize = 32;
const EVENT_WAIT_MS: u32 = 100;
/// Reject packet clocks too old to use for device latency or stream alignment.
const MAX_PACKET_LAG_100NS: u64 = 5_000_000;
const MAX_TIMELINE_DRIFT_100NS: u64 = 500_000;
/// Missing audio between two consecutive packets below this threshold is normal timestamp jitter;
/// anything larger means the driver dropped frames without telling us.
const MAX_PACKET_GAP_100NS: u64 = 200_000;
/// The keepalive stream is only refilled from the source worker loop, which may block for
/// `EVENT_WAIT_MS` while loopback is idle. A buffer of several loop iterations keeps the render
/// client from underrunning (and the endpoint from going idle again) between refills.
const KEEPALIVE_BUFFER_DURATION_100NS: i64 = 5_000_000;

#[derive(Debug, Clone)]
pub struct DuplexSourceRequest {
    pub render_endpoint_id: Option<String>,
    pub capture_endpoint_id: Option<String>,
    pub capture_channel: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct SourceStreamInfo {
    pub render_endpoint: EndpointDescriptor,
    pub capture_endpoint: EndpointDescriptor,
    pub render_format: AudioFormatDescriptor,
    pub capture_format: AudioFormatDescriptor,
    pub render_channels: usize,
    pub render_keepalive_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceCountersSnapshot {
    pub render_keepalive_started: bool,
    pub render_blocks: u64,
    pub capture_blocks: u64,
    pub render_overflows: u64,
    pub capture_overflows: u64,
    pub wait_timeouts: u64,
    pub render_wait_timeouts: u64,
    pub capture_wait_timeouts: u64,
    pub data_discontinuities: u64,
    pub non_finite_samples_replaced: u64,
    /// Smoothed age of a capture packet when the WASAPI worker receives it, in 100 ns units. This is
    /// the measured device-to-process latency; 0 means no usable packet timestamp yet.
    pub capture_packet_lag_100ns: u64,
    pub render_drift_ppm_bits: u32,
    pub capture_drift_ppm_bits: u32,
    pub render_time_error_ms_bits: u32,
    pub capture_time_error_ms_bits: u32,
}

impl Default for SourceCountersSnapshot {
    fn default() -> Self {
        Self {
            render_keepalive_started: false,
            render_blocks: 0,
            capture_blocks: 0,
            render_overflows: 0,
            capture_overflows: 0,
            wait_timeouts: 0,
            render_wait_timeouts: 0,
            capture_wait_timeouts: 0,
            data_discontinuities: 0,
            non_finite_samples_replaced: 0,
            capture_packet_lag_100ns: 0,
            render_drift_ppm_bits: f32::NAN.to_bits(),
            capture_drift_ppm_bits: f32::NAN.to_bits(),
            render_time_error_ms_bits: f32::NAN.to_bits(),
            capture_time_error_ms_bits: f32::NAN.to_bits(),
        }
    }
}

impl SourceCountersSnapshot {
    pub fn render_drift_ppm(&self) -> Option<f32> {
        decode_optional_f32(self.render_drift_ppm_bits)
    }

    pub fn capture_drift_ppm(&self) -> Option<f32> {
        decode_optional_f32(self.capture_drift_ppm_bits)
    }

    pub fn render_time_error_ms(&self) -> Option<f32> {
        decode_optional_f32(self.render_time_error_ms_bits)
    }

    pub fn capture_time_error_ms(&self) -> Option<f32> {
        decode_optional_f32(self.capture_time_error_ms_bits)
    }
}

struct SourceCounters {
    render_keepalive_started: AtomicBool,
    render_blocks: AtomicU64,
    capture_blocks: AtomicU64,
    render_overflows: AtomicU64,
    capture_overflows: AtomicU64,
    wait_timeouts: AtomicU64,
    render_wait_timeouts: AtomicU64,
    capture_wait_timeouts: AtomicU64,
    data_discontinuities: AtomicU64,
    non_finite_samples_replaced: AtomicU64,
    capture_packet_lag_100ns: AtomicU64,
    render_drift_ppm_bits: AtomicU32,
    capture_drift_ppm_bits: AtomicU32,
    render_time_error_ms_bits: AtomicU32,
    capture_time_error_ms_bits: AtomicU32,
}

impl Default for SourceCounters {
    fn default() -> Self {
        Self {
            render_keepalive_started: AtomicBool::new(false),
            render_blocks: AtomicU64::new(0),
            capture_blocks: AtomicU64::new(0),
            render_overflows: AtomicU64::new(0),
            capture_overflows: AtomicU64::new(0),
            wait_timeouts: AtomicU64::new(0),
            render_wait_timeouts: AtomicU64::new(0),
            capture_wait_timeouts: AtomicU64::new(0),
            data_discontinuities: AtomicU64::new(0),
            non_finite_samples_replaced: AtomicU64::new(0),
            capture_packet_lag_100ns: AtomicU64::new(0),
            render_drift_ppm_bits: AtomicU32::new(f32::NAN.to_bits()),
            capture_drift_ppm_bits: AtomicU32::new(f32::NAN.to_bits()),
            render_time_error_ms_bits: AtomicU32::new(f32::NAN.to_bits()),
            capture_time_error_ms_bits: AtomicU32::new(f32::NAN.to_bits()),
        }
    }
}

impl SourceCounters {
    fn snapshot(&self) -> SourceCountersSnapshot {
        SourceCountersSnapshot {
            render_keepalive_started: self.render_keepalive_started.load(Ordering::Relaxed),
            render_blocks: self.render_blocks.load(Ordering::Relaxed),
            capture_blocks: self.capture_blocks.load(Ordering::Relaxed),
            render_overflows: self.render_overflows.load(Ordering::Relaxed),
            capture_overflows: self.capture_overflows.load(Ordering::Relaxed),
            wait_timeouts: self.wait_timeouts.load(Ordering::Relaxed),
            render_wait_timeouts: self.render_wait_timeouts.load(Ordering::Relaxed),
            capture_wait_timeouts: self.capture_wait_timeouts.load(Ordering::Relaxed),
            data_discontinuities: self.data_discontinuities.load(Ordering::Relaxed),
            non_finite_samples_replaced: self.non_finite_samples_replaced.load(Ordering::Relaxed),
            capture_packet_lag_100ns: self.capture_packet_lag_100ns.load(Ordering::Relaxed),
            render_drift_ppm_bits: self.render_drift_ppm_bits.load(Ordering::Relaxed),
            capture_drift_ppm_bits: self.capture_drift_ppm_bits.load(Ordering::Relaxed),
            render_time_error_ms_bits: self.render_time_error_ms_bits.load(Ordering::Relaxed),
            capture_time_error_ms_bits: self.capture_time_error_ms_bits.load(Ordering::Relaxed),
        }
    }

    /// Only the capture worker writes this, so a plain load/store pair is enough.
    fn observe_capture_packet_lag(&self, sample_100ns: u64) {
        let previous = self.capture_packet_lag_100ns.load(Ordering::Relaxed);
        self.capture_packet_lag_100ns
            .store(smoothed_sample(previous, sample_100ns), Ordering::Relaxed);
    }

    fn mark_render_keepalive_started(&self) {
        self.render_keepalive_started.store(true, Ordering::Release);
    }

    fn observe_timing_metrics(
        &self,
        flow: DataFlow,
        drift_ppm: Option<f64>,
        time_error_ms: Option<f64>,
    ) {
        let drift_bits = drift_ppm
            .map(|value| (value as f32).to_bits())
            .unwrap_or(f32::NAN.to_bits());
        let time_error_bits = time_error_ms
            .map(|value| (value as f32).to_bits())
            .unwrap_or(f32::NAN.to_bits());
        if flow == DataFlow::Render {
            self.render_drift_ppm_bits
                .store(drift_bits, Ordering::Relaxed);
            self.render_time_error_ms_bits
                .store(time_error_bits, Ordering::Relaxed);
        } else {
            self.capture_drift_ppm_bits
                .store(drift_bits, Ordering::Relaxed);
            self.capture_time_error_ms_bits
                .store(time_error_bits, Ordering::Relaxed);
        }
    }
}

fn decode_optional_f32(bits: u32) -> Option<f32> {
    let value = f32::from_bits(bits);
    value.is_finite().then_some(value)
}

// An unflagged outlier can otherwise anchor every normalized frame to a distant QPC.
// Leave room for device lead and scheduling jitter. Zero means a clock is unavailable.
fn packet_timestamp_out_of_range(packet: u64, now: u64) -> bool {
    packet != 0
        && now != 0
        && (packet.saturating_sub(now) > MAX_TIMELINE_DRIFT_100NS
            || now.saturating_sub(packet) > MAX_PACKET_LAG_100NS)
}

fn packet_gap_is_missing_audio(
    previous_qpc_100ns: u64,
    previous_duration_100ns: u64,
    current_qpc_100ns: u64,
) -> bool {
    previous_qpc_100ns != 0
        && current_qpc_100ns
            > previous_qpc_100ns
                .saturating_add(previous_duration_100ns)
                .saturating_add(MAX_PACKET_GAP_100NS)
}

pub struct DuplexSourceStream {
    info: SourceStreamInfo,
    render_consumer: Consumer<RenderFrame>,
    capture_consumer: Consumer<CaptureFrame>,
    stop: Arc<AtomicBool>,
    counters: Arc<SourceCounters>,
    workers: Vec<JoinHandle<Result<(), PlatformError>>>,
}

impl DuplexSourceStream {
    pub fn info(&self) -> &SourceStreamInfo {
        &self.info
    }

    pub fn pop_render(&mut self) -> Option<RenderFrame> {
        self.render_consumer.pop().ok()
    }

    pub fn pop_capture(&mut self) -> Option<CaptureFrame> {
        self.capture_consumer.pop().ok()
    }

    /// Discards the unused loopback backlog when a processing session reuses its capture stream for
    /// Raw fallback. The fixed ring capacity keeps the drain bounded on the realtime thread.
    pub fn discard_render_backlog(&mut self) {
        for _ in 0..SOURCE_RING_BLOCKS {
            if self.render_consumer.pop().is_err() {
                break;
            }
        }
    }

    /// Render frames already normalized and waiting for the DSP thread, including the next one.
    pub fn render_queue_blocks(&self) -> usize {
        self.render_consumer.slots()
    }

    /// Capture frames already normalized and waiting for the DSP thread, including the next one.
    pub fn capture_queue_blocks(&self) -> usize {
        self.capture_consumer.slots()
    }

    pub fn counters(&self) -> SourceCountersSnapshot {
        self.counters.snapshot()
    }

    pub fn worker_finished(&self) -> bool {
        self.workers.iter().any(JoinHandle::is_finished)
    }

    /// Raw fallback may keep a healthy capture worker even after its now-unused loopback worker
    /// exits. Successful construction always stores render first and capture second.
    pub fn capture_worker_finished(&self) -> bool {
        self.workers.get(1).is_none_or(JoinHandle::is_finished)
    }

    pub fn stop(mut self) -> Result<(), PlatformError> {
        self.request_stop();
        self.join_audio_workers()
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    fn join_audio_workers(&mut self) -> Result<(), PlatformError> {
        join_source_workers(self.workers.drain(..))
    }
}

fn join_source_workers(
    workers: impl IntoIterator<Item = JoinHandle<Result<(), PlatformError>>>,
) -> Result<(), PlatformError> {
    let mut first_error = None;
    for worker in workers {
        let result = join_audio_worker(worker).and_then(|result| result);
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

impl Drop for DuplexSourceStream {
    fn drop(&mut self) {
        self.request_stop();
        let _ = self.join_audio_workers();
    }
}

pub fn start_duplex_source(
    request: DuplexSourceRequest,
) -> Result<DuplexSourceStream, PlatformError> {
    let (render_producer, render_consumer) = RingBuffer::new(SOURCE_RING_BLOCKS);
    let (capture_producer, capture_consumer) = RingBuffer::new(SOURCE_RING_BLOCKS);
    let stop = Arc::new(AtomicBool::new(false));
    let counters = Arc::new(SourceCounters::default());
    let wake_thread = thread::current();

    let render_worker = spawn_source_worker(
        SourceWorkerRequest {
            flow: DataFlow::Render,
            endpoint_id: request.render_endpoint_id,
            capture_channel: None,
        },
        FrameProducer::Render(render_producer),
        Arc::clone(&stop),
        Arc::clone(&counters),
        wake_thread.clone(),
    );
    let capture_worker = spawn_source_worker(
        SourceWorkerRequest {
            flow: DataFlow::Capture,
            endpoint_id: request.capture_endpoint_id,
            capture_channel: request.capture_channel,
        },
        FrameProducer::Capture(capture_producer),
        Arc::clone(&stop),
        Arc::clone(&counters),
        wake_thread,
    );

    let startup_deadline = Instant::now() + WORKER_START_TIMEOUT;
    let render_ready = match receive_source_ready(&render_worker.ready, startup_deadline, "render")
    {
        Ok(ready) => ready,
        Err(error) => {
            stop.store(true, Ordering::Release);
            let _ = render_worker.handle.join();
            let _ = capture_worker.handle.join();
            return Err(error);
        }
    };
    let capture_ready =
        match receive_source_ready(&capture_worker.ready, startup_deadline, "capture") {
            Ok(ready) => ready,
            Err(error) => {
                stop.store(true, Ordering::Release);
                let _ = render_worker.handle.join();
                let _ = capture_worker.handle.join();
                return Err(error);
            }
        };
    let workers = vec![render_worker.handle, capture_worker.handle];
    let info = match (render_ready, capture_ready) {
        (Ok(render), Ok(capture)) => SourceStreamInfo {
            render_endpoint: render.endpoint,
            capture_endpoint: capture.endpoint,
            render_format: render.format,
            capture_format: capture.format,
            render_channels: render.output_channels,
            render_keepalive_active: render.keepalive_active,
        },
        (render, capture) => {
            stop.store(true, Ordering::Release);
            for worker in workers {
                let _ = worker.join();
            }
            return Err(PlatformError::Operation(
                render.err().or_else(|| capture.err()).unwrap_or_else(|| {
                    "WASAPI source preparation failed without an error".to_owned()
                }),
            ));
        }
    };

    Ok(DuplexSourceStream {
        info,
        render_consumer,
        capture_consumer,
        stop,
        counters,
        workers,
    })
}

#[derive(Debug, Clone)]
pub struct CaptureSourceRequest {
    pub capture_endpoint_id: Option<String>,
    pub capture_channel: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct CaptureSourceInfo {
    pub capture_endpoint: EndpointDescriptor,
    pub capture_format: AudioFormatDescriptor,
}

/// Capture without the loopback render stream. Forwarding the unprocessed microphone has no echo
/// canceller to feed, so opening the render endpoint would cost a WASAPI thread and a resampler for
/// audio nobody reads.
pub struct CaptureSourceStream {
    info: CaptureSourceInfo,
    capture_consumer: Consumer<CaptureFrame>,
    stop: Arc<AtomicBool>,
    counters: Arc<SourceCounters>,
    worker: Option<JoinHandle<Result<(), PlatformError>>>,
}

impl CaptureSourceStream {
    pub fn info(&self) -> &CaptureSourceInfo {
        &self.info
    }

    pub fn pop_capture(&mut self) -> Option<CaptureFrame> {
        self.capture_consumer.pop().ok()
    }

    /// Capture frames already normalized and waiting for the reader, including the next one.
    pub fn capture_queue_blocks(&self) -> usize {
        self.capture_consumer.slots()
    }

    pub fn counters(&self) -> SourceCountersSnapshot {
        self.counters.snapshot()
    }

    pub fn worker_finished(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }

    pub fn stop(mut self) -> Result<(), PlatformError> {
        self.request_stop();
        self.join_audio_worker()
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    fn join_audio_worker(&mut self) -> Result<(), PlatformError> {
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        join_audio_worker(worker)?
    }
}

impl Drop for CaptureSourceStream {
    fn drop(&mut self) {
        self.request_stop();
        let _ = self.join_audio_worker();
    }
}

pub fn start_capture_source(
    request: CaptureSourceRequest,
) -> Result<CaptureSourceStream, PlatformError> {
    let (capture_producer, capture_consumer) = RingBuffer::new(SOURCE_RING_BLOCKS);
    let stop = Arc::new(AtomicBool::new(false));
    let counters = Arc::new(SourceCounters::default());

    let capture_worker = spawn_source_worker(
        SourceWorkerRequest {
            flow: DataFlow::Capture,
            endpoint_id: request.capture_endpoint_id,
            capture_channel: request.capture_channel,
        },
        FrameProducer::Capture(capture_producer),
        Arc::clone(&stop),
        Arc::clone(&counters),
        thread::current(),
    );

    let ready = receive_source_ready(
        &capture_worker.ready,
        Instant::now() + WORKER_START_TIMEOUT,
        "capture",
    );
    let prepared = match ready {
        Ok(prepared) => prepared,
        Err(error) => {
            stop.store(true, Ordering::Release);
            let _ = capture_worker.handle.join();
            return Err(error);
        }
    };
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            stop.store(true, Ordering::Release);
            let _ = capture_worker.handle.join();
            return Err(PlatformError::Operation(error));
        }
    };

    Ok(CaptureSourceStream {
        info: CaptureSourceInfo {
            capture_endpoint: prepared.endpoint,
            capture_format: prepared.format,
        },
        capture_consumer,
        stop,
        counters,
        worker: Some(capture_worker.handle),
    })
}

fn receive_source_ready(
    receiver: &mpsc::Receiver<Result<PreparedSourceInfo, String>>,
    deadline: Instant,
    flow: &str,
) -> Result<Result<PreparedSourceInfo, String>, PlatformError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    match receiver.recv_timeout(remaining) {
        Ok(ready) => Ok(ready),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(PlatformError::Operation(format!(
            "WASAPI {flow} preparation timed out after 5 seconds"
        ))),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(PlatformError::WorkerStopped),
    }
}

struct SpawnedSourceWorker {
    ready: mpsc::Receiver<Result<PreparedSourceInfo, String>>,
    handle: JoinHandle<Result<(), PlatformError>>,
}

fn spawn_source_worker(
    request: SourceWorkerRequest,
    producer: FrameProducer,
    stop: Arc<AtomicBool>,
    counters: Arc<SourceCounters>,
    wake_thread: Thread,
) -> SpawnedSourceWorker {
    let (ready_tx, ready) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || {
        let mut com_guard = None;
        let prepared = match ComApartment::initialize_mta() {
            Ok(com) => {
                com_guard = Some(com);
                prepare_source(request, producer, counters, wake_thread)
            }
            Err(error) => Err(error),
        };
        let ready_message = prepared
            .as_ref()
            .map(PreparedSource::info)
            .map_err(ToString::to_string);
        let _ = ready_tx.send(ready_message);
        let _com_guard = com_guard;
        run_source(prepared?, &stop)
    });
    SpawnedSourceWorker { ready, handle }
}

#[derive(Debug)]
struct SourceWorkerRequest {
    flow: DataFlow,
    endpoint_id: Option<String>,
    capture_channel: Option<usize>,
}

#[derive(Debug, Clone)]
struct PreparedSourceInfo {
    endpoint: EndpointDescriptor,
    format: AudioFormatDescriptor,
    output_channels: usize,
    keepalive_active: bool,
}

enum FrameProducer {
    Render(Producer<RenderFrame>),
    Capture(Producer<CaptureFrame>),
}

struct PreparedSource {
    client: IAudioClient,
    capture_client: IAudioCaptureClient,
    keepalive: Option<SilentRenderKeepalive>,
    event: EventHandle,
    endpoint: EndpointDescriptor,
    format: AudioFormatDescriptor,
    endpoint_buffer_frames: usize,
    mapper: ChannelMapper,
    normalizer: AdaptiveNormalizer,
    decoded: Vec<f32>,
    mapped: Vec<f32>,
    normalized: NormalizedBlock,
    timeline: OutputTimeline,
    clock: QpcClock,
    producer: FrameProducer,
    counters: Arc<SourceCounters>,
    wake_thread: Thread,
    received_packet: bool,
    idle_since_last_packet: bool,
    synthetic_device_frames: u64,
    last_packet_qpc_position_100ns: u64,
    last_packet_duration_100ns: u64,
    timestamp_gap_unknown: bool,
    last_timestamp_error: bool,
}

/// Keeps the Windows audio engine pumping loopback packets at a steady hardware clock rate even when
/// no other application is actively playing audio on the selected render endpoint.
struct SilentRenderKeepalive {
    client: IAudioClient,
    render_client: IAudioRenderClient,
    buffer_frames: u32,
}

impl SilentRenderKeepalive {
    fn new(device: &IMMDevice, mix_format: *const WAVEFORMATEX) -> Option<Self> {
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_NOPERSIST,
                    KEEPALIVE_BUFFER_DURATION_100NS,
                    0,
                    mix_format,
                    None,
                )
                .ok()?;
            let buffer_frames = client.GetBufferSize().ok()?;
            let render_client: IAudioRenderClient = client.GetService().ok()?;
            let keepalive = Self {
                client,
                render_client,
                buffer_frames,
            };
            keepalive.fill_silent();
            Some(keepalive)
        }
    }

    fn start(&self) -> bool {
        unsafe { self.client.Start().is_ok() }
    }

    fn stop(&self) {
        let _ = unsafe { self.client.Stop() };
    }

    fn fill_silent(&self) {
        unsafe {
            let Ok(padding) = self.client.GetCurrentPadding() else {
                return;
            };
            let available = self.buffer_frames.saturating_sub(padding);
            if available == 0 {
                return;
            }
            if self.render_client.GetBuffer(available).is_ok() {
                let _ = self
                    .render_client
                    .ReleaseBuffer(available, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
            }
        }
    }
}

impl PreparedSource {
    fn info(&self) -> PreparedSourceInfo {
        PreparedSourceInfo {
            endpoint: self.endpoint.clone(),
            format: self.format.clone(),
            output_channels: self.mapper.output_channels(),
            keepalive_active: self.keepalive.is_some(),
        }
    }
}

fn prepare_source(
    request: SourceWorkerRequest,
    producer: FrameProducer,
    counters: Arc<SourceCounters>,
    wake_thread: Thread,
) -> Result<PreparedSource, PlatformError> {
    let enumerator: IMMDeviceEnumerator = unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|error| operation_error("create MMDeviceEnumerator", error))?
    };
    let device = select_endpoint(&enumerator, request.flow, request.endpoint_id.as_deref())?;
    let endpoint = EndpointDescriptor {
        platform: "windows".to_owned(),
        id: device_id(&device)?,
        group_id: container_group_id(&device),
        friendly_name: friendly_name(&device)?,
        flow: request.flow,
        default_roles: Vec::new(),
    };
    let client: IAudioClient = unsafe {
        device
            .Activate(CLSCTX_ALL, None)
            .map_err(|error| operation_error("activate WASAPI source client", error))?
    };
    let mix_format = CoTaskMemWaveFormat::new(unsafe {
        client
            .GetMixFormat()
            .map_err(|error| operation_error("read source mix format", error))?
    })?;
    let format = unsafe { copy_wave_format(mix_format.as_ptr())? };
    let event = EventHandle::new()?;
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_NOPERSIST
        | if request.flow == DataFlow::Render {
            AUDCLNT_STREAMFLAGS_LOOPBACK
        } else {
            0
        };
    unsafe {
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                0,
                0,
                mix_format.as_ptr(),
                None,
            )
            .map_err(|error| operation_error("initialize shared WASAPI source", error))?;
        client
            .SetEventHandle(event.raw())
            .map_err(|error| operation_error("set WASAPI source event", error))?;
    }
    let endpoint_buffer_frames = unsafe {
        client
            .GetBufferSize()
            .map_err(|error| operation_error("read source buffer size", error))?
    } as usize;
    let capture_client: IAudioCaptureClient = unsafe {
        client
            .GetService()
            .map_err(|error| operation_error("get IAudioCaptureClient", error))?
    };
    let input_channels = format.channels as usize;
    let mapper = match request.flow {
        DataFlow::Render => ChannelMapper::render(input_channels, format.channel_mask),
        DataFlow::Capture => match request.capture_channel {
            Some(channel) => ChannelMapper::capture(input_channels, channel),
            None => ChannelMapper::capture_auto(input_channels),
        },
    }
    .map_err(|error| PlatformError::Operation(format!("configure channel mapping: {error}")))?;
    let output_channels = mapper.output_channels();
    let normalizer = AdaptiveNormalizer::new(
        format.sample_rate_hz,
        output_channels,
        DEFAULT_QUEUE_CAPACITY_FRAMES,
    )
    .map_err(|error| PlatformError::Operation(format!("create source normalizer: {error}")))?;
    let decoded_samples = endpoint_buffer_frames
        .checked_mul(input_channels)
        .ok_or_else(|| PlatformError::Operation("source decode buffer overflow".to_owned()))?;
    let mapped_samples = endpoint_buffer_frames
        .checked_mul(output_channels)
        .ok_or_else(|| PlatformError::Operation("source map buffer overflow".to_owned()))?;
    let keepalive = (request.flow == DataFlow::Render)
        .then(|| SilentRenderKeepalive::new(&device, mix_format.as_ptr()))
        .flatten();

    Ok(PreparedSource {
        client,
        capture_client,
        keepalive,
        event,
        endpoint,
        format,
        endpoint_buffer_frames,
        mapper,
        normalizer,
        decoded: vec![0.0; decoded_samples],
        mapped: vec![0.0; mapped_samples],
        normalized: NormalizedBlock::silence(output_channels)
            .map_err(|error| PlatformError::Operation(error.to_string()))?,
        timeline: OutputTimeline::default(),
        clock: QpcClock::new()?,
        producer,
        counters,
        wake_thread,
        received_packet: false,
        idle_since_last_packet: false,
        synthetic_device_frames: 0,
        last_packet_qpc_position_100ns: 0,
        last_packet_duration_100ns: 0,
        timestamp_gap_unknown: false,
        last_timestamp_error: false,
    })
}

fn run_source(mut prepared: PreparedSource, stop: &AtomicBool) -> Result<(), PlatformError> {
    let _mmcss = MmcssRegistration::register()?;
    if let Some(keepalive) = &prepared.keepalive {
        if keepalive.start() {
            prepared.counters.mark_render_keepalive_started();
        }
    }
    if let Err(error) = unsafe {
        prepared
            .client
            .Start()
            .map_err(|error| operation_error("start WASAPI source", error))
    } {
        if let Some(keepalive) = &prepared.keepalive {
            keepalive.stop();
        }
        return Err(error);
    }
    let run_result = (|| {
        while !stop.load(Ordering::Acquire) {
            if let Some(keepalive) = &prepared.keepalive {
                keepalive.fill_silent();
            }
            let wait_result = unsafe { WaitForSingleObject(prepared.event.raw(), EVENT_WAIT_MS) };
            if wait_result == WAIT_OBJECT_0 {
                drain_source_packets(&mut prepared)?;
            } else if wait_result == WAIT_TIMEOUT {
                prepared.idle_since_last_packet = true;
                prepared
                    .counters
                    .wait_timeouts
                    .fetch_add(1, Ordering::Relaxed);
                match prepared.producer {
                    FrameProducer::Render(_) => {
                        prepared
                            .counters
                            .render_wait_timeouts
                            .fetch_add(1, Ordering::Relaxed);
                    }
                    FrameProducer::Capture(_) => {
                        prepared
                            .counters
                            .capture_wait_timeouts
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
            } else if wait_result == WAIT_FAILED {
                return Err(operation_error(
                    "wait for WASAPI source event",
                    windows::core::Error::from_thread(),
                ));
            } else {
                return Err(PlatformError::Operation(format!(
                    "unexpected WASAPI source wait result: {}",
                    wait_result.0
                )));
            }
        }
        Ok(())
    })();
    let stop_result = unsafe {
        prepared
            .client
            .Stop()
            .map_err(|error| operation_error("stop WASAPI source", error))
    };
    if let Some(keepalive) = &prepared.keepalive {
        keepalive.stop();
    }
    run_result?;
    stop_result
}

fn drain_source_packets(prepared: &mut PreparedSource) -> Result<(), PlatformError> {
    loop {
        let next_frames = unsafe {
            prepared
                .capture_client
                .GetNextPacketSize()
                .map_err(|error| operation_error("read streaming WASAPI packet size", error))?
        };
        if next_frames == 0 {
            return Ok(());
        }

        let mut source = null_mut();
        let mut frame_count = 0u32;
        let mut flags = 0u32;
        let mut device_position = 0u64;
        let mut qpc_position = 0u64;
        unsafe {
            prepared
                .capture_client
                .GetBuffer(
                    &mut source,
                    &mut frame_count,
                    &mut flags,
                    Some(&mut device_position),
                    Some(&mut qpc_position),
                )
                .map_err(|error| operation_error("acquire streaming WASAPI packet", error))?;
        }
        let packet_result =
            process_source_packet(prepared, source, frame_count as usize, flags, qpc_position);
        let release_result = unsafe {
            prepared
                .capture_client
                .ReleaseBuffer(frame_count)
                .map_err(|error| operation_error("release streaming WASAPI packet", error))
        };
        packet_result?;
        release_result?;
    }
}

fn process_source_packet(
    prepared: &mut PreparedSource,
    source: *mut u8,
    frame_count: usize,
    flags: u32,
    qpc_position: u64,
) -> Result<(), PlatformError> {
    if frame_count > prepared.endpoint_buffer_frames {
        return Err(PlatformError::Operation(format!(
            "WASAPI source packet has {frame_count} frames; buffer supports {}",
            prepared.endpoint_buffer_frames
        )));
    }
    let input_samples = frame_count * prepared.format.channels as usize;
    let decoded = &mut prepared.decoded[..input_samples];
    let silent = flag_is_set(flags, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
    if silent {
        decoded.fill(0.0);
    } else {
        if source.is_null() {
            return Err(PlatformError::Operation(
                "WASAPI returned a null streaming buffer without the silent flag".to_owned(),
            ));
        }
        let byte_count = frame_count * prepared.format.block_align as usize;
        let bytes = unsafe { std::slice::from_raw_parts(source, byte_count) };
        let replaced = prepared
            .format
            .decode_interleaved_f32_into(bytes, decoded)?;
        prepared
            .counters
            .non_finite_samples_replaced
            .fetch_add(replaced, Ordering::Relaxed);
    }

    let mapped_samples = frame_count * prepared.mapper.output_channels();
    prepared
        .mapper
        .map_interleaved(decoded, &mut prepared.mapped[..mapped_samples])
        .map_err(|error| PlatformError::Operation(format!("map source packet: {error}")))?;
    let raw_discontinuity = flag_is_set(flags, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32);
    let now_100ns = prepared.clock.now_100ns();
    let timestamp_error = flag_is_set(flags, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32)
        || packet_timestamp_out_of_range(qpc_position, now_100ns);
    let is_first_packet = !prepared.received_packet;
    let is_render_idle_resume =
        matches!(prepared.producer, FrameProducer::Render(_)) && prepared.idle_since_last_packet;
    let packet_duration_100ns = if prepared.format.sample_rate_hz == 0 {
        0
    } else {
        frame_count as u64 * 10_000_000 / u64::from(prepared.format.sample_rate_hz)
    };
    // Consecutive packets tile the device timeline without gaps. Anything the driver silently
    // dropped shows up as a hole between the previous packet's end and this packet's start, even
    // when the driver never sets AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.
    let timestamp_error_event = timestamp_error && !prepared.last_timestamp_error;
    prepared.last_timestamp_error = timestamp_error;
    let valid_timestamp = !timestamp_error && qpc_position != 0;
    let packet_gap_discontinuity = prepared.received_packet
        && valid_timestamp
        && !prepared.timestamp_gap_unknown
        && packet_gap_is_missing_audio(
            prepared.last_packet_qpc_position_100ns,
            prepared.last_packet_duration_100ns,
            qpc_position,
        );
    if valid_timestamp {
        prepared.last_packet_qpc_position_100ns = qpc_position;
        prepared.last_packet_duration_100ns = packet_duration_100ns;
        prepared.timestamp_gap_unknown = false;
    } else {
        // Do not infer a drop across a packet whose timestamp is explicitly invalid or absent.
        prepared.timestamp_gap_unknown = true;
    }
    let effective_device_position = prepared.synthetic_device_frames;
    prepared.synthetic_device_frames = prepared
        .synthetic_device_frames
        .saturating_add(frame_count as u64);
    prepared.received_packet = true;
    prepared.idle_since_last_packet = false;
    if valid_timestamp
        && matches!(prepared.producer, FrameProducer::Capture(_))
        && now_100ns > qpc_position
    {
        prepared
            .counters
            .observe_capture_packet_lag(now_100ns - qpc_position);
    }
    let clock_update = prepared.timeline.observe_clock(
        &mut prepared.normalizer,
        ClockObservation {
            device_position_frames: effective_device_position,
            qpc_position_100ns: qpc_position,
            discontinuity: raw_discontinuity && !is_first_packet,
            timestamp_error,
        },
        now_100ns.saturating_sub(packet_duration_100ns),
    )?;
    // Count what the user can actually lose: a hole in the device timeline, or a driver-reported
    // discontinuity that also moved the clock anchor. A driver that sets the flag on every healthy
    // packet (some loopback drivers do) therefore stays out of the counter.
    if !is_first_packet
        && !is_render_idle_resume
        && (timestamp_error_event
            || packet_gap_discontinuity
            || (raw_discontinuity && clock_update == ClockUpdate::Reanchored))
    {
        prepared
            .counters
            .data_discontinuities
            .fetch_add(1, Ordering::Relaxed);
    }
    prepared.counters.observe_timing_metrics(
        match &prepared.producer {
            FrameProducer::Render(_) => DataFlow::Render,
            FrameProducer::Capture(_) => DataFlow::Capture,
        },
        prepared.normalizer.metrics().measured_drift_ppm,
        prepared.normalizer.metrics().normalized_time_error_ms,
    );
    prepared
        .normalizer
        .push_interleaved(&prepared.mapped[..mapped_samples])
        .map_err(|error| PlatformError::Operation(format!("queue source packet: {error}")))?;

    while prepared.normalizer.queue_fill_frames() >= prepared.normalizer.input_frames_needed() {
        if !prepared
            .normalizer
            .process_next(&mut prepared.normalized)
            .map_err(|error| {
                PlatformError::Operation(format!("normalize source packet: {error}"))
            })?
        {
            break;
        }
        let timestamp = prepared.timeline.next_timestamp();
        push_normalized(prepared, timestamp);
    }
    Ok(())
}

fn push_normalized(prepared: &mut PreparedSource, timestamp: FrameTimestamp) {
    let pushed = match &mut prepared.producer {
        FrameProducer::Render(producer) => {
            let frame = RenderFrame {
                timestamp,
                channels: prepared.normalized.channels,
                samples: prepared.normalized.samples,
            };
            let pushed = producer.push(frame).is_ok();
            if pushed {
                prepared
                    .counters
                    .render_blocks
                    .fetch_add(1, Ordering::Relaxed);
            } else {
                prepared
                    .counters
                    .render_overflows
                    .fetch_add(1, Ordering::Relaxed);
            }
            pushed
        }
        FrameProducer::Capture(producer) => {
            let frame = CaptureFrame {
                timestamp,
                samples: prepared.normalized.samples[0],
            };
            let pushed = producer.push(frame).is_ok();
            if pushed {
                prepared
                    .counters
                    .capture_blocks
                    .fetch_add(1, Ordering::Relaxed);
            } else {
                prepared
                    .counters
                    .capture_overflows
                    .fetch_add(1, Ordering::Relaxed);
            }
            pushed
        }
    };
    if pushed {
        prepared.wake_thread.unpark();
    }
}

#[derive(Default)]
struct OutputTimeline {
    anchor_device_position: Option<u64>,
    anchor_qpc_100ns: Option<u64>,
    output_frames: u64,
}

impl OutputTimeline {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn observe_clock(
        &mut self,
        normalizer: &mut AdaptiveNormalizer,
        observation: ClockObservation,
        estimated_start_100ns: u64,
    ) -> Result<ClockUpdate, PlatformError> {
        let update = normalizer
            .observe_clock(observation)
            .map_err(|error| PlatformError::Operation(format!("observe source clock: {error}")))?;
        let clock_anchor_exists = self.anchor_qpc_100ns.is_some();
        if update == ClockUpdate::Reanchored {
            self.reset();
        }
        let timestamp_valid = !observation.timestamp_error && observation.qpc_position_100ns != 0;
        // Once anchored, keep packet cadence through invalid timestamp batches. Arrival time
        // identifies the initial position only; repeated burst-time estimates can move backward.
        if !timestamp_valid && clock_anchor_exists && update != ClockUpdate::Reanchored {
            return Ok(update);
        }
        let packet_start = if timestamp_valid {
            observation.qpc_position_100ns
        } else {
            estimated_start_100ns
        };
        self.observe_packet(
            observation.device_position_frames,
            packet_start,
            normalizer.metrics().input_rate_hz,
            normalizer.queue_fill_frames(),
        );
        Ok(update)
    }

    fn observe_packet(
        &mut self,
        device_position: u64,
        qpc_position_100ns: u64,
        input_rate_hz: u32,
        queued_input_frames: usize,
    ) {
        if qpc_position_100ns == 0 || input_rate_hz == 0 {
            return;
        }
        let rate_hz = u64::from(input_rate_hz);
        let queued_frames = queued_input_frames as u64;
        let queued_qpc_100ns = queued_frames.saturating_mul(10_000_000) / rate_hz;
        let queued_dsp_frames = queued_frames.saturating_mul(DSP_SAMPLE_RATE_HZ as u64) / rate_hz;
        let head_qpc_100ns = qpc_position_100ns.saturating_sub(queued_qpc_100ns);
        let head_device_position = (device_position.saturating_mul(DSP_SAMPLE_RATE_HZ as u64)
            / rate_hz)
            .saturating_sub(queued_dsp_frames);
        let needs_reanchor = match self.anchor_qpc_100ns {
            None => true,
            Some(anchor_qpc) => {
                let current_qpc = anchor_qpc.saturating_add(
                    self.output_frames.saturating_mul(10_000_000) / DSP_SAMPLE_RATE_HZ as u64,
                );
                head_qpc_100ns.abs_diff(current_qpc) > MAX_TIMELINE_DRIFT_100NS
            }
        };
        if needs_reanchor {
            self.anchor_qpc_100ns = Some(head_qpc_100ns);
            self.anchor_device_position = Some(head_device_position);
            self.output_frames = 0;
        }
    }

    fn next_timestamp(&mut self) -> FrameTimestamp {
        let output_offset = self.output_frames;
        self.output_frames = self
            .output_frames
            .saturating_add(DSP_SAMPLES_PER_FRAME as u64);
        FrameTimestamp {
            device_position_frames: self
                .anchor_device_position
                .unwrap_or(0)
                .saturating_add(output_offset),
            qpc_position_100ns: self.anchor_qpc_100ns.unwrap_or(0).saturating_add(
                output_offset.saturating_mul(10_000_000) / DSP_SAMPLE_RATE_HZ as u64,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_timing_metrics_preserve_signed_time_error_per_stream() {
        let counters = SourceCounters::default();
        counters.observe_timing_metrics(DataFlow::Render, Some(12.5), Some(-1.25));
        counters.observe_timing_metrics(DataFlow::Capture, Some(-8.0), Some(0.75));

        let snapshot = counters.snapshot();
        assert_eq!(snapshot.render_drift_ppm(), Some(12.5));
        assert_eq!(snapshot.capture_drift_ppm(), Some(-8.0));
        assert_eq!(snapshot.render_time_error_ms(), Some(-1.25));
        assert_eq!(snapshot.capture_time_error_ms(), Some(0.75));

        counters.observe_timing_metrics(DataFlow::Capture, None, None);
        let snapshot = counters.snapshot();
        assert_eq!(snapshot.capture_drift_ppm(), None);
        assert_eq!(snapshot.capture_time_error_ms(), None);
        assert_eq!(snapshot.render_time_error_ms(), Some(-1.25));
    }

    #[test]
    fn joining_source_workers_does_not_detach_after_an_earlier_panic() {
        let completed = Arc::new(AtomicBool::new(false));
        let worker_completed = Arc::clone(&completed);
        let workers = [
            thread::spawn(|| -> Result<(), PlatformError> { panic!("first worker") }),
            thread::spawn(move || {
                worker_completed.store(true, Ordering::Release);
                Ok(())
            }),
        ];

        assert!(join_source_workers(workers).is_err());
        assert!(completed.load(Ordering::Acquire));
    }

    #[test]
    fn packet_clock_validation_allows_jitter_and_handles_missing_clocks() {
        let now = 10_000_000;
        assert!(!packet_timestamp_out_of_range(
            now + MAX_TIMELINE_DRIFT_100NS,
            now
        ));
        assert!(!packet_timestamp_out_of_range(
            now - MAX_PACKET_LAG_100NS,
            now
        ));
        assert!(packet_timestamp_out_of_range(
            now - MAX_PACKET_LAG_100NS - 1,
            now
        ));
        assert!(packet_timestamp_out_of_range(u64::MAX, now));
        assert!(!packet_timestamp_out_of_range(now, 0));
        assert!(!packet_timestamp_out_of_range(0, now));
    }

    #[test]
    fn invalid_packet_clock_bursts_preserve_normalized_audio_and_ten_ms_cadence() {
        let mut timeline = OutputTimeline::default();
        let mut normalizer =
            AdaptiveNormalizer::new(48_000, 2, DEFAULT_QUEUE_CAPACITY_FRAMES).unwrap();
        let mut block = NormalizedBlock::silence(2).unwrap();
        let start = 1_000_000_000;
        let duration = 100_000;
        let mut delivered = 0;
        for packet in 0..1_200 {
            let actual = start + packet * duration;
            let burst_packet = (200..=220).contains(&packet);
            let now = if burst_packet {
                start + 221 * duration
            } else {
                actual + duration + (packet % 3) * 1_000
            };
            let qpc = match packet {
                0 | 40 | 100..=1_100 => actual + 600_000_000,
                80 => actual - 600_000_000,
                _ => actual,
            };
            let observation = ClockObservation {
                device_position_frames: packet * 480,
                qpc_position_100ns: qpc,
                discontinuity: false,
                timestamp_error: burst_packet || packet_timestamp_out_of_range(qpc, now),
            };
            let update = timeline
                .observe_clock(&mut normalizer, observation, now - duration)
                .unwrap();
            assert_eq!(update, ClockUpdate::Stable);
            normalizer
                .push_interleaved(&[0.25; 2 * DSP_SAMPLES_PER_FRAME])
                .unwrap();
            while normalizer.queue_fill_frames() >= normalizer.input_frames_needed() {
                assert!(normalizer.process_next(&mut block).unwrap());
                assert_eq!(
                    timeline.next_timestamp().qpc_position_100ns,
                    start + delivered * duration
                );
                delivered += 1;
            }
        }
        assert_eq!(delivered, 1_199);
        assert_eq!(normalizer.metrics().dropped_input_frames, 0);
        assert_eq!(normalizer.metrics().measured_drift_ppm, Some(0.0));
    }

    #[test]
    fn output_timeline_advances_by_ten_milliseconds() {
        let mut timeline = OutputTimeline::default();
        timeline.observe_packet(48_000, 50_000_000, 48_000, 0);

        let first = timeline.next_timestamp();
        let second = timeline.next_timestamp();

        assert_eq!(first.device_position_frames, 48_000);
        assert_eq!(second.device_position_frames, 48_480);
        assert_eq!(
            second.qpc_position_100ns - first.qpc_position_100ns,
            100_000
        );
    }

    #[test]
    fn output_timeline_reanchors_after_reset() {
        let mut timeline = OutputTimeline::default();
        timeline.observe_packet(48_000, 50_000_000, 48_000, 0);
        let _ = timeline.next_timestamp();

        timeline.reset();
        timeline.observe_packet(96_000, 100_000_000, 48_000, 0);

        let timestamp = timeline.next_timestamp();
        assert_eq!(timestamp.device_position_frames, 96_000);
        assert_eq!(timestamp.qpc_position_100ns, 100_000_000);
    }

    #[test]
    fn output_timeline_reanchors_after_unflagged_idle_gap() {
        let mut timeline = OutputTimeline::default();
        timeline.observe_packet(48_000, 50_000_000, 48_000, 0);
        let _ = timeline.next_timestamp();

        // Loopback was idle for 300 ms with 240 residual frames (5 ms) still queued, then resumed.
        timeline.observe_packet(48_480, 53_100_000, 48_000, 240);

        let timestamp = timeline.next_timestamp();
        assert_eq!(timestamp.device_position_frames, 48_240);
        assert_eq!(timestamp.qpc_position_100ns, 53_050_000);
    }

    #[test]
    fn contiguous_packets_are_not_mistaken_for_missing_audio() {
        let block = 100_000u64;
        let base = 10_000_000u64;

        // 10 ms packets tile the timeline exactly.
        assert!(!packet_gap_is_missing_audio(base, block, base + block));
        // 40 ms packets also tile it; the previous packet is simply four blocks long.
        assert!(!packet_gap_is_missing_audio(
            base,
            4 * block,
            base + 4 * block
        ));
        // Driver jitter around the boundary stays inside the tolerance.
        assert!(!packet_gap_is_missing_audio(
            base,
            block,
            base + block + 50_000
        ));
        // A 100 ms Bluetooth drop leaves a 70 ms hole after subtracting the 20 ms tolerance.
        assert!(packet_gap_is_missing_audio(base, block, base + 10 * block));
        // The first packet has no predecessor to compare against.
        assert!(!packet_gap_is_missing_audio(0, 0, base));
    }
}
