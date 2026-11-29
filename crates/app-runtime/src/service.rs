//! Serialized application commands and cached snapshots for native UI hosts.
//! User commands and telemetry run off the UI thread. Windows lifecycle events have an independent listener.
use crate::{
    endpoint_cache::EndpointCache,
    engine_client::EngineController,
    lifecycle::{LifecycleController, LifecyclePreferencesStore, LifecycleStatus},
    preferences::UiPreferences,
    runtime::{prepare_runtime, RuntimePaths, RuntimeSession},
};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use xmic_engine_protocol::{EngineSettings, EngineStatus};
use xmic_platform_windows::{start_system_lifecycle_monitor, SystemLifecycleMonitor};

#[derive(Clone)]
pub struct CommandResult {
    pub id: u64,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct ApplicationSnapshot {
    pub command_results: std::collections::VecDeque<CommandResult>,
    pub diagnostics: serde_json::Value,
    pub engine: EngineStatus,
    pub lifecycle: LifecycleStatus,
    pub ui: UiPreferences,
    pub completed_command: u64,
    pub service_error: Option<String>,
    pub command_error: Option<String>,
    pub speech_notice_pending: bool,
}

pub enum ApplicationCommand {
    Start,
    Stop,
    Refresh,
    Apply(Box<EngineSettings>),
    SetUiPreferences(UiPreferences),
    SetLaunchAtLogin(bool),
    SetStartupPreferences {
        start_in_tray: bool,
        start_engine_on_launch: bool,
    },
    AcknowledgeSpeechNotice,
}

pub struct ApplicationService {
    commands: SyncSender<(u64, ApplicationCommand)>,
    next_command: Mutex<u64>,
    snapshot: Arc<Mutex<Option<ApplicationSnapshot>>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<(), String>>>,
}

impl ApplicationService {
    pub fn start(paths: RuntimePaths, dsp_override: Option<PathBuf>) -> Result<Self, String> {
        let (commands, receiver) = mpsc::sync_channel(16);
        let snapshot = Arc::new(Mutex::new(None));
        let shared = snapshot.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = thread::Builder::new()
            .name("xmic-application".into())
            .spawn(move || {
                let result = Worker::new(paths, dsp_override);
                let mut worker = match result {
                    Ok(worker) => worker,
                    Err(error) => return Err(error),
                };
                worker.publish(&shared);
                let mut next_poll = Instant::now();
                while !worker_stop.load(Ordering::Acquire) {
                    if Instant::now() >= next_poll {
                        worker.refresh_and_publish(&shared);
                        next_poll = Instant::now() + Duration::from_secs(1);
                    }
                    let wait = next_poll
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(100));
                    match receiver.recv_timeout(wait) {
                        Ok((id, command)) => worker.apply_and_publish(id, command, &shared),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                worker.shutdown();
                Ok(())
            })
            .map_err(|e| format!("start application worker: {e}"))?;
        Ok(Self {
            next_command: Mutex::new(1),
            commands,
            snapshot,
            stop,
            worker: Some(worker),
        })
    }

    /// A cheap cached read; `None` means startup is still in progress.
    pub fn snapshot(&self) -> Option<ApplicationSnapshot> {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn dispatch(&self, command: ApplicationCommand) -> Result<u64, String> {
        let mut next = self.next_command.lock().unwrap_or_else(|e| e.into_inner());
        let id = *next;
        self.commands
            .try_send((id, command))
            .map_err(|error| match error {
                TrySendError::Full(_) => "application command queue is full".to_owned(),
                TrySendError::Disconnected(_) => "application worker has stopped".to_owned(),
            })?;
        *next += 1;
        Ok(id)
    }

    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn shutdown(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| "application worker panicked".to_owned())??;
        }
        Ok(())
    }
}

impl Drop for ApplicationService {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

struct Worker {
    engine: Arc<EngineController>,
    lifecycle: Arc<LifecycleController>,
    endpoints: EndpointCache,
    monitor: Option<LifecycleListener>,
    runtime: RuntimeSession,
    snapshot: ApplicationSnapshot,
    stopped: bool,
    #[cfg(test)]
    test_launch_at_login: Option<bool>,
}

impl Worker {
    fn new(paths: RuntimePaths, dsp_override: Option<PathBuf>) -> Result<Self, String> {
        let runtime = prepare_runtime(paths, dsp_override)?;
        let lifecycle = Arc::new(LifecycleController::new(LifecyclePreferencesStore::new(
            runtime.paths.config_dir.join("app-preferences.json"),
        )));
        let engine = Arc::new(EngineController::new(
            runtime.helper_executable.clone(),
            runtime.selection.path.clone(),
            runtime.selection_guard_error(),
            runtime.paths.config_dir.clone(),
            lifecycle.start_engine_on_launch(),
        )?);
        let monitor = match start_system_lifecycle_monitor() {
            Ok(monitor) => {
                match LifecycleListener::start(monitor, engine.clone(), lifecycle.clone()) {
                    Ok(worker) => Some(worker),
                    Err(error) => {
                        lifecycle.monitor_failed(&engine, error);
                        None
                    }
                }
            }
            Err(error) => {
                lifecycle.monitor_failed(&engine, error.to_string());
                None
            }
        };
        lifecycle.refresh_engine_availability(&engine);
        let startup = xmic_platform_windows::launch_at_login_enabled();
        let (launch_at_login, service_error) = match startup {
            Ok(value) => (value, None),
            Err(error) => (false, Some(error)),
        };
        let snapshot = ApplicationSnapshot {
            command_results: Default::default(),
            diagnostics: serde_json::to_value(crate::diagnostics::application_diagnostics(
                &runtime,
                engine.cached_status().dsp_validation,
            ))
            .map_err(|e| e.to_string())?,
            engine: engine.cached_status(),
            lifecycle: lifecycle.status(launch_at_login),
            ui: lifecycle.ui_preferences(),
            completed_command: 0,
            service_error,
            command_error: None,
            speech_notice_pending: false,
        };
        Ok(Self {
            engine,
            lifecycle,
            endpoints: EndpointCache::new(),
            monitor,
            runtime,
            snapshot,
            stopped: false,
            #[cfg(test)]
            test_launch_at_login: None,
        })
    }

