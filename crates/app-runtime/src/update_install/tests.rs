use super::*;

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        let directory =
            std::env::temp_dir().join(format!("xmic-install-test-{}", new_id().unwrap()));
        fs::create_dir(&directory).unwrap();
        Self(directory.canonicalize().unwrap())
    }

    fn transaction(&self) -> (PathBuf, Transaction) {
        let config = self.0.join("data");
        fs::create_dir(&config).unwrap();
        let id = new_id().unwrap();
        let directory = root(&config).join(&id);
        fs::create_dir_all(&directory).unwrap();
        let old = InspectedFile {
            version: "0.5.0".into(),
            size: 1024,
            sha256: "a".repeat(64),
            update_protocol: Some(update_file::UPDATE_PROTOCOL.into()),
            signed: false,
        };
        let tx = Transaction {
            schema: 1,
            id,
            task_id: new_id().unwrap(),
            nonce: new_id().unwrap(),
            target: self.0.join("XMic.exe"),
            config,
            old: old.clone(),
            new: InspectedFile {
                version: "0.6.0".into(),
                ..old
            },
            parent: current_identity().unwrap(),
            helper: None,
            child: None,
            stage: Stage::Prepared,
            installation: None,
            settings: vec![],
            startup: None,
            failed_target: FailedUpdateTarget::new(
                "https://updates.example.test/XMic.exe",
                "0.6.0",
                Distribution::Portable,
                "b".repeat(64),
            ),
        };
        (directory, tx)
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn one_startup_confirmation_commits_immediately_and_rejects_foreign_signals() {
    let sandbox = Sandbox::new();
    let (_, mut tx) = sandbox.transaction();
    tx.child = Some(current_identity().unwrap());
    assert!(!startup_confirmed(&tx, None, None).unwrap());
    let signal = StartupSignal {
        nonce: tx.nonce.clone(),
        pid: std::process::id(),
        status: StartupStatus::Ready,
    };
    assert!(startup_confirmed(&tx, Some(&signal), None).unwrap());
    assert!(startup_confirmed(&tx, Some(&signal), Some(0)).unwrap());
    assert!(startup_confirmed(&tx, Some(&signal), Some(1)).unwrap());
    assert!(startup_confirmed(&tx, Some(&signal), Some(0xc000_0005)).unwrap());
    for foreign in [
        StartupSignal {
            nonce: new_id().unwrap(),
            ..signal
        },
        StartupSignal {
            nonce: tx.nonce.clone(),
            pid: 0,
            ..signal
        },
    ] {
        assert!(!startup_confirmed(&tx, Some(&foreign), None).unwrap());
    }
}

#[test]
fn ready_confirmation_written_after_exit_observation_is_reread_before_classifying_exit() {
    let sandbox = Sandbox::new();
    let (directory, mut tx) = sandbox.transaction();
    tx.child = Some(current_identity().unwrap());
    let initial = read_startup_signal(&directory);
    assert!(initial.is_none());

    let ready = StartupSignal {
        nonce: tx.nonce.clone(),
        pid: std::process::id(),
        status: StartupStatus::Ready,
    };
    write_json(&directory.join("startup.json"), &ready).unwrap();

    let observed = startup_signal_after_exit(&directory, initial).unwrap();
    assert_eq!(observed, ready);
    assert!(startup_confirmed(&tx, Some(&observed), Some(1)).unwrap());
}

#[test]
fn failed_committed_finalization_keeps_the_active_journal_for_recovery() {
    let sandbox = Sandbox::new();
    let (directory, mut tx) = sandbox.transaction();
    tx.stage = Stage::Committed;
    write_json(&directory.join(JOURNAL), &tx).unwrap();
    let active = tx.config.join(ACTIVE);
    fs::create_dir(&active).unwrap();

    assert!(finalize_committed(&directory, &tx).is_err());
    assert!(directory.join(JOURNAL).is_file());
    assert!(active.is_dir());
}

#[test]
fn explicit_exit_before_startup_confirmation_distinguishes_normal_quit_and_failure() {
    let sandbox = Sandbox::new();
    let (_, mut tx) = sandbox.transaction();
    tx.child = Some(current_identity().unwrap());
    let signal = StartupSignal {
        nonce: tx.nonce.clone(),
        pid: std::process::id(),
        status: StartupStatus::NormalExit,
    };
    assert!(
        startup_confirmed(&tx, Some(&signal), None)
            .unwrap_err()
            .normal
    );
    assert!(startup_confirmed(&tx, None, Some(0)).unwrap_err().normal);
    for code in [1, 0xc000_0005] {
        let failure = startup_confirmed(&tx, None, Some(code)).unwrap_err();
        assert!(!failure.normal);
        assert!(failure.message.contains("exit code"));
        assert!(
            !startup_confirmed(&tx, Some(&signal), Some(code))
                .unwrap_err()
                .normal
        );
    }
}

#[test]
fn settings_rollback_restores_existing_files_removes_new_settings_and_preserves_user_files() {
    let sandbox = Sandbox::new();
    let (directory, mut tx) = sandbox.transaction();
    fs::write(tx.config.join("settings.json"), b"original settings").unwrap();
    fs::write(
        tx.config.join("app-preferences.json"),
        b"original preferences",
    )
    .unwrap();
    fs::write(tx.config.join("user-document.txt"), b"personal data").unwrap();
    backup_settings(&directory, &mut tx).unwrap();
    assert_eq!(tx.settings.len(), SETTINGS.len());
    for name in SETTINGS {
        fs::write(tx.config.join(name), b"modified by new version").unwrap();
    }
    restore_settings(&directory, &tx).unwrap();
    assert_eq!(
        fs::read(tx.config.join("settings.json")).unwrap(),
        b"original settings"
    );
    assert_eq!(
        fs::read(tx.config.join("app-preferences.json")).unwrap(),
        b"original preferences"
    );
    assert!(!tx.config.join("updater-settings.json").exists());
    assert!(!tx.config.join("settings.json.reset").exists());
    assert!(!tx.config.join("updater-state.json").exists());
    assert_eq!(
        fs::read(tx.config.join("user-document.txt")).unwrap(),
        b"personal data"
    );
    restore_settings(&directory, &tx).unwrap();
}

#[test]
fn corrupt_settings_backup_is_rejected_without_overwriting_the_current_file() {
    let sandbox = Sandbox::new();
    let (directory, mut tx) = sandbox.transaction();
    fs::write(tx.config.join("settings.json"), b"original").unwrap();
    backup_settings(&directory, &mut tx).unwrap();
    fs::write(tx.config.join("settings.json"), b"current").unwrap();
    fs::write(directory.join("settings/settings.json"), b"corrupt backup").unwrap();
    assert!(restore_settings(&directory, &tx).is_err());
    assert_eq!(
        fs::read(tx.config.join("settings.json")).unwrap(),
        b"current"
    );
    assert!(directory.join("settings").exists());
}

#[test]
fn settings_backup_rejects_directories_and_oversized_files() {
    let sandbox = Sandbox::new();
    let (directory, mut tx) = sandbox.transaction();
    let settings = tx.config.join("settings.json");
    fs::create_dir(&settings).unwrap();
    assert!(backup_settings(&directory, &mut tx).is_err());
    fs::remove_dir(&settings).unwrap();
    fs::File::create(&settings)
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    assert!(backup_settings(&directory, &mut tx).is_err());
}

#[test]
fn transaction_loading_rejects_duplicate_settings_and_wrong_transaction_paths() {
    let sandbox = Sandbox::new();
    let (directory, mut tx) = sandbox.transaction();
    write_json(&directory.join(JOURNAL), &tx).unwrap();
    assert!(load_transaction(&directory).is_ok());
    for _ in 0..2 {
        tx.settings.push(SettingsBackup {
            name: "settings.json".into(),
            existed: false,
            sha256: None,
        });
    }
    write_json(&directory.join(JOURNAL), &tx).unwrap();
    assert!(load_transaction(&directory).is_err());
    tx.settings.clear();
    tx.id = new_id().unwrap();
    write_json(&directory.join(JOURNAL), &tx).unwrap();
    assert!(load_transaction(&directory).is_err());
}

#[test]
fn dropping_the_update_job_terminates_only_its_suspended_child() {
    let sandbox = Sandbox::new();
    let child = OwnedApplication::start(&std::env::current_exe().unwrap(), &sandbox.0).unwrap();
    assert!(process_alive(&child.identity));
    let observer = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, child.identity.pid) }.unwrap();
    drop(child);
    assert_eq!(
        unsafe { WaitForSingleObject(observer, 10000) },
        WAIT_OBJECT_0
    );
    unsafe {
        CloseHandle(observer).unwrap();
    }
    assert!(process_alive(&current_identity().unwrap()));
}

