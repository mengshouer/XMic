#![cfg(target_os = "windows")]

use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use xmic_app_runtime::{
    preferences::{Language, ThemePreference, UiPreferences},
    runtime::discover_runtime_paths,
    service::{ApplicationCommand, ApplicationService, ApplicationSnapshot},
    settings_store::SettingsStore,
    updater::{UpdaterPreferences, UpdaterStore},
};
use xmic_engine_protocol::{EngineOutput, EngineSettings};

struct Sandbox(PathBuf);
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn wait_for(
    service: &ApplicationService,
    predicate: impl Fn(&ApplicationSnapshot) -> bool,
) -> ApplicationSnapshot {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        if let Some(snapshot) = service.snapshot()
            && predicate(&snapshot)
        {
            return snapshot;
        }
        assert!(
            !service.is_finished(),
            "application worker exited before the expected snapshot"
        );
        assert!(
            Instant::now() < deadline,
            "application service snapshot timed out"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn isolated_service_preserves_failed_results_and_preferences_without_an_audio_route() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("xmic-service-{}-{nonce}", std::process::id());
    let sandbox = Sandbox(std::env::temp_dir().join(name));
    fs::create_dir_all(sandbox.0.join("data")).unwrap();
    fs::write(sandbox.0.join("portable.flag"), []).unwrap();
    let executable = sandbox.0.join("XMic.exe");
    fs::copy(env!("CARGO_BIN_EXE_xmic"), &executable).unwrap();
    // An explicit nonexistent capture ID suppresses the optional Off-time capture probe.
    let settings = EngineSettings {
        capture_endpoint_id: Some("xmic-service-test-absent-capture".into()),
        ..Default::default()
    };
    SettingsStore::new(sandbox.0.join("data/settings.json"))
        .save(&settings)
        .unwrap();
    fs::write(
        sandbox.0.join("data/app-preferences.json"),
        r#"{"startInTray":true,"startEngineOnLaunch":false}"#,
    )
    .unwrap();
    let paths = discover_runtime_paths(executable, None, None).unwrap();
    UpdaterStore::new(paths.config_dir.clone())
        .save_preferences(&UpdaterPreferences {
            check_on_startup: false,
            ..Default::default()
        })
        .unwrap();
    let runtime = paths.runtime_root.clone();
    let mut service = ApplicationService::start(paths, None).unwrap();
    let initial = wait_for(&service, |s| {
        s.engine.settings.capture_endpoint_id == settings.capture_endpoint_id
    });
    assert!(!initial.engine.desired_enabled);
    assert_eq!(initial.engine.output, EngineOutput::Inactive);
    assert!(initial.lifecycle.start_in_tray);
    assert!(!initial.updater.preferences.check_on_startup);
    assert!(!initial.updater.check.in_flight);
    let mut invalid = settings.clone();
    invalid.dsp.rnnoise.enabled = false;
    invalid.dsp.vad_gate.enabled = true;
    let failed = service
        .dispatch(ApplicationCommand::Apply(Box::new(invalid)))
        .unwrap();
    let refresh = service.dispatch(ApplicationCommand::Refresh).unwrap();
    assert!(refresh > failed);
    let ui = UiPreferences {
        language: Language::English,
        theme: ThemePreference::Dark,
    };
    let later = service
        .dispatch(ApplicationCommand::SetUiPreferences(ui))
        .unwrap();
    assert!(later > refresh);
    let completed = wait_for(&service, |s| s.completed_command >= later);
    assert!(
        completed
            .command_results
            .iter()
            .find(|r| r.id == failed)
            .unwrap()
            .error
            .is_some()
    );
    assert!(
        completed
            .command_results
            .iter()
            .find(|r| r.id == later)
            .unwrap()
            .error
            .is_none()
    );
    assert!(
        completed
            .command_results
            .iter()
            .find(|r| r.id == refresh)
            .unwrap()
            .error
            .is_none(),
        "refresh must report its own result without erasing the earlier Apply failure"
    );
    assert_eq!(
        completed.engine.settings.capture_endpoint_id,
        settings.capture_endpoint_id
    );
    assert_eq!(completed.ui, ui);
    assert_eq!(completed.engine.output, EngineOutput::Inactive);
    assert_eq!(completed.engine.metrics.processed_blocks, 0);
    service.shutdown().unwrap();
    assert_eq!(
        fs::read_dir(runtime).unwrap().count(),
        0,
        "runtime children must be released before cleanup"
    );
    let preferences: serde_json::Value =
        serde_json::from_slice(&fs::read(sandbox.0.join("data/app-preferences.json")).unwrap())
            .unwrap();
    assert_eq!(preferences["language"], "en");
    assert_eq!(preferences["theme"], "dark");
    assert_eq!(preferences["startInTray"], true);
    assert_eq!(preferences["startEngineOnLaunch"], false);
    assert!(!sandbox.0.join("data/webview").exists());
}