    fn read_launch_at_login(&self) -> Result<bool, String> {
        #[cfg(test)]
        if let Some(enabled) = self.test_launch_at_login {
            return Ok(enabled);
        }
        xmic_platform_windows::launch_at_login_enabled()
    }

    fn refresh(&mut self) {
        self.snapshot.service_error = None;
        match self.endpoints.endpoints() {
            Ok(endpoints) => {
                let status = self.engine.status(endpoints.as_ref().clone());
                self.lifecycle.synchronize_engine_state(
                    status.session_active(),
                    status.configuration_issue().cloned(),
                );
                self.snapshot.engine = status;
            }
            Err(error) => self.snapshot.service_error = Some(error),
        }
        self.lifecycle.refresh_engine_availability(&self.engine);
        let launch_at_login = match self.read_launch_at_login() {
            Ok(value) => value,
            Err(error) => {
                self.snapshot.service_error = Some(error);
                self.snapshot.lifecycle.launch_at_login
            }
        };
        self.snapshot.lifecycle = self.lifecycle.status(launch_at_login);
        self.snapshot.diagnostics =
            serde_json::to_value(crate::diagnostics::application_diagnostics(
                &self.runtime,
                self.snapshot.engine.dsp_validation.clone(),
            ))
            .unwrap_or(serde_json::Value::Null);
        self.snapshot.ui = self.lifecycle.ui_preferences();
        self.snapshot.speech_notice_pending |= self.engine.take_notification_probe_notice();
    }

    fn refresh_and_publish(&mut self, shared: &Mutex<Option<ApplicationSnapshot>>) {
        self.refresh();
        self.publish(shared);
    }

