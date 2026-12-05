//! Static inspection of update executables. Candidate code is never loaded or executed.
use crate::updater::AppVersion;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
};
use windows::{
    core::PCWSTR,
    Win32::{Foundation::HWND, Security::WinTrust::*, Storage::FileSystem::*},
};

pub const MAX_EXECUTABLE_BYTES: u64 = 256 * 1024 * 1024;
pub const UPDATE_PROTOCOL: &str = "2";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InspectedFile {
    pub version: String,
    pub size: u64,
    pub sha256: String,
    pub update_protocol: Option<String>,
    pub signed: bool,
}

pub fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = open_read(path)?;
    hash_reader(&mut file)
}

fn hash_reader(reader: &mut impl Read) -> Result<String, String> {
    let mut hash = Sha256::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let count = reader
            .read(&mut chunk)
            .map_err(|e| format!("read update file: {e}"))?;
        if count == 0 {
            break;
        }
        hash.update(&chunk[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn open_read(path: &Path) -> Result<File, String> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|e| format!("inspect update file: {e}"))?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("update file must be a regular file, not a link".into());
    }
    File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(path)
        .map_err(|e| format!("open update file: {e}"))
}

use std::os::windows::fs::MetadataExt;

pub fn inspect(path: &Path) -> Result<InspectedFile, String> {
    let mut file = open_read(path)?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    if !(512..=MAX_EXECUTABLE_BYTES).contains(&size) {
        return Err("update executable has an invalid size (maximum 256 MiB)".into());
    }
    let mut header = vec![0u8; size.min(1024 * 1024) as usize];
    file.read_exact(&mut header).map_err(|e| e.to_string())?;
    let certificate_present = check_pe(&header, size)?;
    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let length = unsafe { GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None) };
    if length == 0 || length > 4 * 1024 * 1024 {
        return Err("XMic version resources are missing or invalid".into());
    }
    let mut data = vec![0u8; length as usize];
    unsafe {
        GetFileVersionInfoW(
            PCWSTR(wide.as_ptr()),
            None,
            length,
            data.as_mut_ptr().cast(),
        )
    }
    .map_err(|_| "cannot read XMic version resources".to_owned())?;
    let fixed = query(&data, "\\")?;
    if fixed.len() < std::mem::size_of::<VS_FIXEDFILEINFO>() {
        return Err("invalid fixed version resource".into());
    }
    let info = unsafe { std::ptr::read_unaligned(fixed.as_ptr().cast::<VS_FIXEDFILEINFO>()) };
    if info.dwSignature != 0xfeef04bd
        || info.dwFileType != 1
        || info.dwFileVersionLS & 0xffff != 0
        || info.dwFileFlags.0 & (VS_FF_PRERELEASE.0 | VS_FF_PATCHED.0) != 0
    {
        return Err("update must be a stable XMic application executable".into());
    }
    let version = format!(
        "{}.{}.{}",
        info.dwFileVersionMS >> 16,
        info.dwFileVersionMS & 0xffff,
        info.dwFileVersionLS >> 16
    );
    AppVersion::parse(&version)?;
    let translations = query(&data, "\\VarFileInfo\\Translation")?;
    if translations.len() < 4 || translations.len() % 4 != 0 {
        return Err("invalid version resource languages".into());
    }
    let translation = &translations[..4];
    let prefix = format!(
        "\\StringFileInfo\\{:04x}{:04x}\\",
        u16::from_le_bytes([translation[0], translation[1]]),
        u16::from_le_bytes([translation[2], translation[3]])
    );
    for (name, expected) in [
        ("ProductName", "XMic"),
        ("InternalName", "XMic"),
        ("OriginalFilename", "XMic.exe"),
        ("FileDescription", "XMic native microphone processor"),
        ("ProductVersion", &version),
    ] {
        if query_string(&data, &format!("{prefix}{name}"))?.as_deref() != Some(expected) {
            return Err(format!(
                "file is not the XMic main executable: invalid {name}"
            ));
        }
    }
    let update_protocol = query_string(&data, &format!("{prefix}XMicUpdateProtocol"))?;
    if certificate_present {
        verify_signature(&wide)?;
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let sha256 = hash_reader(&mut file)?;
    Ok(InspectedFile {
        version,
        size,
        sha256,
        update_protocol,
        signed: certificate_present,
    })
}

pub fn inspect_upgrade(path: &Path, installed: &str) -> Result<InspectedFile, String> {
    let inspected = inspect(path)?;
    match AppVersion::parse(&inspected.version)?.cmp(&AppVersion::parse(installed)?) {
        std::cmp::Ordering::Equal => {
            return Err("the downloaded XMic version is already installed".into())
        }
        std::cmp::Ordering::Less => return Err("downgrading XMic is not supported".into()),
        std::cmp::Ordering::Greater => {}
    }
    if inspected.update_protocol.as_deref() != Some(UPDATE_PROTOCOL) {
        return Err("this XMic file does not support the safe update and recovery protocol".into());
    }
    Ok(inspected)
}

fn query<'a>(data: &'a [u8], key: &str) -> Result<&'a [u8], String> {
    query_optional(data, key)?.ok_or_else(|| "required XMic version resource is missing".into())
}