#[test]
fn committing_the_update_job_releases_its_termination_limit() {
    let sandbox = Sandbox::new();
    let mut child = OwnedApplication::start(&std::env::current_exe().unwrap(), &sandbox.0).unwrap();
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let query = |limits: &mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION| unsafe {
        QueryInformationJobObject(
            Some(child.job),
            JobObjectExtendedLimitInformation,
            (limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(limits) as u32,
            None,
        )
    };
    query(&mut limits).unwrap();
    assert!(limits
        .BasicLimitInformation
        .LimitFlags
        .contains(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE));
    child.release().unwrap();
    unsafe {
        QueryInformationJobObject(
            Some(child.job),
            JobObjectExtendedLimitInformation,
            (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
            None,
        )
        .unwrap();
    }
    assert!(!limits
        .BasicLimitInformation
        .LimitFlags
        .contains(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE));
    assert!(process_alive(&child.identity));
    child.stop_and_wait().unwrap();
}

#[test]
fn startup_confirmation_is_written_once_and_requires_the_owned_child() {
    let sandbox = Sandbox::new();
    let (directory, mut tx) = sandbox.transaction();
    fs::write(&tx.target, b"owned local fixture").unwrap();
    tx.target = tx.target.canonicalize().unwrap();
    tx.new.sha256 = update_file::hash_file(&tx.target).unwrap();
    tx.stage = Stage::AwaitingStartup;
    tx.child = Some(current_identity().unwrap());
    write_json(&directory.join(JOURNAL), &tx).unwrap();
    let paths = RuntimePaths {
        mode: AppMode::Portable,
        executable: tx.target.clone(),
        executable_dir: sandbox.0.clone(),
        data_dir: tx.config.clone(),
        config_dir: tx.config.clone(),
        runtime_root: tx.config.join("runtime"),
        persistent_override_dir: tx.config.join("overrides"),
    };
    let args = vec![
        OsString::from("XMic.exe"),
        OsString::from("--update-start"),
        directory.as_os_str().into(),
    ];
    let mut confirmation = StartupConfirmation::from_arguments(&args, &paths)
        .unwrap()
        .unwrap();
    confirmation.ready().unwrap();
    let record: StartupSignal = read_json(&directory.join("startup.json")).unwrap();
    assert_eq!(record.nonce, tx.nonce);
    assert_eq!(record.pid, std::process::id());
    assert_eq!(record.status, StartupStatus::Ready);
    let bytes = fs::read(directory.join("startup.json")).unwrap();
    confirmation.ready().unwrap();
    confirmation.normal_exit().unwrap();
    assert!(confirmation.finished);
    assert_eq!(fs::read(directory.join("startup.json")).unwrap(), bytes);
    assert!(!directory.join("health.json").exists());

    tx.child.as_mut().unwrap().created += 1;
    write_json(&directory.join(JOURNAL), &tx).unwrap();
    assert!(StartupConfirmation::from_arguments(&args, &paths).is_err());
}

#[test]
fn normal_exit_and_terminal_transactions_do_not_write_a_ready_confirmation() {
    for stage in [Stage::AwaitingStartup, Stage::Committed, Stage::RolledBack] {
        let sandbox = Sandbox::new();
        let (directory, mut tx) = sandbox.transaction();
        tx.stage = stage;
        tx.child = Some(current_identity().unwrap());
        write_json(&directory.join(JOURNAL), &tx).unwrap();
        let mut confirmation = StartupConfirmation {
            directory: directory.clone(),
            nonce: tx.nonce,
            finished: false,
        };
        confirmation.normal_exit().unwrap();
        confirmation.ready().unwrap();
        assert!(confirmation.finished);
        let path = directory.join("startup.json");
        if stage == Stage::AwaitingStartup {
            assert_eq!(
                read_json::<StartupSignal>(&path).unwrap().status,
                StartupStatus::NormalExit
            );
        } else {
            assert!(!path.exists());
        }
    }
}

#[test]
fn interrupted_transactions_with_the_previous_stage_name_remain_readable() {
    let sandbox = Sandbox::new();
    let (directory, tx) = sandbox.transaction();
    let mut value = serde_json::to_value(tx).unwrap();
    value["stage"] = serde_json::json!("observing");
    write_json(&directory.join(JOURNAL), &value).unwrap();
    assert_eq!(
        load_transaction(&directory).unwrap().stage,
        Stage::AwaitingStartup
    );
}

#[test]
#[ignore = "requires a locally built XMic EXE in XMIC_UPDATE_TEST_EXE; static file transactions only"]
fn isolated_executable_transactions_restore_interrupted_updates_and_reject_changed_candidates() {
    let executable = PathBuf::from(
        std::env::var_os("XMIC_UPDATE_TEST_EXE")
            .expect("set XMIC_UPDATE_TEST_EXE to a locally built XMic EXE"),
    );
    let inspected = update_file::inspect(&executable).unwrap();
    for failed_start in [false, true] {
        let sandbox = Sandbox::new();
        let (directory, mut tx) = sandbox.transaction();
        fs::copy(&executable, &tx.target).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(&tx.target)
            .unwrap()
            .write_all(b"local old-build fixture")
            .unwrap();
        tx.old = update_file::inspect(&tx.target).unwrap();
        tx.new = inspected.clone();
        assert_ne!(tx.old.sha256, tx.new.sha256);
        tx.failed_target = FailedUpdateTarget::new(
            "https://updates.example.test/XMic.exe",
            &tx.new.version,
            Distribution::Portable,
            &tx.new.sha256,
        );
        fs::copy(&tx.target, directory.join("previous.exe")).unwrap();
        fs::copy(&executable, directory.join("candidate.exe")).unwrap();
        fs::write(tx.config.join("settings.json"), b"original settings").unwrap();
        fs::write(sandbox.0.join("portable.flag"), b"").unwrap();
        fs::write(tx.config.join("user-file.txt"), b"user data").unwrap();
        backup_settings(&directory, &mut tx).unwrap();
        tx.stage = Stage::Replacing;
        write_json(&directory.join(JOURNAL), &tx).unwrap();
        write_json(
            &tx.config.join(ACTIVE),
            &ActiveTransaction { id: tx.id.clone() },
        )
        .unwrap();
        apply_files(&directory, &tx, false).unwrap();
        assert_eq!(update_file::inspect(&tx.target).unwrap(), tx.new);
        fs::write(
            tx.config.join("settings.json"),
            b"settings from interrupted update",
        )
        .unwrap();
        fs::write(tx.config.join("app-preferences.json"), b"new preferences").unwrap();
        tx.stage = Stage::AwaitingStartup;
        write_json(&directory.join(JOURNAL), &tx).unwrap();
        let mut recovered = load_transaction(&directory).unwrap();
        restore(&directory, &mut recovered, failed_start).unwrap();
        assert_eq!(update_file::inspect(&tx.target).unwrap(), tx.old);
        assert_eq!(
            fs::read(tx.config.join("settings.json")).unwrap(),
            b"original settings"
        );
        assert!(!tx.config.join("app-preferences.json").exists());
        assert_eq!(
            fs::read(tx.config.join("user-file.txt")).unwrap(),
            b"user data"
        );
        assert!(sandbox.0.join("portable.flag").exists());
        assert!(!pending(&tx.config).unwrap());
        assert_eq!(
            load_transaction(&directory).unwrap().stage,
            Stage::RolledBack
        );
        let result: UpdateResult = read_json(&tx.config.join("update-result.json")).unwrap();
        assert!(!result.success);
        assert_eq!(result.failed_start, failed_start);
        assert_eq!(
            UpdaterStore::new(tx.config.clone())
                .load()
                .state
                .failed_targets
                .len(),
            usize::from(failed_start)
        );
    }

    let sandbox = Sandbox::new();
    let (directory, mut tx) = sandbox.transaction();
    fs::copy(&executable, &tx.target).unwrap();
    tx.old = inspected.clone();
    tx.new = inspected;
    fs::copy(&executable, directory.join("candidate.exe")).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(directory.join("candidate.exe"))
        .unwrap()
        .write_all(b"changed cached bytes")
        .unwrap();
    assert!(apply_files(&directory, &tx, false).is_err());
    assert_eq!(update_file::inspect(&tx.target).unwrap(), tx.old);
}

#[test]
fn verified_staging_preserves_target_when_hash_does_not_match() {
    let sandbox = Sandbox::new();
    let old = sandbox.0.join("XMic.exe");
    let new = sandbox.0.join("candidate.exe");
    fs::write(&old, b"old").unwrap();
    fs::write(&new, b"new").unwrap();
    assert!(replace_file(&new, &old, &"0".repeat(64)).is_err());
    assert_eq!(fs::read(&old).unwrap(), b"old");
    let hash = update_file::hash_file(&new).unwrap();
    replace_file(&new, &old, &hash).unwrap();
    assert_eq!(fs::read(&old).unwrap(), b"new");
}

#[test]
fn process_identity_rejects_a_reused_pid() {
    let identity = current_identity().unwrap();
    assert!(process_alive(&identity));
    assert!(!process_alive(&ProcessIdentity {
        pid: identity.pid,
        created: identity.created.saturating_add(1)
    }));
}
