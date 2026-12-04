//! Durable update transactions and a separate helper mode hosted by the trusted current EXE.
use crate::{
    runtime::{AppMode, RuntimePaths},
    update_file::{self, InspectedFile},
    update_task::{
        new_id, read_json, validate_id, write_json, FileUpdateTask, TransferPhase, TransferStore,
        UpdateResult,
    },
    updater::{Distribution, FailedUpdateTarget, UpdaterStore},
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self},
    io::Write,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};
use windows::{
    core::{w, PCWSTR, PWSTR},
    Win32::{
        Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_OBJECT_0},
        Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_READ},
        System::{JobObjects::*, Threading::*},
        UI::{
            Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW},
            WindowsAndMessaging::SW_HIDE,
        },
    },
};
use xmic_platform_windows::{
    atomic_replace, capture_startup_registration, registered_install, restore_startup_registration,
    set_registered_version, RegisteredInstall, StartupRegistration,
};

const ACTIVE: &str = "active-update.json";
const JOURNAL: &str = "transaction.json";
const SETTINGS: &[&str] = &[
    "settings.json",
    "settings.json.reset",
    "app-preferences.json",
];
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Stage {
    Prepared,
    BackedUp,
    Replacing,
    #[serde(alias = "observing")]
    AwaitingStartup,
    Committed,
    Restoring,
    RolledBack,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProcessIdentity {
    pid: u32,
    created: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SettingsBackup {
    name: String,
    existed: bool,
    sha256: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Transaction {
    schema: u16,
    id: String,
    task_id: String,
    nonce: String,
    target: PathBuf,
    config: PathBuf,
    old: InspectedFile,
    new: InspectedFile,
    parent: ProcessIdentity,
    helper: Option<ProcessIdentity>,
    child: Option<ProcessIdentity>,
    stage: Stage,
    installation: Option<RegisteredInstall>,
    settings: Vec<SettingsBackup>,
    startup: Option<StartupRegistration>,
    failed_target: FailedUpdateTarget,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ActiveTransaction {
    id: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum StartupStatus {
    Ready,
    NormalExit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartupSignal {
    nonce: String,
    pid: u32,
    status: StartupStatus,
}

fn root(config: &Path) -> PathBuf {
    config.join("update-transactions")
}
fn wide(value: &std::ffi::OsStr) -> Result<Vec<u16>, String> {
    let mut data = value.encode_wide().collect::<Vec<_>>();
    if data.contains(&0) {
        return Err("update path contains a null character".into());
    }
    data.push(0);
    Ok(data)
}
fn plain_directory(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("inspect update directory: {e}"))?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("update directories cannot be links or junctions".into());
    }
    Ok(())
}
fn current_identity() -> Result<ProcessIdentity, String> {
    process_identity(unsafe { GetCurrentProcess() }, std::process::id())
}
fn process_identity(handle: HANDLE, pid: u32) -> Result<ProcessIdentity, String> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) }
        .map_err(|e| e.to_string())?;
    Ok(ProcessIdentity {
        pid,
        created: ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64,
    })
}
fn process_alive(identity: &ProcessIdentity) -> bool {
    let Ok(handle) = (unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            identity.pid,
        )
    }) else {
        return false;
    };
    let matches = process_identity(handle, identity.pid).as_ref() == Ok(identity)
        && unsafe { WaitForSingleObject(handle, 0) } != WAIT_OBJECT_0;
    unsafe {
        let _ = CloseHandle(handle);
    }
    matches
}
fn wait_parent(identity: &ProcessIdentity, target: &Path) -> Result<(), String> {
    let Ok(handle) = (unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            identity.pid,
        )
    }) else {
        return Ok(());
    };
    let outcome = (|| {
        if process_identity(handle, identity.pid)? != *identity {
            return Ok(());
        }
        let mut name = vec![0u16; 32768];
        let mut count = name.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(name.as_mut_ptr()),
                &mut count,
            )
        }
        .map_err(|e| e.to_string())?;
        let name = PathBuf::from(
            String::from_utf16(&name[..count as usize])
                .map_err(|_| "invalid parent process path")?,
        );
        if name.canonicalize().map_err(|e| e.to_string())?
            != target.canonicalize().map_err(|e| e.to_string())?
        {
            return Err("update parent is not the target application".into());
        }
        if unsafe { WaitForSingleObject(handle, 120_000) } != WAIT_OBJECT_0 {
            return Err("XMic did not exit; the existing application was left unchanged".into());
        }
        Ok(())
    })();
    unsafe {
        let _ = CloseHandle(handle);
    }
    outcome
}