    fn apply_and_publish(
        &mut self,
        id: u64,
        command: ApplicationCommand,
        shared: &Mutex<Option<ApplicationSnapshot>>,
    ) {
        let refresh_requested = matches!(command, ApplicationCommand::Refresh);
        let result = match command {
            ApplicationCommand::Start => self.lifecycle.start_manually(&self.engine),
            ApplicationCommand::Stop => self.lifecycle.stop_manually(&self.engine),
            ApplicationCommand::Refresh => {
                self.refresh();
                self.snapshot.service_error.clone().map_or(Ok(()), Err)
            }
            ApplicationCommand::Apply(settings) => self
                .engine
                .update_settings(*settings)
                .map(|()| self.lifecycle.clear_last_error()),
            ApplicationCommand::SetUiPreferences(ui) => self.lifecycle.set_ui_preferences(ui),
            ApplicationCommand::SetLaunchAtLogin(enabled) => {
                xmic_platform_windows::set_launch_at_login(&self.runtime.paths.executable, enabled)
            }
            ApplicationCommand::SetStartupPreferences {
                start_in_tray,
                start_engine_on_launch,
            } => self
                .lifecycle
                .set_startup_preferences(start_in_tray, start_engine_on_launch),
            ApplicationCommand::AcknowledgeSpeechNotice => {
                self.snapshot.speech_notice_pending = false;
                Ok(())
            }
        };
        self.snapshot.completed_command = id;
        self.snapshot.command_error = result.err();
        self.snapshot.command_results.push_back(CommandResult {
            id,
            error: self.snapshot.command_error.clone(),
        });
        while self.snapshot.command_results.len() > 32 {
            self.snapshot.command_results.pop_front();
        }
        if !refresh_requested {
            self.refresh();
        }
        self.publish(shared);
    }

    fn publish(&self, shared: &Mutex<Option<ApplicationSnapshot>>) {
        *shared.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.snapshot.clone());
    }

