//! File-update identities and persisted state, independent of manifest discovery.
use crate::{
    update_file::{self, InspectedFile},
    updater::{parse_https_url, AppVersion, Distribution},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use xmic_platform_windows::atomic_replace;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProxyMode {
    #[default]
    System,
    Direct,
    Http,
}
impl ProxyMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Direct, Self::Http];
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateProxy {
    #[serde(default)]
    pub mode: ProxyMode,
    #[serde(default)]
    pub address: Option<String>,
}
impl UpdateProxy {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(address) = &self.address {
            let u = url::Url::parse(address).map_err(|_| {
                "proxy must be an HTTP URL such as http://127.0.0.1:7890".to_owned()
            })?;
            if u.scheme() != "http"
                || u.host_str().is_none()
                || !u.username().is_empty()
                || u.password().is_some()
                || !matches!(u.path(), "" | "/")
                || u.query().is_some()
                || u.fragment().is_some()
                || address
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control())
                || address.contains('\\')
            {
                return Err(
                    "proxy must be an HTTP host and port without credentials, path or query".into(),
                );
            }
        }
        if self.mode == ProxyMode::Http && self.address.is_none() {
            return Err("enter the HTTP proxy address".into());
        }
        Ok(())
    }
    pub(crate) fn named_proxy(&self) -> Result<Option<String>, String> {
        self.validate()?;
        if self.mode != ProxyMode::Http {
            return Ok(None);
        }
        let url = url::Url::parse(self.address.as_deref().unwrap())
            .map_err(|_| "invalid proxy address".to_owned())?;
        Ok(Some(format!(
            "{}:{}",
            url.host_str().unwrap(),
            url.port_or_known_default().unwrap()
        )))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum UpdateOrigin {
    DirectFile {
        url: String,
    },
    Manifest {
        source_url: String,
        version: String,
        #[serde(default)]
        distribution: Distribution,
        package_url: String,
        #[serde(default)]
        official: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TransferPhase {
    Downloading,
    Paused,
    Inspecting,
    Ready,
    Installing,
    Committed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileUpdateTask {
    pub id: String,
    pub origin: UpdateOrigin,
    pub phase: TransferPhase,
    #[serde(default)]
    pub request_url: Option<String>,
    #[serde(default)]
    pub final_url: Option<String>,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub downloaded: u64,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub expected_size: Option<u64>,
    #[serde(default)]
    pub expected_version: Option<String>,
    #[serde(default)]
    pub inspected: Option<InspectedFile>,
    #[serde(default)]
    pub error: Option<String>,
}
impl FileUpdateTask {
    pub fn new(origin: UpdateOrigin) -> Result<Self, String> {
        let request_url = match &origin {
            UpdateOrigin::DirectFile { url } => Some(url.clone()),
            UpdateOrigin::Manifest { package_url, .. } => Some(package_url.clone()),
        };
        let task = Self {
            id: new_id()?,
            origin,
            phase: TransferPhase::Downloading,
            request_url,
            final_url: None,
            etag: None,
            downloaded: 0,
            total: None,
            expected_sha256: None,
            expected_size: None,
            expected_version: None,
            inspected: None,
            error: None,
        };
        task.validate()?;
        Ok(task)
    }
    pub fn validate(&self) -> Result<(), String> {
        validate_id(&self.id)?;
        match &self.origin {
            UpdateOrigin::DirectFile { url } => {
                parse_https_url(url)
                    .map_err(|_| "enter a complete HTTPS download URL".to_owned())?;
                if url.contains(['{', '}']) {
                    return Err("enter the actual file URL; templates are not supported".into());
                }
                if self.request_url.as_ref() != Some(url)
                    || self.expected_sha256.is_some()
                    || self.expected_size.is_some()
                    || self.expected_version.is_some()
                {
                    return Err("direct file task has inconsistent verification evidence".into());
                }
            }
            UpdateOrigin::Manifest {
                source_url,
                version,
                distribution,
                package_url,
                official,
            } => {
                parse_https_url(source_url)?;
                AppVersion::parse(version)?;
                parse_https_url(package_url)
                    .map_err(|_| "manifest task has an invalid package URL".to_owned())?;
                if self.request_url.as_ref() != Some(package_url)
                    || (*official && source_url != crate::updater::DEFAULT_MANIFEST_URL)
                {
                    return Err("manifest task has inconsistent source evidence".into());
                }
                let _ = distribution;
            }
        }
        for url in [&self.request_url, &self.final_url].into_iter().flatten() {
            parse_https_url(url)?;
        }
        if self.downloaded > update_file::MAX_EXECUTABLE_BYTES
            || self
                .total
                .is_some_and(|size| size == 0 || size > update_file::MAX_EXECUTABLE_BYTES)
            || self.total.is_some_and(|size| self.downloaded > size)
        {
            return Err("invalid file-update progress".into());
        }
        if self
            .expected_sha256
            .as_ref()
            .is_some_and(|s| !valid_hash(s))
        {
            return Err("invalid expected SHA256".into());
        }
        if let Some(file) = &self.inspected {
            AppVersion::parse(&file.version)?;
            if !valid_hash(&file.sha256)
                || file.size == 0
                || file.size > update_file::MAX_EXECUTABLE_BYTES
            {
                return Err("invalid inspected file record".into());
            }
        }
        if matches!(self.phase, TransferPhase::Ready | TransferPhase::Installing)
            && self.inspected.is_none()
        {
            return Err("ready file update is missing inspection evidence".into());
        }
        Ok(())
    }
    pub fn active(&self) -> bool {
        matches!(
            self.phase,
            TransferPhase::Downloading | TransferPhase::Inspecting | TransferPhase::Installing
        )
    }
    pub fn source_origin(&self) -> Option<String> {
        self.final_url
            .as_ref()
            .or(self.request_url.as_ref())
            .and_then(|url| parse_https_url(url).ok())
            .map(|url| url.origin().ascii_serialization())
    }
    pub fn expected_hash_verified(&self) -> bool {
        self.inspected
            .as_ref()
            .zip(self.expected_sha256.as_ref())
            .is_some_and(|(file, hash)| file.sha256.eq_ignore_ascii_case(hash))
    }
    pub fn official_hash_verified(&self) -> bool {
        matches!(&self.origin, UpdateOrigin::Manifest { official: true, .. })
            && self.expected_hash_verified()
    }
}

#[derive(Debug, Clone, Default)]
pub struct TransferSnapshot {
    pub task: Option<FileUpdateTask>,
    pub notice: Option<String>,
    pub install_request: Option<PathBuf>,
    pub worker_running: bool,
}

#[derive(Clone)]
pub struct TransferStore {
    config_dir: PathBuf,
}
impl TransferStore {
    pub fn new(config_dir: PathBuf) -> Self {
        Self { config_dir }
    }
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }
    fn state_path(&self) -> PathBuf {
        self.config_dir.join("file-update.json")
    }
    pub fn cache_dir(&self, id: &str) -> Result<PathBuf, String> {
        validate_id(id)?;
        let config =
            dunce::canonicalize(&self.config_dir).unwrap_or_else(|_| self.config_dir.clone());
        let profile = format!(
            "{:x}",
            Sha256::digest(config.as_os_str().to_string_lossy().as_bytes())
        );
        Ok(std::env::temp_dir()
            .join("XMic-updates")
            .join(&profile[..24])
            .join(id))
    }
    pub fn file_path(&self, id: &str) -> Result<PathBuf, String> {
        Ok(self.cache_dir(id)?.join("payload.part"))
    }
    pub fn load(&self, installed: &str) -> TransferSnapshot {
        let mut snapshot = TransferSnapshot::default();
        let path = self.state_path();
        if path.exists() {
            match read_json::<FileUpdateTask>(&path).and_then(|mut task| {
                task.validate()?;
                if matches!(
                    task.phase,
                    TransferPhase::Downloading | TransferPhase::Inspecting
                ) {
                    task.phase = TransferPhase::Paused;
                } else if task.phase == TransferPhase::Installing {
                    task.phase = if task.inspected.is_some() {
                        TransferPhase::Ready
                    } else {
                        TransferPhase::Paused
                    };
                }
                if task.phase == TransferPhase::Ready {
                    let inspected = task.inspected.as_ref().unwrap();
                    if AppVersion::parse(&inspected.version)? <= AppVersion::parse(installed)? {
                        task.phase = TransferPhase::Committed;
                    } else if update_file::inspect(&self.file_path(&task.id)?).as_ref()
                        != Ok(inspected)
                    {
                        task.phase = TransferPhase::Failed;
                        task.error = Some(
                            "downloaded file changed or was removed; download it again".into(),
                        );
                    }
                }
                Ok(task)
            }) {
                Ok(task) => snapshot.task = Some(task),
                Err(_) => {
                    snapshot.notice =
                        Some("Saved file-update state is invalid; start a new download".into())
                }
            }
        }
        if let Ok(result) = read_json::<UpdateResult>(&self.config_dir.join("update-result.json")) {
            snapshot.notice = Some(result.message);
            if !result.success
                && result.failed_start
                && snapshot
                    .task
                    .as_ref()
                    .is_some_and(|task| task.id == result.task_id)
            {
                if let Some(task) = &mut snapshot.task {
                    task.phase = TransferPhase::Failed;
                    task.error = Some(
                        "The update was rolled back; retry explicitly to download it again".into(),
                    );
                }
            }
        }
        snapshot
    }
    pub fn save(&self, task: &FileUpdateTask) -> Result<(), String> {
        task.validate()?;
        write_json(&self.state_path(), task)
    }
    pub fn clear(&self) -> Result<(), String> {
        match fs::remove_file(self.state_path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
    pub fn clear_notice(&self) -> Result<(), String> {
        match fs::remove_file(self.config_dir.join("update-result.json")) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct UpdateResult {
    pub task_id: String,
    pub success: bool,
    #[serde(default)]
    pub failed_start: bool,
    pub message: String,
}

pub(crate) fn valid_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit())
}
pub(crate) fn validate_id(id: &str) -> Result<(), String> {
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid update identity".into());
    }
    Ok(())
}
pub(crate) fn new_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "cannot create a secure update identity".to_owned())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let mut file = update_file::open_read(path)?;
    if file.metadata().map_err(|e| e.to_string())?.len() > 256 * 1024 {
        return Err("update state is too large".into());
    }
    use std::io::Read;
    let mut data = Vec::new();
    file.read_to_end(&mut data).map_err(|e| e.to_string())?;
    serde_json::from_slice(&data).map_err(|_| "invalid update state format".into())
}
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let parent = path.parent().ok_or("update state has no directory")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    if fs::symlink_metadata(parent)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("update directory cannot be a link".into());
    }
    let tmp = parent.join(format!(".update-{}.tmp", new_id()?));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        file.write_all(&serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        atomic_replace(&tmp, path).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_file_tasks_need_no_candidate_or_expected_hash() {
        let task = FileUpdateTask::new(UpdateOrigin::DirectFile {
            url: "https://example.test/download?file=xmic".into(),
        })
        .unwrap();
        assert!(task.expected_sha256.is_none());
        assert!(task.expected_version.is_none());
        assert!(task.inspected.is_none());
        assert!(task.validate().is_ok());
        assert!(!task.official_hash_verified());
        assert!(FileUpdateTask::new(UpdateOrigin::DirectFile {
            url: "https://example.test/{version}/XMic.exe".into()
        })
        .is_err());
    }
    #[test]
    fn displayed_download_origin_excludes_paths_queries_and_fragments() {
        let mut task = FileUpdateTask::new(UpdateOrigin::DirectFile {
            url: "https://updates.example.test/private/XMic.exe?token=fixture".into(),
        })
        .unwrap();
        assert_eq!(
            task.source_origin().as_deref(),
            Some("https://updates.example.test")
        );
        task.final_url = Some("https://cdn.example.test:8443/file?signature=fixture".into());
        assert_eq!(
            task.source_origin().as_deref(),
            Some("https://cdn.example.test:8443")
        );
    }

    #[test]
    fn proxy_modes_validate_without_changing_system_configuration() {
        for mode in [ProxyMode::System, ProxyMode::Direct] {
            assert!(UpdateProxy {
                mode,
                address: None
            }
            .validate()
            .is_ok());
        }
        assert_eq!(
            UpdateProxy {
                mode: ProxyMode::Http,
                address: Some("http://127.0.0.1:7890".into())
            }
            .named_proxy()
            .unwrap(),
            Some("127.0.0.1:7890".into())
        );
        for address in [
            "socks5://localhost:1080",
            "http://user:secret@localhost:7890",
            "http://localhost/path",
            "http://localhost/?query=1",
            "https://localhost:7890",
        ] {
            assert!(UpdateProxy {
                mode: ProxyMode::Http,
                address: Some(address.into())
            }
            .validate()
            .is_err());
        }
        assert!(UpdateProxy {
            mode: ProxyMode::Http,
            address: None
        }
        .validate()
        .is_err());
    }
    #[test]
    fn task_identity_cannot_escape_the_cache_directory() {
        let store = TransferStore::new(std::env::temp_dir().join("fixture-config"));
        for id in ["../escape", "", "0123", "../../../../../../../../../../xx"] {
            assert!(store.file_path(id).is_err());
        }
        let a = new_id().unwrap();
        let b = new_id().unwrap();
        assert_ne!(a, b);
        assert!(store.file_path(&a).unwrap().ends_with("payload.part"));
    }
    #[test]
    fn equivalent_existing_config_paths_share_cache_identity() {
        let config =
            std::env::temp_dir().join(format!("xmic-transfer-cache-{}", new_id().unwrap()));
        fs::create_dir_all(&config).unwrap();
        let canonical = config.canonicalize().unwrap();
        let id = new_id().unwrap();
        assert_eq!(
            TransferStore::new(config.clone()).cache_dir(&id).unwrap(),
            TransferStore::new(canonical).cache_dir(&id).unwrap()
        );
        let _ = fs::remove_dir_all(config);
    }
    #[test]
    fn direct_task_state_survives_restart_without_becoming_a_manifest_candidate() {
        let config =
            std::env::temp_dir().join(format!("xmic-transfer-state-{}", new_id().unwrap()));
        let store = TransferStore::new(config.clone());
        let mut task = FileUpdateTask::new(UpdateOrigin::DirectFile {
            url: "https://cdn.example.test/releases/current-XMic.exe?channel=stable".into(),
        })
        .unwrap();
        task.phase = TransferPhase::Paused;
        task.downloaded = 4096;
        task.total = Some(8192);
        task.etag = Some(r#""release-1""#.into());
        store.save(&task).unwrap();

        let restored = store.load("0.5.0").task.unwrap();
        assert_eq!(restored.origin, task.origin);
        assert_eq!(restored.phase, TransferPhase::Paused);
        assert_eq!(restored.downloaded, 4096);
        assert_eq!(restored.total, Some(8192));
        assert!(!restored.official_hash_verified());
        let _ = fs::remove_dir_all(config);
    }

    #[test]
    fn ready_record_with_missing_cached_file_is_not_restored_as_installable() {
        let config =
            std::env::temp_dir().join(format!("xmic-transfer-ready-{}", new_id().unwrap()));
        let store = TransferStore::new(config.clone());
        let mut task = FileUpdateTask::new(UpdateOrigin::DirectFile {
            url: "https://cdn.example.test/XMic.exe".into(),
        })
        .unwrap();
        task.phase = TransferPhase::Ready;
        task.total = Some(512);
        task.downloaded = 512;
        task.inspected = Some(InspectedFile {
            version: "0.6.0".into(),
            size: 512,
            sha256: "a".repeat(64),
            update_protocol: Some(update_file::UPDATE_PROTOCOL.into()),
            signed: false,
        });
        store.save(&task).unwrap();

        let restored = store.load("0.5.0").task.unwrap();
        assert_eq!(restored.phase, TransferPhase::Failed);
        assert!(restored
            .error
            .as_deref()
            .unwrap()
            .contains("changed or was removed"));
        let _ = fs::remove_dir_all(config);
    }

    #[test]
    fn direct_tasks_cannot_claim_manifest_verification() {
        let mut task = FileUpdateTask::new(UpdateOrigin::DirectFile {
            url: "https://example.test/XMic.exe".into(),
        })
        .unwrap();
        task.expected_sha256 = Some("a".repeat(64));
        assert!(task.validate().is_err());
    }

    #[test]
    fn manifest_tasks_bind_distribution_package_url_and_official_source() {
        let package_url = "https://github.com/mengshouer/XMic/releases/download/v0.6.0/XMic.exe";
        let task = FileUpdateTask::new(UpdateOrigin::Manifest {
            source_url: crate::updater::DEFAULT_MANIFEST_URL.into(),
            version: "0.6.0".into(),
            distribution: Distribution::Installer,
            package_url: package_url.into(),
            official: true,
        })
        .unwrap();
        assert_eq!(task.request_url.as_deref(), Some(package_url));
        assert!(task.validate().is_ok());
        assert!(!FileUpdateTask::new(UpdateOrigin::Manifest {
            source_url: crate::updater::DEFAULT_MANIFEST_URL.into(),
            version: "0.6.0".into(),
            distribution: Distribution::Installer,
            package_url: package_url.into(),
            official: false,
        })
        .unwrap()
        .official_hash_verified());
    }

    #[test]
    fn manifest_tasks_reject_an_official_non_default_source() {
        assert!(FileUpdateTask::new(UpdateOrigin::Manifest {
            source_url: "https://mirror.example.test/update.json".into(),
            version: "0.6.0".into(),
            distribution: Distribution::Standalone,
            package_url: "https://mirror.example.test/XMic.exe".into(),
            official: true,
        })
        .is_err());
    }

    #[test]
    fn committed_transfer_state_survives_restart() {
        let config =
            std::env::temp_dir().join(format!("xmic-transfer-committed-{}", new_id().unwrap()));
        let store = TransferStore::new(config.clone());
        let mut task = FileUpdateTask::new(UpdateOrigin::DirectFile {
            url: "https://cdn.example.test/XMic.exe".into(),
        })
        .unwrap();
        task.phase = TransferPhase::Committed;
        task.downloaded = 512;
        task.total = Some(512);
        task.inspected = Some(InspectedFile {
            version: "0.6.0".into(),
            size: 512,
            sha256: "a".repeat(64),
            update_protocol: Some(update_file::UPDATE_PROTOCOL.into()),
            signed: false,
        });
        store.save(&task).unwrap();
        let restored = store.load("0.5.0").task.unwrap();
        assert_eq!(restored.phase, TransferPhase::Committed);
        assert_eq!(restored.id, task.id);
        let _ = fs::remove_dir_all(config);
    }
}