pub fn prepare(
    paths: &RuntimePaths,
    task: &FileUpdateTask,
    distribution: Distribution,
) -> Result<PathBuf, String> {
    if task.phase != TransferPhase::Ready {
        return Err("download and inspect the update first".into());
    }
    if pending(&paths.config_dir)? {
        return Err("another update transaction is still active".into());
    }
    if let crate::update_task::UpdateOrigin::Manifest {
        distribution: expected,
        ..
    } = &task.origin
    {
        if *expected != distribution {
            return Err("the selected update package does not match this installation".into());
        }
    }
    let expected = task
        .inspected
        .as_ref()
        .ok_or("update inspection is missing")?;
    let store = TransferStore::new(paths.config_dir.clone());
    let source = store.file_path(&task.id)?;
    let inspected = update_file::inspect_upgrade(&source, env!("CARGO_PKG_VERSION"))?;
    if &inspected != expected {
        return Err("the cached update changed; download it again".into());
    }
    let target = paths.executable.canonicalize().map_err(|e| e.to_string())?;
    if target
        .file_name()
        .is_none_or(|n| !n.to_string_lossy().eq_ignore_ascii_case("XMic.exe"))
    {
        return Err("rename the current application to XMic.exe before updating".into());
    }
    let old = update_file::inspect(&target)?;
    let config = paths.config_dir.canonicalize().map_err(|e| e.to_string())?;
    let base = root(&config);
    fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    plain_directory(&base)?;
    let id = new_id()?;
    let directory = base.join(&id);
    fs::create_dir(&directory).map_err(|e| e.to_string())?;
    let result = (|| {
        copy_verified(&target, &directory.join("helper.exe"), &old.sha256)?;
        copy_verified(&target, &directory.join("previous.exe"), &old.sha256)?;
        copy_verified(&source, &directory.join("candidate.exe"), &inspected.sha256)?;
        let failed_target = match &task.origin {
            crate::update_task::UpdateOrigin::DirectFile { url } => {
                FailedUpdateTarget::new(url, &inspected.version, distribution, &inspected.sha256)
            }
            crate::update_task::UpdateOrigin::Manifest {
                source_url,
                version,
                ..
            } => {
                let state = UpdaterStore::new(config.clone()).load().state;
                let hash = state
                    .available
                    .as_ref()
                    .filter(|a| &a.source_url == source_url && &a.version == version)
                    .map_or_else(|| inspected.sha256.clone(), |a| a.package.sha256.clone());
                FailedUpdateTarget::new(source_url, version, distribution, hash)
            }
        };
        let transaction = Transaction {
            schema: 1,
            id: id.clone(),
            task_id: task.id.clone(),
            nonce: new_id()?,
            target: target.clone(),
            config: config.clone(),
            old,
            new: inspected,
            parent: current_identity()?,
            helper: None,
            child: None,
            stage: Stage::Prepared,
            installation: if paths.mode == AppMode::Portable {
                None
            } else {
                registered_install(&target)?
            },
            settings: vec![],
            startup: None,
            failed_target,
        };
        write_json(&directory.join(JOURNAL), &transaction)?;
        write_json(&config.join(ACTIVE), &ActiveTransaction { id })?;
        Ok(directory.clone())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(directory);
    }
    result
}

pub fn cancel_prepared(directory: &Path) -> Result<(), String> {
    let mut tx = load_transaction(directory)?;
    if tx.stage != Stage::Prepared || tx.parent != current_identity()? {
        return Err("cannot cancel an active installation".into());
    }
    tx.stage = Stage::RolledBack;
    write_json(&directory.join(JOURNAL), &tx)?;
    complete(
        &tx,
        false,
        false,
        "The update was not started; the existing application was left unchanged",
    )
}

pub fn pending(config: &Path) -> Result<bool, String> {
    let path = config.join(ACTIVE);
    if !path.exists() {
        return Ok(false);
    }
    let active: ActiveTransaction = read_json(&path)?;
    validate_id(&active.id)?;
    let tx: Transaction = read_json(&root(config).join(active.id).join(JOURNAL))?;
    Ok(!matches!(tx.stage, Stage::Committed | Stage::RolledBack))
}

pub fn launch_prepared(directory: &Path) -> Result<(), String> {
    let tx = load_transaction(directory)?;
    if tx.stage != Stage::Prepared || tx.parent != current_identity()? {
        return Err("update transaction is not owned by this application instance".into());
    }
    spawn_helper(directory, None)
}
fn spawn_helper(directory: &Path, recovery_parent: Option<ProcessIdentity>) -> Result<(), String> {
    let tx = load_transaction(directory)?;
    if update_file::hash_file(&directory.join("helper.exe"))? != tx.old.sha256 {
        return Err("update helper changed".into());
    }
    let mut command = Command::new(directory.join("helper.exe"));
    command.arg("--update-helper").arg(directory);
    if let Some(parent) = recovery_parent {
        command
            .arg("--recover")
            .arg(parent.pid.to_string())
            .arg(parent.created.to_string());
    }
    command
        .current_dir(directory)
        .spawn()
        .map_err(|e| format!("start update helper: {e}"))?;
    Ok(())
}

pub fn recover_before_start(paths: &RuntimePaths, is_update_start: bool) -> Result<bool, String> {
    if is_update_start || !paths.config_dir.join(ACTIVE).exists() {
        return Ok(false);
    }
    let active: ActiveTransaction = read_json(&paths.config_dir.join(ACTIVE))?;
    validate_id(&active.id)?;
    let directory = root(&paths.config_dir).join(&active.id);
    let tx = load_transaction(&directory)?;
    if tx.stage == Stage::Committed {
        let _ = finalize_committed(&directory, &tx);
        return Ok(false);
    }
    if tx.stage == Stage::RolledBack {
        let _ = fs::remove_file(paths.config_dir.join(ACTIVE));
        return Ok(false);
    }
    if tx.helper.as_ref().is_some_and(process_alive) {
        return Err("An XMic update is still in progress. Wait for it to finish before starting another instance.".into());
    }
    spawn_helper(&directory, Some(current_identity()?))?;
    Ok(true)
}

fn load_transaction(directory: &Path) -> Result<Transaction, String> {
    plain_directory(directory)?;
    let tx: Transaction = read_json(&directory.join(JOURNAL))?;
    validate_id(&tx.id)?;
    validate_id(&tx.task_id)?;
    validate_id(&tx.nonce)?;
    if tx.schema != 1
        || directory.canonicalize().map_err(|e| e.to_string())?
            != root(&tx.config)
                .join(&tx.id)
                .canonicalize()
                .map_err(|e| e.to_string())?
        || directory
            .file_name()
            .is_none_or(|name| name != tx.id.as_str())
        || !tx.target.is_absolute()
        || !tx.config.is_absolute()
        || tx
            .target
            .file_name()
            .is_none_or(|name| !name.to_string_lossy().eq_ignore_ascii_case("XMic.exe"))
    {
        return Err("invalid update transaction location or target".into());
    }
    plain_directory(&tx.config)?;
    plain_directory(&root(&tx.config))?;
    plain_directory(tx.target.parent().ok_or("invalid update target")?)?;
    if tx
        .settings
        .iter()
        .any(|s| !SETTINGS.contains(&s.name.as_str()))
        || tx.settings.len() > SETTINGS.len()
    {
        return Err("invalid settings backup names".into());
    }
    if tx
        .settings
        .iter()
        .map(|s| &s.name)
        .collect::<std::collections::HashSet<_>>()
        .len()
        != tx.settings.len()
    {
        return Err("duplicate settings backup names".into());
    }
    Ok(tx)
}

pub fn run_helper(args: &[OsString]) -> Result<(), String> {
    let directory = PathBuf::from(args.get(2).ok_or("missing update transaction")?);
    let mut tx = load_transaction(&directory)?;
    if std::env::current_exe()
        .map_err(|e| e.to_string())?
        .canonicalize()
        .map_err(|e| e.to_string())?
        != directory
            .join("helper.exe")
            .canonicalize()
            .map_err(|e| e.to_string())?
        || update_file::hash_file(&directory.join("helper.exe"))? != tx.old.sha256
    {
        return Err("invalid update helper executable".into());
    }
    let _lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .share_mode(0)
        .open(directory.join("helper.lock"))
        .map_err(|_| "another helper owns this update transaction".to_owned())?;
    if tx.stage == Stage::Committed {
        drop(_lock);
        let _ = finalize_committed(&directory, &tx);
        return Ok(());
    }
    if tx.stage == Stage::RolledBack {
        return Ok(());
    }
    tx.helper = Some(current_identity()?);
    write_json(&directory.join(JOURNAL), &tx)?;
    let recovery = args.get(3).is_some_and(|a| a == "--recover");
    if recovery {
        let number = |index: usize| {
            args.get(index)
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or("invalid recovery parent")
        };
        let pid = u32::try_from(number(4)?).map_err(|_| "invalid recovery parent")?;
        wait_parent(
            &ProcessIdentity {
                pid,
                created: number(5)?,
            },
            &tx.target,
        )?;
        if let Some(child) = &tx.child {
            if process_alive(child) {
                return Err(
                    "updated application is still running; recovery did not replace it".into(),
                );
            }
        }
        restore(&directory, &mut tx, false)?;
        launch_old(&tx)?;
        return Ok(());
    }
    if let Err(error) = install_and_confirm_startup(&directory, &mut tx) {
        let message = format!("XMic update was not committed: {error}");
        if tx.stage == Stage::Prepared {
            tx.stage = Stage::RolledBack;
            write_json(&directory.join(JOURNAL), &tx)?;
            complete(&tx, false, false, &message)?;
            launch_old(&tx)?;
        } else {
            if tx.child.as_ref().is_some_and(process_alive) {
                return Err("Updated XMic has not exited; recovery data was retained without replacing a running application".into());
            }
            let failed_start = tx.stage == Stage::AwaitingStartup && tx.child.is_some();
            if !failed_start
                && update_file::hash_file(&tx.target).as_deref() == Ok(tx.old.sha256.as_str())
            {
                tx.stage = Stage::RolledBack;
                write_json(&directory.join(JOURNAL), &tx)?;
                complete(&tx, false, false, &message)?;
            } else {
                restore(&directory, &mut tx, failed_start)?;
                write_json(
                    &tx.config.join("update-result.json"),
                    &UpdateResult {
                        task_id: tx.task_id.clone(),
                        success: false,
                        failed_start,
                        message,
                    },
                )?;
            }
            launch_old(&tx)?;
        }
    }
    if tx.stage == Stage::Committed {
        drop(_lock);
        let _ = finalize_committed(&directory, &tx);
    }
    Ok(())
}

fn install_and_confirm_startup(directory: &Path, tx: &mut Transaction) -> Result<(), String> {
    wait_parent(&tx.parent, &tx.target)?;
    if update_file::hash_file(&tx.target)? != tx.old.sha256 {
        return Err("the installed application changed before replacement".into());
    }
    if update_file::inspect(&directory.join("candidate.exe"))? != tx.new {
        return Err("staged update changed before installation".into());
    }
    backup_settings(directory, tx)?;
    tx.startup = Some(capture_startup_registration()?);
    tx.stage = Stage::BackedUp;
    write_json(&directory.join(JOURNAL), tx)?;
    tx.stage = Stage::Replacing;
    write_json(&directory.join(JOURNAL), tx)?;
    apply_with_elevation(directory, tx, false)?;
    let mut child = OwnedApplication::start(&tx.target, directory)?;
    tx.child = Some(child.identity.clone());
    tx.stage = Stage::AwaitingStartup;
    write_json(&directory.join(JOURNAL), tx)?;
    child.resume()?;
    let outcome = await_startup(directory, tx, &child);
    match outcome {
        Ok(()) => {
            tx.stage = Stage::Committed;
            write_json(&directory.join(JOURNAL), tx)?;
            while child.release().is_err() {
                if child.exited() {
                    child.released = true;
                    break;
                }
                thread::sleep(Duration::from_secs(1));
            }
            Ok(())
        }
        Err(failure) => {
            child.stop_and_wait()?;
            if failure.normal {
                restore(directory, tx, false)?;
                launch_old(tx)?;
                Ok(())
            } else {
                Err(failure.message)
            }
        }
    }
}

#[derive(Debug)]
struct StartupFailure {
    message: String,
    normal: bool,
}

fn read_startup_signal(directory: &Path) -> Option<StartupSignal> {
    read_json(&directory.join("startup.json")).ok()
}

fn startup_signal_after_exit(
    directory: &Path,
    previous: Option<StartupSignal>,
) -> Option<StartupSignal> {
    read_startup_signal(directory).or(previous)
}

fn startup_confirmed(
    tx: &Transaction,
    signal: Option<&StartupSignal>,
    exit_code: Option<u32>,
) -> Result<bool, StartupFailure> {
    let signal = signal.filter(|signal| {
        signal.nonce == tx.nonce
            && tx
                .child
                .as_ref()
                .is_some_and(|child| child.pid == signal.pid)
    });
    if signal.is_some_and(|signal| signal.status == StartupStatus::Ready) {
        return Ok(true);
    }
    if let Some(code) = exit_code.filter(|code| *code != 0) {
        return Err(StartupFailure {
            message: format!(
                "updated XMic exited before startup confirmation (exit code 0x{code:08x})"
            ),
            normal: false,
        });
    }
    if signal.is_some_and(|signal| signal.status == StartupStatus::NormalExit)
        || exit_code == Some(0)
    {
        return Err(StartupFailure {
            message: "XMic exited normally before startup confirmation".into(),
            normal: true,
        });
    }
    Ok(false)
}

fn await_startup(
    directory: &Path,
    tx: &Transaction,
    child: &OwnedApplication,
) -> Result<(), StartupFailure> {
    loop {
        let mut signal = read_startup_signal(directory);
        let exit_code = child.exit_code().map_err(|message| StartupFailure {
            message,
            normal: false,
        })?;
        if exit_code.is_some() {
            signal = startup_signal_after_exit(directory, signal);
        }
        if startup_confirmed(tx, signal.as_ref(), exit_code)? {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn backup_settings(directory: &Path, tx: &mut Transaction) -> Result<(), String> {
    let backup = directory.join("settings");
    fs::create_dir_all(&backup).map_err(|e| e.to_string())?;
    tx.settings.clear();
    for name in SETTINGS {
        let source = tx.config.join(name);
        let metadata = match fs::symlink_metadata(&source) {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("inspect application settings: {error}")),
        };
        if let Some(metadata) = &metadata {
            if !metadata.is_file()
                || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            {
                return Err("application settings cannot be links or special files".into());
            }
        }
        let existed = metadata.is_some();
        let sha256 = if let Some(metadata) = metadata {
            if metadata.len() > 4 * 1024 * 1024 {
                return Err("application settings are unexpectedly large".into());
            }
            let hash = update_file::hash_file(&source)?;
            copy_verified(&source, &backup.join(name), &hash)?;
            Some(hash)
        } else {
            None
        };
        tx.settings.push(SettingsBackup {
            name: (*name).into(),
            existed,
            sha256,
        });
    }
    Ok(())
}
fn restore_settings(directory: &Path, tx: &Transaction) -> Result<(), String> {
    for item in &tx.settings {
        let destination = tx.config.join(&item.name);
        if item.existed {
            replace_file(
                &directory.join("settings").join(&item.name),
                &destination,
                item.sha256
                    .as_deref()
                    .ok_or("missing settings backup hash")?,
            )?;
        } else if fs::symlink_metadata(&destination).is_ok() {
            fs::remove_file(&destination)
                .map_err(|e| format!("restore absent application settings: {e}"))?;
        }
    }
    Ok(())
}

fn restore(directory: &Path, tx: &mut Transaction, failed_start: bool) -> Result<(), String> {
    let had_backups = tx.stage != Stage::Prepared;
    tx.stage = Stage::Restoring;
    write_json(&directory.join(JOURNAL), tx)?;
    apply_with_elevation(directory, tx, true)?;
    if had_backups {
        restore_settings(directory, tx)?;
        if let Some(startup) = &tx.startup {
            restore_startup_registration(startup)?;
        }
    }
    if failed_start {
        let store = UpdaterStore::new(tx.config.clone());
        let mut snapshot = store.load();
        snapshot
            .state
            .record_failed_target(tx.failed_target.clone());
        store.save_state(&snapshot.state)?;
    }
    tx.stage = Stage::RolledBack;
    write_json(&directory.join(JOURNAL), tx)?;
    complete(tx, false, failed_start, "The unfinished update was rolled back; the previous application and settings were restored")
}
fn complete(
    tx: &Transaction,
    success: bool,
    failed_start: bool,
    message: &str,
) -> Result<(), String> {
    write_json(
        &tx.config.join("update-result.json"),
        &UpdateResult {
            task_id: tx.task_id.clone(),
            success,
            failed_start,
            message: message.into(),
        },
    )?;
    if tx.config.join(ACTIVE).exists() {
        let active: ActiveTransaction = read_json(&tx.config.join(ACTIVE))?;
        if active.id == tx.id {
            fs::remove_file(tx.config.join(ACTIVE)).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn finalize_committed(directory: &Path, tx: &Transaction) -> Result<(), String> {
    complete(tx, true, false, "XMic updated successfully")?;
    cleanup_committed(directory, tx);
    Ok(())
}

fn mark_transfer_committed(tx: &Transaction) -> Result<(), String> {
    let store = TransferStore::new(tx.config.clone());
    let path = tx.config.join("file-update.json");
    if !path.exists() {
        return Ok(());
    }
    let mut task: FileUpdateTask = read_json(&path)?;
    if task.id != tx.task_id {
        return Err("file-update state belongs to another transaction".into());
    }
    task.phase = TransferPhase::Committed;
    task.error = None;
    store.save(&task)
}

fn schedule_transaction_cleanup(directory: &Path, id: &str) -> Result<(), String> {
    let script = std::env::temp_dir().join(format!("xmic-update-cleanup-{id}.cmd"));
    let script_text = r#"@echo off
setlocal
:retry
 del /f /q "%XMIC_UPDATE_DIRECTORY%\helper.exe" >nul 2>&1
 if exist "%XMIC_UPDATE_DIRECTORY%\helper.exe" (
   timeout /t 1 /nobreak >nul
   goto retry
 )
 del /f /q "%XMIC_UPDATE_DIRECTORY%\helper.lock" >nul 2>&1
 del /f /q "%XMIC_UPDATE_DIRECTORY%\previous.exe" >nul 2>&1
 del /f /q "%XMIC_UPDATE_DIRECTORY%\candidate.exe" >nul 2>&1
 del /f /q "%XMIC_UPDATE_DIRECTORY%\startup.json" >nul 2>&1
 del /f /q "%XMIC_UPDATE_DIRECTORY%\health.json" >nul 2>&1
 del /f /q "%XMIC_UPDATE_DIRECTORY%\transaction.json" >nul 2>&1
 rmdir /s /q "%XMIC_UPDATE_DIRECTORY%\settings" >nul 2>&1
 rmdir /s /q "%XMIC_UPDATE_DIRECTORY%" >nul 2>&1
 del /f /q "%XMIC_UPDATE_SCRIPT%" >nul 2>&1
"#;
    fs::write(&script, script_text).map_err(|e| format!("write update cleanup script: {e}"))?;
    let parent = directory
        .parent()
        .ok_or("update transaction has no parent directory")?;
    Command::new("cmd.exe")
        .args(["/D", "/C"])
        .arg(&script)
        .current_dir(parent)
        .env("XMIC_UPDATE_DIRECTORY", directory)
        .env("XMIC_UPDATE_SCRIPT", &script)
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|e| format!("start update cleanup: {e}"))?;
    Ok(())
}

fn cleanup_committed(directory: &Path, tx: &Transaction) {
    let _ = mark_transfer_committed(tx);
    for file in [
        "previous.exe",
        "candidate.exe",
        "startup.json",
        "health.json",
        JOURNAL,
    ] {
        let _ = fs::remove_file(directory.join(file));
    }
    let _ = fs::remove_dir_all(directory.join("settings"));
    if let Ok(cache) = TransferStore::new(tx.config.clone()).cache_dir(&tx.task_id) {
        let _ = fs::remove_dir_all(cache);
    }
    let _ = schedule_transaction_cleanup(directory, &tx.id);
}
fn launch_old(tx: &Transaction) -> Result<(), String> {
    Command::new(&tx.target)
        .current_dir(tx.target.parent().unwrap())
        .spawn()
        .map_err(|e| format!("restart the previous application: {e}"))?;
    Ok(())
}

fn apply_with_elevation(directory: &Path, tx: &Transaction, restoring: bool) -> Result<(), String> {
    match apply_files(directory, tx, restoring) {
        Ok(()) => Ok(()),
        Err(original) => {
            if tx.installation.is_none() {
                return Err(original);
            }
            elevate_step(directory, restoring)?;
            let expected = if restoring { &tx.old } else { &tx.new };
            if update_file::hash_file(&tx.target)? != expected.sha256 {
                return Err("elevated replacement did not produce the expected executable".into());
            }
            Ok(())
        }
    }
}
fn apply_files(directory: &Path, tx: &Transaction, restoring: bool) -> Result<(), String> {
    let (source, expected) = if restoring {
        (directory.join("previous.exe"), &tx.old)
    } else {
        (directory.join("candidate.exe"), &tx.new)
    };
    if update_file::inspect(&source)? != *expected {
        return Err("transaction executable identity changed".into());
    }
    let current = update_file::hash_file(&tx.target)?;
    if current != tx.old.sha256 && current != tx.new.sha256 {
        return Err("refusing to replace an unrelated executable".into());
    }
    if let Some(installation) = &tx.installation {
        set_registered_version(
            &tx.target,
            installation,
            installation.display_version.as_deref(),
        )?;
    }
    replace_file(&source, &tx.target, &expected.sha256)?;
    if let Some(installation) = &tx.installation {
        set_registered_version(
            &tx.target,
            installation,
            if restoring {
                installation.display_version.as_deref()
            } else {
                Some(&tx.new.version)
            },
        )?;
    }
    Ok(())
}
fn copy_verified(source: &Path, destination: &Path, expected_hash: &str) -> Result<(), String> {
    let mut input = update_file::open_read(source)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(destination)
        .map_err(|e| format!("stage update file: {e}"))?;
    std::io::copy(&mut input, &mut output).map_err(|e| e.to_string())?;
    output.flush().map_err(|e| e.to_string())?;
    output.sync_all().map_err(|e| e.to_string())?;
    drop(output);
    if update_file::hash_file(destination)? != expected_hash {
        return Err("staged file SHA256 mismatch".into());
    }
    Ok(())
}
fn replace_file(source: &Path, destination: &Path, expected_hash: &str) -> Result<(), String> {
    let stage = destination
        .parent()
        .ok_or("replacement target has no directory")?
        .join(format!(".xmic-update-{}.tmp", new_id()?));
    let result = copy_verified(source, &stage, expected_hash).and_then(|()| {
        atomic_replace(&stage, destination).map_err(|e| format!("replace application file: {e}"))
    });
    if result.is_err() {
        let _ = fs::remove_file(stage);
    }
    result
}

fn elevate_step(directory: &Path, restoring: bool) -> Result<(), String> {
    let helper = wide(directory.join("helper.exe").as_os_str())?;
    let path = directory
        .to_str()
        .ok_or("invalid update transaction path")?;
    if path.contains('"') {
        return Err("invalid transaction path".into());
    }
    let parameters = OsString::from(format!(
        "--update-admin \"{path}\" {}",
        if restoring { "restore" } else { "install" }
    ));
    let parameters = wide(&parameters)?;
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(helper.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|_| {
        "administrator permission was cancelled or could not be obtained".to_owned()
    })?;
    if info.hProcess.is_invalid() {
        return Err("cannot observe elevated update operation".into());
    }
    let wait = unsafe { WaitForSingleObject(info.hProcess, 120_000) };
    let mut code = 1;
    let exit = unsafe { GetExitCodeProcess(info.hProcess, &mut code) };
    unsafe {
        let _ = CloseHandle(info.hProcess);
    }
    if wait != WAIT_OBJECT_0 || exit.is_err() || code != 0 {
        return Err("elevated update operation did not finish successfully".into());
    }
    Ok(())
}
pub fn run_admin(args: &[OsString]) -> Result<(), String> {
    let directory = PathBuf::from(args.get(2).ok_or("missing update transaction")?);
    let tx = load_transaction(&directory)?;
    if std::env::current_exe()
        .map_err(|e| e.to_string())?
        .canonicalize()
        .map_err(|e| e.to_string())?
        != directory
            .join("helper.exe")
            .canonicalize()
            .map_err(|e| e.to_string())?
        || update_file::hash_file(&directory.join("helper.exe"))? != tx.old.sha256
        || !tx.helper.as_ref().is_some_and(process_alive)
    {
        return Err("elevated operation has no matching trusted coordinator".into());
    }
    let registration = registered_install(&tx.target)?
        .ok_or("elevated updates require the registered XMic installation")?;
    if tx.installation.as_ref() != Some(&registration)
        && !(registration.location
            == tx
                .installation
                .as_ref()
                .ok_or("missing installation identity")?
                .location
            && registration.machine == tx.installation.as_ref().unwrap().machine)
    {
        return Err("installation identity changed".into());
    }
    let restoring = match args.get(3).and_then(|s| s.to_str()) {
        Some("install") => false,
        Some("restore") => true,
        _ => return Err("invalid elevated update step".into()),
    };
    if !matches!(tx.stage, Stage::Replacing | Stage::Restoring) {
        return Err("update transaction is not ready for file replacement".into());
    }
    apply_files(&directory, &tx, restoring)
}

pub struct StartupConfirmation {
    directory: PathBuf,
    nonce: String,
    finished: bool,
}
impl StartupConfirmation {
    pub fn from_arguments(args: &[OsString], paths: &RuntimePaths) -> Result<Option<Self>, String> {
        let Some(index) = args.iter().position(|arg| arg == "--update-start") else {
            return Ok(None);
        };
        let directory = PathBuf::from(args.get(index + 1).ok_or("missing update start identity")?);
        let tx = load_transaction(&directory)?;
        if tx.target != paths.executable.canonicalize().map_err(|e| e.to_string())?
            || tx.child.as_ref() != Some(&current_identity()?)
            || tx.stage != Stage::AwaitingStartup
            || update_file::hash_file(&paths.executable)? != tx.new.sha256
        {
            return Err("invalid update startup identity".into());
        }
        Ok(Some(Self {
            directory,
            nonce: tx.nonce,
            finished: false,
        }))
    }

    pub fn ready(&mut self) -> Result<(), String> {
        self.write(StartupStatus::Ready)
    }

    pub fn normal_exit(&mut self) -> Result<(), String> {
        self.write(StartupStatus::NormalExit)
    }

    fn write(&mut self, status: StartupStatus) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        let tx = load_transaction(&self.directory)?;
        if matches!(tx.stage, Stage::Committed | Stage::RolledBack) {
            self.finished = true;
            return Ok(());
        }
        if tx.stage != Stage::AwaitingStartup
            || tx.nonce != self.nonce
            || tx.child.as_ref() != Some(&current_identity()?)
        {
            return Err("update startup identity changed".into());
        }
        write_json(
            &self.directory.join("startup.json"),
            &StartupSignal {
                nonce: self.nonce.clone(),
                pid: std::process::id(),
                status,
            },
        )?;
        self.finished = true;
        Ok(())
    }
}

struct OwnedApplication {
    process: HANDLE,
    thread: HANDLE,
    job: HANDLE,
    identity: ProcessIdentity,
    released: bool,
}
impl OwnedApplication {
    fn start(executable: &Path, directory: &Path) -> Result<Self, String> {
        let app = wide(executable.as_os_str())?;
        let command = format!(
            "\"{}\" --update-start \"{}\"",
            executable.to_str().ok_or("invalid application path")?,
            directory.to_str().ok_or("invalid transaction path")?
        );
        let mut command = wide(OsString::from(command).as_os_str())?;
        let cwd = wide(executable.parent().unwrap().as_os_str())?;
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|e| format!("create update process job: {e}"))?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if let Err(error) = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } {
            unsafe {
                let _ = CloseHandle(job);
            }
            return Err(error.to_string());
        }
        if let Err(error) = unsafe {
            CreateProcessW(
                PCWSTR(app.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_SUSPENDED,
                None,
                PCWSTR(cwd.as_ptr()),
                &startup,
                &mut process,
            )
        } {
            unsafe {
                let _ = CloseHandle(job);
            }
            return Err(format!("start updated application: {error}"));
        }
        if let Err(error) = unsafe { AssignProcessToJobObject(job, process.hProcess) } {
            unsafe {
                let _ = TerminateProcess(process.hProcess, 1);
                let _ = WaitForSingleObject(process.hProcess, 10000);
                let _ = CloseHandle(process.hThread);
                let _ = CloseHandle(process.hProcess);
                let _ = CloseHandle(job);
            }
            return Err(format!("own updated application process: {error}"));
        }
        let identity = match process_identity(process.hProcess, process.dwProcessId) {
            Ok(identity) => identity,
            Err(error) => {
                unsafe {
                    let _ = TerminateJobObject(job, 1);
                    let _ = WaitForSingleObject(process.hProcess, 10000);
                    let _ = CloseHandle(process.hThread);
                    let _ = CloseHandle(process.hProcess);
                    let _ = CloseHandle(job);
                }
                return Err(error);
            }
        };
        Ok(Self {
            process: process.hProcess,
            thread: process.hThread,
            job,
            identity,
            released: false,
        })
    }
    fn resume(&self) -> Result<(), String> {
        if unsafe { ResumeThread(self.thread) } == u32::MAX {
            Err("cannot resume updated application".into())
        } else {
            Ok(())
        }
    }
    fn exited(&self) -> bool {
        (unsafe { WaitForSingleObject(self.process, 0) }) == WAIT_OBJECT_0
    }
    fn exit_code(&self) -> Result<Option<u32>, String> {
        if !self.exited() {
            return Ok(None);
        }
        let mut code = 0;
        unsafe { GetExitCodeProcess(self.process, &mut code) }
            .map_err(|e| format!("read updated application exit code: {e}"))?;
        Ok(Some(code))
    }
    fn stop_and_wait(&mut self) -> Result<(), String> {
        unsafe { TerminateJobObject(self.job, 1) }.map_err(|e| e.to_string())?;
        for _ in 0..150 {
            let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            unsafe {
                QueryInformationJobObject(
                    Some(self.job),
                    JobObjectBasicAccountingInformation,
                    (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    std::mem::size_of_val(&accounting) as u32,
                    None,
                )
            }
            .map_err(|e| e.to_string())?;
            if accounting.ActiveProcesses == 0 {
                self.released = true;
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err("updated processes did not exit; recovery files have been retained".into())
    }
    fn release(&mut self) -> Result<(), String> {
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        unsafe {
            SetInformationJobObject(
                self.job,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        }
        .map_err(|e| e.to_string())?;
        self.released = true;
        Ok(())
    }
}
impl Drop for OwnedApplication {
    fn drop(&mut self) {
        unsafe {
            if !self.released {
                let _ = TerminateJobObject(self.job, 1);
            }
            let _ = CloseHandle(self.thread);
            let _ = CloseHandle(self.process);
            let _ = CloseHandle(self.job);
        }
    }
}

#[cfg(test)]
mod tests;