fn query_optional<'a>(data: &'a [u8], key: &str) -> Result<Option<&'a [u8]>, String> {
    let key_wide = key.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let mut value = std::ptr::null_mut();
    let mut length = 0;
    if !unsafe {
        VerQueryValueW(
            data.as_ptr().cast(),
            PCWSTR(key_wide.as_ptr()),
            &mut value,
            &mut length,
        )
    }
    .as_bool()
    {
        return Ok(None);
    }
    let bytes = if key.starts_with("\\StringFileInfo\\") {
        length as usize * 2
    } else {
        length as usize
    };
    let offset = (value as usize)
        .checked_sub(data.as_ptr() as usize)
        .ok_or("invalid resource pointer")?;
    let end = offset.checked_add(bytes).ok_or("invalid resource length")?;
    data.get(offset..end)
        .map(Some)
        .ok_or_else(|| "version resource lies outside its buffer".into())
}

fn query_string(data: &[u8], key: &str) -> Result<Option<String>, String> {
    let Some(value) = query_optional(data, key)? else {
        return Ok(None);
    };
    if value.len() % 2 != 0 {
        return Err("invalid version resource string".into());
    }
    let mut units = value
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect::<Vec<_>>();
    while units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16(&units)
        .map(Some)
        .map_err(|_| "invalid version resource Unicode".into())
}

fn number16(data: &[u8], offset: usize) -> Result<u16, String> {
    let b = data
        .get(offset..offset + 2)
        .ok_or("truncated executable header")?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}
fn number32(data: &[u8], offset: usize) -> Result<u32, String> {
    let b = data
        .get(offset..offset + 4)
        .ok_or("truncated executable header")?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn check_pe(header: &[u8], file_size: u64) -> Result<bool, String> {
    if header.get(..2) != Some(b"MZ") {
        return Err(
            "download is not a Windows executable (a web page or archive is not supported)".into(),
        );
    }
    let pe = number32(header, 0x3c)? as usize;
    if pe < 64 || pe > header.len().saturating_sub(264) || header.get(pe..pe + 4) != Some(b"PE\0\0")
    {
        return Err("invalid PE executable header".into());
    }
    let count = number16(header, pe + 6)? as usize;
    let optional_size = number16(header, pe + 20)? as usize;
    if number16(header, pe + 4)? != 0x8664 || number16(header, pe + 24)? != 0x20b {
        return Err("update must be a Windows x64 executable".into());
    }
    if !(1..=96).contains(&count)
        || optional_size < 152
        || number16(header, pe + 22)? & 0x2002 != 2
        || number16(header, pe + 24 + 68)? != 2
    {
        return Err("invalid XMic executable layout".into());
    }
    let sections = pe + 24 + optional_size;
    for index in 0..count {
        let section = sections + index * 40;
        let size = number32(header, section + 16)? as u64;
        let offset = number32(header, section + 20)? as u64;
        if offset.checked_add(size).is_none_or(|end| end > file_size) {
            return Err("executable section is truncated".into());
        }
    }
    let cert_offset = number32(header, pe + 24 + 144)? as u64;
    let cert_size = number32(header, pe + 24 + 148)? as u64;
    if (cert_size == 0) != (cert_offset == 0)
        || cert_offset
            .checked_add(cert_size)
            .is_none_or(|end| end > file_size)
    {
        return Err("invalid executable certificate table".into());
    }
    Ok(cert_size != 0)
}

fn verify_signature(path: &[u16]) -> Result<(), String> {
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path.as_ptr()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
        ..Default::default()
    };
    let mut policy = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let status = unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut policy,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut policy,
            (&mut data as *mut WINTRUST_DATA).cast(),
        );
    }
    if status != 0 {
        return Err(
            "the downloaded executable has an invalid or untrusted embedded signature".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn header() -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[..2].copy_from_slice(b"MZ");
        h[0x3c..0x40].copy_from_slice(&64u32.to_le_bytes());
        h[64..68].copy_from_slice(b"PE\0\0");
        h[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        h[70..72].copy_from_slice(&1u16.to_le_bytes());
        h[84..86].copy_from_slice(&240u16.to_le_bytes());
        h[86..88].copy_from_slice(&2u16.to_le_bytes());
        h[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
        h[156..158].copy_from_slice(&2u16.to_le_bytes());
        h
    }
    #[test]
    fn pe_inspection_rejects_non_executables_and_wrong_architectures() {
        assert!(check_pe(b"<html>error</html>", 512).is_err());
        assert!(check_pe(&header(), 512).is_ok());
        let mut h = header();
        h[68..70].copy_from_slice(&0x14cu16.to_le_bytes());
        assert!(check_pe(&h, 512).is_err());
        let mut h = header();
        h[86..88].copy_from_slice(&0x2002u16.to_le_bytes());
        assert!(check_pe(&h, 512).is_err());
    }
    #[test]
    fn pe_inspection_bounds_sections_and_certificates() {
        let mut h = header();
        h[344..348].copy_from_slice(&4096u32.to_le_bytes());
        assert!(check_pe(&h, 512).is_err());
        let mut h = header();
        h[232..236].copy_from_slice(&500u32.to_le_bytes());
        h[236..240].copy_from_slice(&128u32.to_le_bytes());
        assert!(check_pe(&h, 512).is_err());
        let mut h = header();
        h[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(check_pe(&h, 512).is_err());
    }
    #[test]
    fn hashing_uses_the_complete_file_contents() {
        assert_eq!(
            hash_reader(&mut std::io::Cursor::new(b"abc")).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
