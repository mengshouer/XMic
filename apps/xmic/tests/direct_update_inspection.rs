use std::{fs, path::PathBuf, time::SystemTime};
use xmic_app_runtime::{
    update_file::{self},
    update_task::{FileUpdateTask, TransferPhase, TransferStore, UpdateOrigin},
};

fn temporary_config() -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("xmic-direct-update-{}-{nonce}", std::process::id()))
}

#[test]
fn current_xmic_resources_are_inspected_in_a_gui_fixture_and_ready_is_reverified_after_restart() {
    let built = PathBuf::from(env!("CARGO_BIN_EXE_xmic"))
        .canonicalize()
        .expect("Cargo should build the current XMic EXE for static inspection");
    let config = temporary_config();
    fs::create_dir_all(&config).unwrap();
    let executable = config.join("XMic.exe");
    let mut bytes = fs::read(built).unwrap();
    let pe = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
    let subsystem = pe + 24 + 68;
    assert!(matches!(
        u16::from_le_bytes(bytes[subsystem..subsystem + 2].try_into().unwrap()),
        2 | 3
    ));
    // Use the release GUI subsystem in this static fixture; its code is never executed.
    bytes[subsystem..subsystem + 2].copy_from_slice(&2u16.to_le_bytes());
    fs::write(&executable, bytes).unwrap();
    let inspected = update_file::inspect_upgrade(&executable, "0.0.0")
        .expect("the built XMic EXE should carry valid static update metadata");
    assert_eq!(inspected.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(inspected.size, fs::metadata(&executable).unwrap().len());
    assert_eq!(
        inspected.update_protocol.as_deref(),
        Some(update_file::UPDATE_PROTOCOL)
    );
    assert!(!inspected.sha256.is_empty());

    let store = TransferStore::new(config.clone());
    let mut task = FileUpdateTask::new(UpdateOrigin::DirectFile {
        url: "https://updates.example.test/current-XMic.exe?channel=stable".into(),
    })
    .unwrap();
    let cache = store.cache_dir(&task.id).unwrap();
    fs::create_dir_all(&cache).unwrap();
    let payload = store.file_path(&task.id).unwrap();
    fs::copy(&executable, &payload).unwrap();
    task.phase = TransferPhase::Ready;
    task.downloaded = inspected.size;
    task.total = Some(inspected.size);
    task.inspected = Some(inspected.clone());
    store.save(&task).unwrap();

    let restored = store.load("0.0.0").task.expect("saved task should load");
    assert_eq!(restored.phase, TransferPhase::Ready);
    assert_eq!(restored.inspected.as_ref(), Some(&inspected));
    assert!(!restored.official_hash_verified());

    let mut tampered = fs::read(&payload).unwrap();
    *tampered.last_mut().expect("executable must have bytes") ^= 1;
    fs::write(&payload, tampered).unwrap();
    let rejected = store
        .load("0.0.0")
        .task
        .expect("failed task should remain visible");
    assert_eq!(rejected.phase, TransferPhase::Failed);
    assert!(
        rejected
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("changed or was removed")
    );

    let _ = fs::remove_dir_all(&config);
    let _ = fs::remove_dir_all(cache);
}
