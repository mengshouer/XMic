//! Read-only identification of the executable registered by the NSIS installer.
use std::{
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use windows::{
    core::{w, PCWSTR},
    Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*},
};

const UNINSTALL: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\XMic");

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegisteredInstall {
    pub machine: bool,
    pub location: PathBuf,
    pub display_version: Option<String>,
}

pub fn registered_install(executable: &Path) -> Result<Option<RegisteredInstall>, String> {
    for (root, machine) in [(HKEY_CURRENT_USER, false), (HKEY_LOCAL_MACHINE, true)] {
        let location = read_string(root, w!("InstallLocation"))?;
        let binary = read_string(root, w!("MainBinaryName"))?;
        if registered_executable_matches(executable, location.as_deref(), binary.as_deref()) {
            return Ok(Some(RegisteredInstall {
                machine,
                location: executable
                    .parent()
                    .ok_or("installation directory is missing")?
                    .canonicalize()
                    .map_err(|e| e.to_string())?,
                display_version: read_string(root, w!("DisplayVersion"))?,
            }));
        }
    }
    Ok(None)
}

pub fn is_registered_install(executable: &Path) -> Result<bool, String> {
    registered_install(executable).map(|installation| installation.is_some())
}

pub fn set_registered_version(
    executable: &Path,
    installation: &RegisteredInstall,
    version: Option<&str>,
) -> Result<(), String> {
    let root = if installation.machine {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    };
    let location = read_string(root, w!("InstallLocation"))?;
    let binary = read_string(root, w!("MainBinaryName"))?;
    if !registered_executable_matches(executable, location.as_deref(), binary.as_deref())
        || executable
            .parent()
            .ok_or("installation directory is missing")?
            .canonicalize()
            .map_err(|e| e.to_string())?
            != installation.location
    {
        return Err("registered installation changed during the update".into());
    }
    let mut key = HKEY::default();
    unsafe {
        RegOpenKeyExW(
            root,
            UNINSTALL,
            None,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
            &mut key,
        )
        .ok()
    }
    .map_err(|e| format!("open installation version: {e}"))?;
    let result = if let Some(version) = version {
        if version.len() > 64 || version.contains('\0') {
            unsafe {
                let _ = RegCloseKey(key);
            }
            return Err("invalid installation version".into());
        }
        let bytes = version
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        unsafe { RegSetValueExW(key, w!("DisplayVersion"), None, REG_SZ, Some(&bytes)).ok() }
    } else {
        let status = unsafe { RegDeleteValueW(key, w!("DisplayVersion")) };
        if status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            status.ok()
        }
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    result.map_err(|e| format!("update installation version: {e}"))
}

fn registered_executable_matches(
    executable: &Path,
    location: Option<&str>,
    binary: Option<&str>,
) -> bool {
    let (Some(location), Some(binary)) = (location, binary) else {
        return false;
    };
    if !binary.eq_ignore_ascii_case("XMic.exe") {
        return false;
    }
    let directory = PathBuf::from(location.trim_matches('"'));
    if !directory.is_absolute() {
        return false;
    }
    let candidate = directory.join(binary);
    match (executable.canonicalize(), candidate.canonicalize()) {
        (Ok(executable), Ok(candidate)) => executable == candidate,
        _ => false,
    }
}

fn read_string(root: HKEY, name: PCWSTR) -> Result<Option<String>, String> {
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
    let mut size = 0;
    let status = unsafe { RegGetValueW(root, UNINSTALL, name, flags, None, None, Some(&mut size)) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status
        .ok()
        .map_err(|error| format!("read XMic installation metadata: {error}"))?;
    if size > 65536 || size % 2 != 0 {
        return Err("invalid XMic installation metadata size".into());
    }
    let mut data = vec![0u16; size as usize / 2];
    unsafe {
        RegGetValueW(
            root,
            UNINSTALL,
            name,
            flags,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
    }
    .map_err(|error| format!("read XMic installation metadata: {error}"))?;
    data.truncate(size as usize / 2);
    while data.last() == Some(&0) {
        data.pop();
    }
    let value = std::ffi::OsString::from_wide(&data)
        .into_string()
        .map_err(|_| "invalid XMic installation metadata text".to_owned())?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_registered_binary_matches_default_and_custom_directories() {
        let root = std::env::temp_dir().join(format!(
            "xmic-installation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for name in ["XMic", "Custom path 中文"] {
            let directory = root.join(name);
            std::fs::create_dir_all(&directory).unwrap();
            let executable = directory.join("XMic.exe");
            std::fs::write(&executable, b"fixture").unwrap();
            let location = directory.to_str().unwrap();
            assert!(registered_executable_matches(
                &executable,
                Some(location),
                Some("XMic.exe")
            ));
            assert!(registered_executable_matches(
                &executable,
                Some(&format!("\"{location}\"")),
                Some("XMic.exe")
            ));
            assert!(!registered_executable_matches(
                &executable,
                None,
                Some("XMic.exe")
            ));
            assert!(!registered_executable_matches(
                &executable,
                Some(location),
                Some("other.exe")
            ));
            assert!(!registered_executable_matches(
                &root.join("standalone/XMic.exe"),
                Some(location),
                Some("XMic.exe")
            ));
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
