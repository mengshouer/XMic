//! Per-user Windows startup registration. All writes require an explicit caller action.
use std::{os::windows::ffi::OsStrExt, path::Path};
use windows::{
    core::{w, PCWSTR},
    Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*},
};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME: PCWSTR = w!("XMic");

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartupRegistration {
    run: Option<Vec<u8>>,
    approved: Option<Vec<u8>>,
}

pub fn capture_startup_registration() -> Result<StartupRegistration, String> {
    Ok(StartupRegistration {
        run: read_value(RUN, RRF_RT_REG_SZ)?,
        approved: read_value(APPROVED, RRF_RT_REG_BINARY)?,
    })
}

pub fn restore_startup_registration(registration: &StartupRegistration) -> Result<(), String> {
    if registration
        .run
        .as_ref()
        .is_some_and(|data| data.len() > 65536 || data.len() % 2 != 0)
        || registration
            .approved
            .as_ref()
            .is_some_and(|data| data.len() > 65536)
    {
        return Err("invalid saved startup registration".into());
    }
    if read_value(RUN, RRF_RT_REG_SZ)? != registration.run {
        write_value(RUN, REG_SZ, registration.run.as_deref())?;
    }
    if read_value(APPROVED, RRF_RT_REG_BINARY)? != registration.approved {
        write_value(APPROVED, REG_BINARY, registration.approved.as_deref())?;
    }
    Ok(())
}

pub fn launch_at_login_enabled() -> Result<bool, String> {
    if read_value(RUN, RRF_RT_REG_SZ)?.is_none() {
        return Ok(false);
    }
    let approved = read_value(APPROVED, RRF_RT_REG_BINARY)?;
    Ok(approved.as_deref().is_none_or(startup_approved))
}

/// The registered path is always quoted; Windows executable paths cannot contain a double quote.
pub fn set_launch_at_login(executable: &Path, enabled: bool) -> Result<(), String> {
    if enabled {
        let command = startup_command(executable)?;
        let previous_run = read_value(RUN, RRF_RT_REG_SZ)?;
        let previous_approved = read_value(APPROVED, RRF_RT_REG_BINARY)?;
        let bytes: Vec<u8> = command.into_iter().flat_map(u16::to_le_bytes).collect();
        let mut approval = [0u8; 12];
        approval[0] = 2;
        if let Err(error) = write_value(RUN, REG_SZ, Some(&bytes))
            .and_then(|()| write_value(APPROVED, REG_BINARY, Some(&approval)))
        {
            let run_rollback = write_value(RUN, REG_SZ, previous_run.as_deref());
            let approval_rollback = write_value(APPROVED, REG_BINARY, previous_approved.as_deref());
            if run_rollback.is_err() || approval_rollback.is_err() {
                return Err(format!(
                    "{error}; restoring the previous startup registration failed"
                ));
            }
            return Err(error);
        }
    } else {
        write_value(RUN, REG_SZ, None)?;
    }
    Ok(())
}

fn startup_command(executable: &Path) -> Result<Vec<u16>, String> {
    if !executable.is_absolute() {
        return Err("startup executable must have an absolute path".into());
    }
    let path: Vec<u16> = executable.as_os_str().encode_wide().collect();
    if path.iter().any(|c| *c == 0 || *c == b'"' as u16) {
        return Err("startup executable contains an invalid character".into());
    }
    Ok(std::iter::once(b'"' as u16)
        .chain(path)
        .chain("\" --autostart".encode_utf16())
        .chain(Some(0))
        .collect())
}

fn read_value(subkey: PCWSTR, flags: REG_ROUTINE_FLAGS) -> Result<Option<Vec<u8>>, String> {
    let mut size = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            NAME,
            flags,
            None,
            None,
            Some(&mut size),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status
        .ok()
        .map_err(|e| format!("read startup value size: {e}"))?;
    if size > 65536 {
        return Err("startup value is unexpectedly large".into());
    }
    let mut data = vec![0u8; size as usize];
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            NAME,
            flags,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
    }
    .map_err(|e| format!("read startup value: {e}"))?;
    data.truncate(size as usize);
    Ok(Some(data))
}

fn write_value(path: PCWSTR, kind: REG_VALUE_TYPE, data: Option<&[u8]>) -> Result<(), String> {
    let status = if let Some(data) = data {
        let key = create_key(path)?;
        unsafe { RegSetValueExW(key.0, NAME, None, kind, Some(data)) }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, path, NAME) }
    };
    if status == ERROR_FILE_NOT_FOUND && data.is_none() {
        return Ok(());
    }
    status
        .ok()
        .map_err(|e| format!("update login startup: {e}"))
}

fn create_key(path: PCWSTR) -> Result<Key, String> {
    let mut key = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            path,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .ok()
    }
    .map_err(|e| format!("open startup registry key: {e}"))?;
    Ok(Key(key))
}
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn startup_approved(bytes: &[u8]) -> bool {
    // A task-manager disabled registration carries a nonzero disable timestamp.
    bytes.len() < 8 || bytes[bytes.len() - 8..].iter().all(|b| *b == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_command_quotes_spaces_and_preserves_unicode() {
        let command = startup_command(Path::new("C:\\Program Files\\XMic 中文\\XMic.exe")).unwrap();
        assert_eq!(
            String::from_utf16(&command[..command.len() - 1]).unwrap(),
            "\"C:\\Program Files\\XMic 中文\\XMic.exe\" --autostart"
        );
        assert!(startup_command(Path::new("XMic.exe")).is_err());
    }
    #[test]
    fn task_manager_can_disable_a_run_registration() {
        let enabled = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let disabled = [3, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0];
        assert!(startup_approved(&enabled));
        assert!(!startup_approved(&disabled));
    }
}