    fn shutdown(&mut self) {
        if !self.stopped {
            self.stopped = true;
            if let Some(mut monitor) = self.monitor.take() {
                monitor.shutdown();
            }
            self.lifecycle.shutdown(&self.engine);
            self.engine.shutdown();
            self.runtime.cleanup();
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct LifecycleListener {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl LifecycleListener {
    fn start(
        monitor: SystemLifecycleMonitor,
        engine: Arc<EngineController>,
        lifecycle: Arc<LifecycleController>,
    ) -> Result<Self, String> {
        // Apply queued session events before the first endpoint-aware engine poll.
        while let Some(event) = monitor
            .recv_timeout(Duration::ZERO)
            .map_err(|e| e.to_string())?
        {
            lifecycle.handle_system_event(event, &engine);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let requested = stop.clone();
        let worker = thread::Builder::new()
            .name("xmic-lifecycle-events".into())
            .spawn(move || {
                while !requested.load(Ordering::Acquire) {
                    match monitor.recv_timeout(Duration::from_millis(100)) {
                        Ok(Some(event)) => lifecycle.handle_system_event(event, &engine),
                        Ok(None) => {}
                        Err(error) => {
                            if !requested.load(Ordering::Acquire) {
                                lifecycle.monitor_failed(&engine, error.to_string());
                            }
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("start lifecycle listener: {e}"))?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Drop for LifecycleListener {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::discover_runtime_paths;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };
    use xmic_platform_api::{DataFlow, EndpointDescriptor};

    struct TestDirectory(PathBuf);

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    enum WorkerStep {
        Poll,
        Command,
    }

    fn synthetic_render(id: &str) -> Vec<EndpointDescriptor> {
        vec![EndpointDescriptor {
            platform: "windows".into(),
            id: id.into(),
            group_id: None,
            friendly_name: "Synthetic render".into(),
            flow: DataFlow::Render,
            default_roles: vec![],
        }]
    }

    fn receipts(snapshot: &ApplicationSnapshot) -> Vec<(u64, Option<&str>)> {
        snapshot
            .command_results
            .iter()
            .map(|receipt| (receipt.id, receipt.error.as_deref()))
            .collect()
    }

    #[test]
    fn async_refresh_reports_endpoint_failure_then_recovers() {
        const FAILURE: &str = "synthetic endpoint failure";
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("xmic-refresh-{}-{timestamp}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let root = TestDirectory(root);
        let executable = root.0.join("test-executable");
        fs::write(&executable, b"test fixture, not an executable").unwrap();
        let paths = discover_runtime_paths(executable, Some(&root.0), Some(&root.0)).unwrap();
        let runtime = prepare_runtime(paths, None).unwrap();
        let engine = Arc::new(EngineController::with_test_idle_status_polls(3));
        let lifecycle = Arc::new(LifecycleController::new(LifecyclePreferencesStore::new(
            runtime.paths.config_dir.join("app-preferences.json"),
        )));
        let baseline_endpoints = synthetic_render("test-render-baseline");
        let periodic_endpoints = synthetic_render("test-render-periodic");
        let recovered_endpoints = synthetic_render("test-render-recovered");
        let mut worker = Worker {
            snapshot: ApplicationSnapshot {
                command_results: Default::default(),
                diagnostics: serde_json::Value::Null,
                engine: engine.cached_status(),
                lifecycle: lifecycle.status(false),
                ui: lifecycle.ui_preferences(),
                completed_command: 0,
                service_error: None,
                command_error: None,
                speech_notice_pending: false,
            },
            engine,
            lifecycle,
            endpoints: EndpointCache::with_test_results([
                Ok(baseline_endpoints.clone()),
                Err(FAILURE.to_owned()),
                Ok(periodic_endpoints.clone()),
                Ok(recovered_endpoints.clone()),
            ]),
            monitor: None,
            runtime,
            stopped: false,
            test_launch_at_login: Some(false),
        };

        let (commands, receiver) = mpsc::sync_channel(16);
        let mut service = ApplicationService {
            next_command: Mutex::new(1),
            commands,
            snapshot: Arc::new(Mutex::new(None)),
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
        };
        // Drive the worker's two branches explicitly so the periodic poll cannot race the receipt.
        let (steps, next_step) = mpsc::channel();
        let (published, next_publication) = mpsc::channel();
        let shared = Arc::clone(&service.snapshot);
        service.worker = Some(thread::spawn(move || {
            for step in next_step {
                match step {
                    WorkerStep::Poll => worker.refresh_and_publish(&shared),
                    WorkerStep::Command => {
                        let (id, command) = receiver.try_recv().unwrap();
                        worker.apply_and_publish(id, command, &shared);
                    }
                }
                if published.send(()).is_err() {
                    break;
                }
            }
            Ok(())
        }));
        let advance = |step| {
            steps.send(step).unwrap();
            next_publication
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            service.snapshot().unwrap()
        };

        let baseline = advance(WorkerStep::Poll);
        assert_eq!(baseline.engine.endpoints, baseline_endpoints);
        assert!(baseline.service_error.is_none());
        assert!(receipts(&baseline).is_empty());

        let failed_id = service.dispatch(ApplicationCommand::Refresh).unwrap();
        let pending = service.snapshot().unwrap();
        assert_eq!(pending.completed_command, 0);
        assert!(receipts(&pending).is_empty());
        let failed = advance(WorkerStep::Command);
        assert_eq!(failed.completed_command, failed_id);
        assert_eq!(failed.service_error.as_deref(), Some(FAILURE));
        assert_eq!(failed.command_error, failed.service_error);
        assert_eq!(receipts(&failed), [(failed_id, Some(FAILURE))]);
        assert_eq!(failed.engine, baseline.engine);

        let periodic = advance(WorkerStep::Poll);
        assert_eq!(periodic.engine.endpoints, periodic_endpoints);
        assert!(periodic.service_error.is_none());
        assert_eq!(periodic.completed_command, failed_id);
        assert_eq!(periodic.command_error, failed.command_error);
        assert_eq!(receipts(&periodic), [(failed_id, Some(FAILURE))]);

        let recovered_id = service.dispatch(ApplicationCommand::Refresh).unwrap();
        assert!(recovered_id > failed_id);
        let recovered = advance(WorkerStep::Command);
        assert_eq!(recovered.completed_command, recovered_id);
        assert_eq!(recovered.engine.endpoints, recovered_endpoints);
        assert!(recovered.service_error.is_none());
        assert!(recovered.command_error.is_none());
        assert_eq!(
            receipts(&recovered),
            [(failed_id, Some(FAILURE)), (recovered_id, None)]
        );

        drop(steps);
        service.shutdown().unwrap();
    }
}
