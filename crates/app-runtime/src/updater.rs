use std::{
    collections::HashSet,
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    str::FromStr,
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use xmic_platform_windows::atomic_replace;

pub const MANIFEST_SCHEMA_VERSION: u16 = 1;
pub const UPDATER_STATE_SCHEMA_VERSION: u16 = 1;
pub const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/mengshouer/XMic/releases/latest/download/update.json";
pub const SETTINGS_FILE_NAME: &str = "updater-settings.json";
pub const STATE_FILE_NAME: &str = "updater-state.json";

fn schema_version() -> u16 {
    MANIFEST_SCHEMA_VERSION
}

fn updater_schema_version() -> u16 {
    UPDATER_STATE_SCHEMA_VERSION
}

fn default_check_on_startup() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct AppVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl AppVersion {
    pub fn parse(value: &str) -> Result<Self, String> {
        value.parse()
    }
}

impl FromStr for AppVersion {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        if value.is_empty() || value.starts_with('v') || value.contains(['-', '+']) {
            return Err(format!(
                "version must be a stable x.y.z value, got {value:?}"
            ));
        }
        let parts = value.split('.').collect::<Vec<_>>();
        if parts.len() != 3 {
            return Err(format!(
                "version must have three numeric components, got {value:?}"
            ));
        }
        let parse_component = |component: &str| {
            if component.is_empty()
                || component.len() > 1 && component.starts_with('0')
                || !component.chars().all(|ch| ch.is_ascii_digit())
            {
                return Err(format!("invalid version component {component:?}"));
            }
            component
                .parse::<u32>()
                .map_err(|_| format!("version component {component:?} is too large"))
        };
        Ok(Self {
            major: parse_component(parts[0])?,
            minor: parse_component(parts[1])?,
            patch: parse_component(parts[2])?,
        })
    }
}

impl fmt::Display for AppVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    Stable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Distribution {
    Installer,
    #[default]
    Standalone,
    Portable,
}

impl Distribution {
    pub const ALL: [Self; 3] = [Self::Installer, Self::Standalone, Self::Portable];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdatePackage {
    pub distribution: Distribution,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

impl UpdatePackage {
    fn validate(&self) -> Result<(), String> {
        validate_https_url(&self.url, "package URL")?;
        validate_sha256(&self.sha256)?;
        if self.size == 0 {
            return Err(format!("package {} has an empty size", self.distribution));
        }
        Ok(())
    }
}

impl fmt::Display for Distribution {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Installer => "installer",
            Self::Standalone => "standalone",
            Self::Portable => "portable",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateManifest {
    #[serde(default = "schema_version")]
    pub schema_version: u16,
    pub version: String,
    pub channel: UpdateChannel,
    pub published_at: String,
    #[serde(default)]
    pub release_notes: String,
    pub packages: Vec<UpdatePackage>,
}

impl UpdateManifest {
    pub fn validate(&self) -> Result<AppVersion, String> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(format!(
                "manifest schema {} is not supported by schema {}",
                self.schema_version, MANIFEST_SCHEMA_VERSION
            ));
        }
        if self.published_at.trim().is_empty() {
            return Err("manifest publishedAt must not be empty".to_owned());
        }
        let version = AppVersion::parse(&self.version)?;
        let mut distributions = HashSet::new();
        for package in &self.packages {
            package.validate()?;
            if !distributions.insert(package.distribution) {
                return Err(format!(
                    "manifest contains duplicate {} package",
                    package.distribution
                ));
            }
        }
        Ok(version)
    }

    pub fn candidate(
        &self,
        source_url: &str,
        current_version: &str,
        distribution: Distribution,
        state: &UpdaterState,
    ) -> Result<Option<UpdateCandidate>, String> {
        validate_https_url(source_url, "manifest URL")?;
        let version = self.validate()?;
        let current_version = AppVersion::parse(current_version)?;
        let Some(package) = self
            .packages
            .iter()
            .find(|package| package.distribution == distribution)
        else {
            return Ok(None);
        };
        if version <= current_version
            || state.is_failed_target(source_url, &self.version, distribution, &package.sha256)
        {
            return Ok(None);
        }
        Ok(Some(UpdateCandidate {
            source_url: source_url.to_owned(),
            version: self.version.clone(),
            release_notes: self.release_notes.clone(),
            package: package.clone(),
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCandidate {
    pub source_url: String,
    pub version: String,
    pub release_notes: String,
    pub package: UpdatePackage,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateAccessMode {
    #[default]
    Default,
    Mirror,
    CustomFile,
}

impl UpdateAccessMode {
    pub const ALL: [Self; 3] = [Self::Default, Self::Mirror, Self::CustomFile];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "StoredUpdaterPreferences")]
pub struct UpdaterPreferences {
    pub schema_version: u16,
    pub check_on_startup: bool,
    pub access_mode: UpdateAccessMode,
    pub manifest_url: Option<String>,
    pub download_url: Option<String>,
    pub mirror_prefix: Option<String>,
    pub proxy: crate::update_task::UpdateProxy,
    pub direct_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredUpdaterPreferences {
    #[serde(default = "updater_schema_version")]
    schema_version: u16,
    #[serde(default = "default_check_on_startup")]
    check_on_startup: bool,
    #[serde(default)]
    access_mode: Option<UpdateAccessMode>,
    #[serde(default)]
    manifest_url: Option<String>,
    #[serde(default)]
    download_url: Option<String>,
    #[serde(default)]
    mirror_prefix: Option<String>,
    #[serde(default)]
    proxy: crate::update_task::UpdateProxy,
    #[serde(default)]
    direct_url: Option<String>,
}

impl From<StoredUpdaterPreferences> for UpdaterPreferences {
    fn from(stored: StoredUpdaterPreferences) -> Self {
        let access_mode = stored.access_mode.unwrap_or_else(|| {
            if stored.download_url.is_some() {
                UpdateAccessMode::CustomFile
            } else if stored.mirror_prefix.is_some() {
                UpdateAccessMode::Mirror
            } else {
                UpdateAccessMode::Default
            }
        });
        let manifest_url = match (
            stored.access_mode,
            &stored.download_url,
            &stored.mirror_prefix,
        ) {
            (None, Some(_), Some(prefix)) => {
                let source = stored
                    .manifest_url
                    .as_deref()
                    .unwrap_or(DEFAULT_MANIFEST_URL);
                Some(if source.starts_with(prefix) {
                    source.to_owned()
                } else {
                    format!("{prefix}{source}")
                })
            }
            _ => stored.manifest_url,
        };
        Self {
            schema_version: stored.schema_version,
            check_on_startup: stored.check_on_startup,
            access_mode,
            manifest_url,
            download_url: stored.download_url,
            mirror_prefix: stored.mirror_prefix,
            proxy: stored.proxy,
            direct_url: stored.direct_url,
        }
    }
}

impl Default for UpdaterPreferences {
    fn default() -> Self {
        Self {
            schema_version: UPDATER_STATE_SCHEMA_VERSION,
            check_on_startup: true,
            access_mode: UpdateAccessMode::Default,
            manifest_url: None,
            download_url: None,
            mirror_prefix: None,
            proxy: Default::default(),
            direct_url: None,
        }
    }
}

impl UpdaterPreferences {
    pub fn validate(&self) -> Result<(), String> {
        self.proxy.validate()?;
        if let Some(url) = &self.direct_url {
            parse_https_url(url).map_err(|_| "enter a complete HTTPS file URL".to_owned())?;
            if url.contains(['{', '}']) {
                return Err("download links do not accept templates".into());
            }
        }
        if self.schema_version != UPDATER_STATE_SCHEMA_VERSION {
            return Err(format!(
                "updater preferences schema {} is not supported by schema {}",
                self.schema_version, UPDATER_STATE_SCHEMA_VERSION
            ));
        }
        if let Some(url) = &self.manifest_url {
            validate_https_url(url, "manifest URL")?;
        }
        if let Some(prefix) = &self.mirror_prefix {
            let parsed = parse_https_url(prefix)?;
            if !prefix.ends_with('/') || parsed.query().is_some() || prefix.contains(['{', '}']) {
                return Err("mirror prefix must be an HTTPS URL ending in / without a query or placeholders".into());
            }
        }
        validate_https_url(&self.effective_manifest_url(), "manifest request URL")?;
        if let Some(template) = &self.download_url {
            let example = template
                .replace("{version}", "0.0.0")
                .replace("{filename}", "XMic.exe");
            if example.contains(['{', '}']) {
                return Err(
                    "download URL supports only {version} and {filename} placeholders".into(),
                );
            }
            let authority = template
                .split_once("://")
                .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default())
                .unwrap_or_default();
            if authority.contains(['{', '}']) {
                return Err("download URL placeholders must be in the path or query".into());
            }
            validate_https_url(&example, "download URL")?;
        }
        match self.access_mode {
            UpdateAccessMode::Mirror if self.mirror_prefix.is_none() => {
                return Err("mirror mode requires an HTTPS mirror prefix".into())
            }
            UpdateAccessMode::CustomFile if self.download_url.is_none() => {
                return Err("custom file mode requires an HTTPS file URL or template".into())
            }
            _ => {}
        }
        Ok(())
    }

    pub fn effective_manifest_url(&self) -> String {
        self.mirror_url(self.manifest_url.as_deref().unwrap_or(DEFAULT_MANIFEST_URL))
    }

    pub fn resolve_package(
        &self,
        version: &str,
        package: &UpdatePackage,
    ) -> Result<UpdatePackage, String> {
        self.validate()?;
        AppVersion::parse(version)?;
        package.validate()?;
        let mut resolved = package.clone();
        resolved.url = if let (UpdateAccessMode::CustomFile, Some(template)) =
            (self.access_mode, &self.download_url)
        {
            let mut url = template.replace("{version}", version);
            if url.contains("{filename}") {
                let original = parse_https_url(&package.url)?;
                let filename = original
                    .path()
                    .rsplit('/')
                    .next()
                    .filter(|filename| !filename.is_empty())
                    .ok_or_else(|| "package URL has no filename for {filename}".to_owned())?;
                url = url.replace("{filename}", filename);
            }
            url
        } else {
            self.mirror_url(&package.url)
        };
        validate_https_url(&resolved.url, "resolved download URL")?;
        Ok(resolved)
    }

    fn mirror_url(&self, url: &str) -> String {
        match (self.access_mode, &self.mirror_prefix) {
            (UpdateAccessMode::Mirror, Some(prefix)) if !url.starts_with(prefix) => {
                format!("{prefix}{url}")
            }
            _ => url.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FailedUpdateTarget {
    pub source_url: String,
    pub version: String,
    pub distribution: Distribution,
    pub sha256: String,
}

impl FailedUpdateTarget {
    pub fn new(
        source_url: impl Into<String>,
        version: impl Into<String>,
        distribution: Distribution,
        sha256: impl Into<String>,
    ) -> Self {
        Self {
            source_url: source_url.into(),
            version: version.into(),
            distribution,
            sha256: sha256.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DownloadRecord {
    pub source_url: String,
    pub version: String,
    pub distribution: Distribution,
    pub package_url: String,
    pub sha256: String,
    pub size: u64,
    pub path: PathBuf,
    #[serde(default)]
    pub bytes_downloaded: u64,
    #[serde(default)]
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AvailableUpdate {
    pub source_url: String,
    pub version: String,
    pub release_notes: String,
    pub package: UpdatePackage,
}

impl From<UpdateCandidate> for AvailableUpdate {
    fn from(candidate: UpdateCandidate) -> Self {
        Self {
            source_url: candidate.source_url,
            version: candidate.version,
            release_notes: candidate.release_notes,
            package: candidate.package,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdaterState {
    #[serde(default = "updater_schema_version")]
    pub schema_version: u16,
    #[serde(default)]
    pub banner_shown_for_installed_version: Option<String>,
    #[serde(default)]
    pub banner_shown_versions: Vec<String>,
    #[serde(default)]
    pub available: Option<AvailableUpdate>,
    #[serde(default)]
    pub download: Option<DownloadRecord>,
    #[serde(default)]
    pub failed_targets: Vec<FailedUpdateTarget>,
}

impl Default for UpdaterState {
    fn default() -> Self {
        Self {
            schema_version: UPDATER_STATE_SCHEMA_VERSION,
            banner_shown_for_installed_version: None,
            banner_shown_versions: Vec::new(),
            available: None,
            download: None,
            failed_targets: Vec::new(),
        }
    }
}

impl UpdaterState {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != UPDATER_STATE_SCHEMA_VERSION {
            return Err(format!(
                "updater state schema {} is not supported by schema {}",
                self.schema_version, UPDATER_STATE_SCHEMA_VERSION
            ));
        }
        for version in self
            .banner_shown_for_installed_version
            .iter()
            .chain(&self.banner_shown_versions)
        {
            AppVersion::parse(version)?;
        }
        if let Some(available) = &self.available {
            AppVersion::parse(&available.version)?;
            validate_https_url(&available.source_url, "available manifest URL")?;
            available.package.validate()?;
        }
        if let Some(download) = &self.download {
            AppVersion::parse(&download.version)?;
            validate_https_url(&download.source_url, "download manifest URL")?;
            validate_https_url(&download.package_url, "download package URL")?;
            validate_sha256(&download.sha256)?;
            if download.size == 0 || download.bytes_downloaded > download.size {
                return Err("download record has invalid size or progress".to_owned());
            }
            if download.ready && download.bytes_downloaded != download.size {
                return Err("ready download must have complete progress".to_owned());
            }
        }
        for target in &self.failed_targets {
            AppVersion::parse(&target.version)?;
            validate_https_url(&target.source_url, "failed target manifest URL")?;
            validate_sha256(&target.sha256)?;
        }
        Ok(())
    }

    pub fn should_show_banner(&self, installed_version: &str) -> bool {
        self.banner_shown_for_installed_version.as_deref() != Some(installed_version)
            && !self
                .banner_shown_versions
                .iter()
                .any(|version| version == installed_version)
    }

    pub fn mark_banner_shown(&mut self, installed_version: impl Into<String>) {
        // Consumed allowances remain consumed when an update transaction rolls back.
        if let Some(previous) = &self.banner_shown_for_installed_version {
            if !self.banner_shown_versions.contains(previous) {
                self.banner_shown_versions.push(previous.clone());
            }
        }
        let version = installed_version.into();
        if !self.banner_shown_versions.contains(&version) {
            self.banner_shown_versions.push(version.clone());
        }
        self.banner_shown_for_installed_version = Some(version);
    }

    pub fn is_failed_target(
        &self,
        source_url: &str,
        version: &str,
        distribution: Distribution,
        sha256: &str,
    ) -> bool {
        self.failed_targets.iter().any(|target| {
            target.source_url == source_url
                && target.version == version
                && target.distribution == distribution
                && target.sha256.eq_ignore_ascii_case(sha256)
        })
    }

    pub fn record_failed_target(&mut self, target: FailedUpdateTarget) {
        if !self.is_failed_target(
            &target.source_url,
            &target.version,
            target.distribution,
            &target.sha256,
        ) {
            self.failed_targets.push(target);
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateCheckState {
    pub in_flight: bool,
    pub completed: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdaterSnapshot {
    pub preferences: UpdaterPreferences,
    pub state: UpdaterState,
    pub check: UpdateCheckState,
    pub distribution: Distribution,
    pub load_error: Option<String>,
    pub transfer: crate::update_task::TransferSnapshot,
}

impl UpdaterSnapshot {
    pub fn available(&self, installed_version: &str) -> Option<&AvailableUpdate> {
        let available = self.state.available.as_ref()?;
        let installed = AppVersion::parse(installed_version).ok()?;
        (available.source_url == self.preferences.effective_manifest_url()
            && available.package.distribution == self.distribution
            && AppVersion::parse(&available.version).ok()? > installed
            && !self.state.is_failed_target(
                &available.source_url,
                &available.version,
                available.package.distribution,
                &available.package.sha256,
            ))
        .then_some(available)
    }

    pub fn download_package(
        &self,
        installed_version: &str,
    ) -> Result<Option<UpdatePackage>, String> {
        self.available(installed_version)
            .map(|available| {
                self.preferences
                    .resolve_package(&available.version, &available.package)
            })
            .transpose()
    }

    pub fn reconcile(&mut self, installed_version: &str) -> bool {
        let previous = self.state.clone();
        if self.available(installed_version).is_none() {
            self.state.available = None;
        }
        if self.state.download.as_ref().is_some_and(|download| {
            download.source_url != self.preferences.effective_manifest_url()
                || download.distribution != self.distribution
                || AppVersion::parse(&download.version).ok()
                    <= AppVersion::parse(installed_version).ok()
                || self
                    .download_package(installed_version)
                    .ok()
                    .flatten()
                    .is_none_or(|package| {
                        download.package_url != package.url
                            || download.size != package.size
                            || !download.sha256.eq_ignore_ascii_case(&package.sha256)
                            || self
                                .state
                                .available
                                .as_ref()
                                .is_none_or(|available| available.version != download.version)
                    })
        }) {
            self.state.download = None;
        }
        self.state != previous
    }
}

pub struct UpdaterStore {
    settings_path: PathBuf,
    state_path: PathBuf,
}

impl UpdaterStore {
    pub fn new(config_dir: PathBuf) -> Self {
        Self {
            settings_path: config_dir.join(SETTINGS_FILE_NAME),
            state_path: config_dir.join(STATE_FILE_NAME),
        }
    }

    pub fn load(&self) -> UpdaterSnapshot {
        let (preferences, preferences_error) = load_preferences(&self.settings_path);
        let (state, state_error) = load_state(&self.state_path);
        let errors = [preferences_error, state_error]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        UpdaterSnapshot {
            preferences,
            state,
            check: UpdateCheckState::default(),
            distribution: Distribution::default(),
            load_error: (!errors.is_empty()).then(|| errors.join("; ")),
            transfer: Default::default(),
        }
    }

    pub fn save_preferences(&self, preferences: &UpdaterPreferences) -> Result<(), String> {
        preferences.validate()?;
        self.write_json(&self.settings_path, preferences, "updater preferences")
    }

    pub fn save_state(&self, state: &UpdaterState) -> Result<(), String> {
        state.validate()?;
        self.write_json(&self.state_path, state, "updater state")
    }

    fn write_json<T: Serialize>(
        &self,
        path: &Path,
        value: &T,
        description: &str,
    ) -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or_else(|| format!("{description} path has no parent directory"))?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("create updater directory {}: {error}", parent.display()))?;
        let contents = serde_json::to_string_pretty(value)
            .map_err(|error| format!("serialize {description}: {error}"))?;
        static NEXT_WRITE: AtomicU64 = AtomicU64::new(0);
        let temporary = parent.join(format!(
            ".xmic-updater-{}-{}.tmp",
            std::process::id(),
            NEXT_WRITE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = fs::File::create_new(&temporary)
            .map_err(|error| format!("create {description} staging file: {error}"))?;
        let result = (|| {
            file.write_all(contents.as_bytes())?;
            file.sync_all()?;
            drop(file);
            atomic_replace(&temporary, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(|error| format!("write {description} {}: {error}", path.display()))
    }
}

fn load_preferences(path: &Path) -> (UpdaterPreferences, Option<String>) {
    let (value, error) = load_json::<UpdaterPreferences>(path);
    if let Some(error) = error {
        return (UpdaterPreferences::default(), Some(error));
    }
    match value.validate() {
        Ok(()) => (value, None),
        Err(error) => (
            UpdaterPreferences::default(),
            Some(format!(
                "validate updater preferences {}: {error}",
                path.display()
            )),
        ),
    }
}

fn load_state(path: &Path) -> (UpdaterState, Option<String>) {
    let (value, error) = load_json::<UpdaterState>(path);
    if let Some(error) = error {
        return (UpdaterState::default(), Some(error));
    }
    match value.validate() {
        Ok(()) => (value, None),
        Err(error) => (
            UpdaterState::default(),
            Some(format!(
                "validate updater state {}: {error}",
                path.display()
            )),
        ),
    }
}

fn load_json<T>(path: &Path) -> (T, Option<String>)
where
    T: DeserializeOwned + Default,
{
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (T::default(), None),
        Err(error) => {
            return (
                T::default(),
                Some(format!("read updater file {}: {error}", path.display())),
            )
        }
    };
    match serde_json::from_str::<T>(&contents) {
        Ok(value) => (value, None),
        Err(error) => (
            T::default(),
            Some(format!("parse updater file {}: {error}", path.display())),
        ),
    }
}

pub fn parse_https_url(value: &str) -> Result<url::Url, String> {
    let invalid = || {
        "URL must be an absolute HTTPS URL with a host, without credentials or fragments".to_owned()
    };
    if value.len() > 8192
        || !value
            .get(..8)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
        || value
            .get(8..)
            .is_none_or(|rest| rest.starts_with(['/', '\\']))
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        || value.contains('\\')
    {
        return Err(invalid());
    }
    let url = url::Url::parse(value).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url)
}

fn validate_https_url(value: &str, label: &str) -> Result<(), String> {
    parse_https_url(value)
        .map(|_| ())
        .map_err(|error| format!("{label}: {error}"))
}

fn validate_sha256(value: &str) -> Result<(), String> {
    if value.len() != 64 || !value.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err("SHA256 must contain exactly 64 hexadecimal characters".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    fn temporary_store(name: &str) -> (PathBuf, UpdaterStore) {
        let directory = std::env::temp_dir().join(format!(
            "xmic-updater-{}-{name}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        (directory.clone(), UpdaterStore::new(directory))
    }

    fn package(distribution: Distribution) -> UpdatePackage {
        UpdatePackage {
            distribution,
            url: format!(
                "https://github.com/mengshouer/XMic/releases/download/v0.6.0/{distribution}.zip"
            ),
            sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
            size: 10,
        }
    }

    fn manifest() -> UpdateManifest {
        UpdateManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            version: "0.6.0".into(),
            channel: UpdateChannel::Stable,
            published_at: "2026-01-01T00:00:00Z".into(),
            release_notes: "New release".into(),
            packages: Distribution::ALL.into_iter().map(package).collect(),
        }
    }

    #[test]
    fn https_policy_is_shared_and_rejects_ambiguous_or_credential_urls() {
        for value in [
            "https://example.test/updates",
            "https://example.test:8443/feed?q=stable",
            "https://[::1]/feed",
            "https://例子.test/feed",
        ] {
            assert!(parse_https_url(value).is_ok(), "{value}");
        }
        for value in [
            "http://example.test",
            "https://",
            "https:///example.test",
            "https://user:fixture@example.test",
            "https://example.test/#fragment",
            " https://example.test",
            "https://example.test\n",
            "https://example.test\\path",
            "https://example.test:99999",
            "https://exa mple.test",
        ] {
            assert!(parse_https_url(value).is_err(), "{value}");
            assert!(UpdaterPreferences {
                manifest_url: Some(value.into()),
                ..Default::default()
            }
            .validate()
            .is_err());
        }
    }

    #[test]
    fn legacy_preferences_keep_default_download_routing() {
        let preferences: UpdaterPreferences = serde_json::from_str(
            r#"{"schemaVersion":1,"checkOnStartup":false,"manifestUrl":"https://updates.example.test/feed"}"#,
        ).unwrap();
        assert!(!preferences.check_on_startup);
        assert_eq!(preferences.access_mode, UpdateAccessMode::Default);
        assert_eq!(
            preferences.effective_manifest_url(),
            "https://updates.example.test/feed"
        );
        assert_eq!(preferences.download_url, None);
        assert_eq!(preferences.mirror_prefix, None);
        let original = package(Distribution::Standalone);
        assert_eq!(
            preferences.resolve_package("0.6.0", &original).unwrap(),
            original
        );
    }

    #[test]
    fn legacy_access_modes_preserve_effective_metadata_and_package_urls() {
        let original = package(Distribution::Standalone);
        let prefix = "https://proxy.example.test/";
        let cdn = "https://cdn.example.test/{filename}";
        for source in [None, Some("https://metadata.example.test/stable")] {
            for (download, mirror, mode) in [
                (None, None, UpdateAccessMode::Default),
                (Some(cdn), None, UpdateAccessMode::CustomFile),
                (None, Some(prefix), UpdateAccessMode::Mirror),
                (Some(cdn), Some(prefix), UpdateAccessMode::CustomFile),
            ] {
                let legacy = serde_json::json!({
                    "schemaVersion": 1,
                    "checkOnStartup": false,
                    "manifestUrl": source,
                    "downloadUrl": download,
                    "mirrorPrefix": mirror,
                });
                let preferences: UpdaterPreferences = serde_json::from_value(legacy).unwrap();
                preferences.validate().unwrap();
                assert_eq!(preferences.access_mode, mode);
                assert!(!preferences.check_on_startup);
                let source = source.unwrap_or(DEFAULT_MANIFEST_URL);
                let expected_source =
                    mirror.map_or_else(|| source.to_owned(), |prefix| format!("{prefix}{source}"));
                let expected_package = if download.is_some() {
                    "https://cdn.example.test/standalone.zip".into()
                } else {
                    mirror.map_or_else(
                        || original.url.clone(),
                        |prefix| format!("{prefix}{}", original.url),
                    )
                };
                assert_eq!(preferences.effective_manifest_url(), expected_source);
                assert_eq!(
                    preferences.resolve_package("0.6.0", &original).unwrap().url,
                    expected_package
                );
                let serialized = serde_json::to_value(&preferences).unwrap();
                assert!(serialized["accessMode"].is_string());
                let loaded: UpdaterPreferences = serde_json::from_value(serialized).unwrap();
                assert_eq!(loaded, preferences);
                assert_eq!(loaded.effective_manifest_url(), expected_source);
            }
        }
    }

    #[test]
    fn legacy_combined_addresses_do_not_wrap_an_already_mirrored_manifest_twice() {
        let source = "https://proxy.example.test/https://metadata.example.test/stable";
        let preferences: UpdaterPreferences = serde_json::from_value(serde_json::json!({
            "manifestUrl": source,
            "downloadUrl": "https://cdn.example.test/XMic.exe",
            "mirrorPrefix": "https://proxy.example.test/",
        }))
        .unwrap();
        assert_eq!(preferences.access_mode, UpdateAccessMode::CustomFile);
        assert_eq!(preferences.effective_manifest_url(), source);
        assert_eq!(preferences.manifest_url.as_deref(), Some(source));
    }

    #[test]
    fn explicit_default_mode_keeps_saved_addresses_inactive() {
        let preferences: UpdaterPreferences = serde_json::from_value(serde_json::json!({
            "accessMode": "default",
            "downloadUrl": "https://cdn.example.test/XMic.exe",
            "mirrorPrefix": "https://proxy.example.test/",
        }))
        .unwrap();
        assert_eq!(preferences.access_mode, UpdateAccessMode::Default);
        assert_eq!(preferences.manifest_url, None);
        assert_eq!(preferences.effective_manifest_url(), DEFAULT_MANIFEST_URL);
        let original = package(Distribution::Portable);
        assert_eq!(
            preferences.resolve_package("0.6.0", &original).unwrap(),
            original
        );
    }

    #[test]
    fn selected_access_modes_require_their_own_address_and_reject_unknown_modes() {
        for mode in [UpdateAccessMode::Mirror, UpdateAccessMode::CustomFile] {
            assert!(UpdaterPreferences {
                access_mode: mode,
                ..Default::default()
            }
            .validate()
            .is_err());
        }
        assert!(
            serde_json::from_value::<UpdaterPreferences>(serde_json::json!({
                "accessMode": "unknown"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<UpdaterPreferences>(serde_json::json!({
                "accessMode": "default", "unexpected": true
            }))
            .is_err()
        );
    }

    #[test]
    fn cdn_file_url_changes_only_the_download_address_for_each_distribution() {
        let preferences = UpdaterPreferences {
            access_mode: UpdateAccessMode::CustomFile,
            download_url: Some("https://cdn.example.test/current/XMic.exe".into()),
            ..Default::default()
        };
        assert_eq!(preferences.effective_manifest_url(), DEFAULT_MANIFEST_URL);
        for distribution in Distribution::ALL {
            let original = package(distribution);
            let resolved = preferences.resolve_package("0.6.0", &original).unwrap();
            assert_eq!(resolved.url, "https://cdn.example.test/current/XMic.exe");
            assert_eq!(resolved.distribution, distribution);
            assert_eq!(resolved.sha256, original.sha256);
            assert_eq!(resolved.size, original.size);
        }
    }

    #[test]
    fn download_templates_follow_version_and_encoded_manifest_filename() {
        let preferences = UpdaterPreferences {
            access_mode: UpdateAccessMode::CustomFile,
            download_url: Some(
                "https://cdn.example.test/v{version}/{filename}?release={version}".into(),
            ),
            ..Default::default()
        };
        let original = UpdatePackage {
            url: "https://origin.example.test/releases/XMic%20portable.zip?ignored=1".into(),
            ..package(Distribution::Portable)
        };
        assert_eq!(
            preferences.resolve_package("0.6.0", &original).unwrap().url,
            "https://cdn.example.test/v0.6.0/XMic%20portable.zip?release=0.6.0"
        );
        assert_eq!(
            preferences.resolve_package("1.0.0", &original).unwrap().url,
            "https://cdn.example.test/v1.0.0/XMic%20portable.zip?release=1.0.0"
        );
    }

    #[test]
    fn access_modes_apply_only_the_selected_route_and_never_double_wrap_urls() {
        let mut preferences = UpdaterPreferences {
            access_mode: UpdateAccessMode::Mirror,
            mirror_prefix: Some("https://proxy.example.test/".into()),
            download_url: Some("https://cdn.example.test/{filename}".into()),
            ..Default::default()
        };
        preferences.validate().unwrap();
        assert_eq!(
            preferences.effective_manifest_url(),
            format!("https://proxy.example.test/{DEFAULT_MANIFEST_URL}")
        );
        let original = package(Distribution::Installer);
        let mirrored = preferences.resolve_package("0.6.0", &original).unwrap();
        assert_eq!(
            mirrored.url,
            format!("https://proxy.example.test/{}", original.url)
        );
        assert_eq!(
            preferences.resolve_package("0.6.0", &mirrored).unwrap(),
            mirrored
        );
        preferences.manifest_url = Some("https://metadata.example.test/stable".into());
        assert_eq!(
            preferences.effective_manifest_url(),
            "https://proxy.example.test/https://metadata.example.test/stable"
        );
        preferences.access_mode = UpdateAccessMode::CustomFile;
        assert_eq!(
            preferences.effective_manifest_url(),
            "https://metadata.example.test/stable"
        );
        assert_eq!(
            preferences.resolve_package("0.6.0", &original).unwrap().url,
            "https://cdn.example.test/installer.zip"
        );
        preferences.access_mode = UpdateAccessMode::Default;
        assert_eq!(
            preferences.resolve_package("0.6.0", &original).unwrap(),
            original
        );
        assert_eq!(
            preferences.effective_manifest_url(),
            "https://metadata.example.test/stable"
        );
    }

    #[test]
    fn download_settings_reject_invalid_urls_and_unknown_template_parameters() {
        for template in [
            "http://cdn.example.test/XMic.exe",
            "https://user:fixture@cdn.example.test/XMic.exe",
            "https://cdn.example.test/XMic.exe#fragment",
            "https://cdn.example.test/{unknown}",
            "https://cdn.example.test/{filename",
            "https://{filename}.example.test/download",
            "https://cdn.example.test/XMic.exe\n",
            "https://cdn.example.test/\\{filename}",
            "",
        ] {
            assert!(
                UpdaterPreferences {
                    access_mode: UpdateAccessMode::CustomFile,
                    download_url: Some(template.into()),
                    ..Default::default()
                }
                .validate()
                .is_err(),
                "{template:?}"
            );
        }
        for prefix in [
            "http://proxy.example.test/",
            "https://proxy.example.test",
            "https://proxy.example.test/?url=",
            "https://proxy.example.test/{version}/",
            "https://user:fixture@proxy.example.test/",
            "",
        ] {
            assert!(
                UpdaterPreferences {
                    access_mode: UpdateAccessMode::Mirror,
                    mirror_prefix: Some(prefix.into()),
                    ..Default::default()
                }
                .validate()
                .is_err(),
                "{prefix:?}"
            );
        }
    }

    #[test]
    fn resolving_downloads_rejects_missing_filenames_and_overlong_results() {
        let mut preferences = UpdaterPreferences {
            access_mode: UpdateAccessMode::CustomFile,
            download_url: Some("https://cdn.example.test/{filename}".into()),
            ..Default::default()
        };
        let no_filename = UpdatePackage {
            url: "https://origin.example.test/".into(),
            ..package(Distribution::Standalone)
        };
        assert!(preferences
            .resolve_package("0.6.0", &no_filename)
            .unwrap_err()
            .contains("filename"));
        let long_filename = UpdatePackage {
            url: format!("https://origin.example.test/{}", "x".repeat(5000)),
            ..package(Distribution::Standalone)
        };
        preferences.download_url = Some("https://cdn.example.test/{filename}/{filename}".into());
        preferences.validate().unwrap();
        assert!(preferences
            .resolve_package("0.6.0", &long_filename)
            .is_err());
    }

    #[test]
    fn changing_download_routing_keeps_metadata_and_discards_incompatible_progress() {
        let mut snapshot = UpdaterSnapshot::default();
        snapshot.state.available = manifest()
            .candidate(
                DEFAULT_MANIFEST_URL,
                "0.5.0",
                Distribution::Standalone,
                &snapshot.state,
            )
            .unwrap()
            .map(Into::into);
        let original = snapshot.download_package("0.5.0").unwrap().unwrap();
        snapshot.state.download = Some(DownloadRecord {
            source_url: DEFAULT_MANIFEST_URL.into(),
            version: "0.6.0".into(),
            distribution: Distribution::Standalone,
            package_url: original.url,
            sha256: original.sha256,
            size: original.size,
            path: PathBuf::from("fixture.part"),
            bytes_downloaded: 5,
            ready: false,
        });
        assert!(!snapshot.reconcile("0.5.0"));
        let available = snapshot.state.available.clone();
        snapshot.preferences.access_mode = UpdateAccessMode::CustomFile;
        snapshot.preferences.download_url = Some("https://cdn.example.test/XMic.exe".into());
        assert!(snapshot.reconcile("0.5.0"));
        assert_eq!(snapshot.state.available, available);
        assert!(snapshot.state.download.is_none());
        assert_eq!(
            snapshot.download_package("0.5.0").unwrap().unwrap().url,
            "https://cdn.example.test/XMic.exe"
        );
        snapshot.preferences.access_mode = UpdateAccessMode::Default;
        assert!(!snapshot.reconcile("0.5.0"));
        assert_eq!(
            snapshot.download_package("0.5.0").unwrap().unwrap(),
            package(Distribution::Standalone)
        );
    }

    #[test]
    fn changing_mirror_hides_old_source_metadata() {
        let mut snapshot = UpdaterSnapshot::default();
        snapshot.state.available = manifest()
            .candidate(
                DEFAULT_MANIFEST_URL,
                "0.5.0",
                Distribution::Standalone,
                &snapshot.state,
            )
            .unwrap()
            .map(Into::into);
        snapshot.preferences.access_mode = UpdateAccessMode::Mirror;
        snapshot.preferences.mirror_prefix = Some("https://proxy.example.test/".into());
        assert!(snapshot.available("0.5.0").is_none());
        assert_eq!(snapshot.download_package("0.5.0").unwrap(), None);
        assert!(snapshot.reconcile("0.5.0"));
        assert!(snapshot.state.available.is_none());
    }

    #[test]
    fn cached_candidates_and_downloads_follow_source_distribution_and_version() {
        let mut snapshot = UpdaterSnapshot::default();
        snapshot.state.available = manifest()
            .candidate(
                DEFAULT_MANIFEST_URL,
                "0.5.0",
                Distribution::Standalone,
                &snapshot.state,
            )
            .unwrap()
            .map(Into::into);
        assert!(snapshot.available("0.5.0").is_some());
        assert!(snapshot.available("0.6.0").is_none());
        snapshot.state.download = Some(DownloadRecord {
            source_url: DEFAULT_MANIFEST_URL.into(),
            version: "0.6.0".into(),
            distribution: Distribution::Standalone,
            package_url: package(Distribution::Standalone).url,
            sha256: package(Distribution::Standalone).sha256,
            size: 10,
            path: PathBuf::from("fixture.part"),
            bytes_downloaded: 5,
            ready: false,
        });
        snapshot.preferences.manifest_url = Some("https://mirror.example.test/feed".into());
        assert!(snapshot.available("0.5.0").is_none());
        assert!(snapshot.reconcile("0.5.0"));
        assert!(snapshot.state.available.is_none());
        assert!(snapshot.state.download.is_none());
        snapshot.preferences = UpdaterPreferences::default();
        assert!(snapshot.available("0.5.0").is_none());
    }

    #[test]
    fn failed_targets_do_not_contribute_update_notifications() {
        let mut snapshot = UpdaterSnapshot::default();
        snapshot.state.available = manifest()
            .candidate(
                DEFAULT_MANIFEST_URL,
                "0.5.0",
                Distribution::Standalone,
                &snapshot.state,
            )
            .unwrap()
            .map(Into::into);
        snapshot.state.record_failed_target(FailedUpdateTarget::new(
            DEFAULT_MANIFEST_URL,
            "0.6.0",
            Distribution::Standalone,
            package(Distribution::Standalone).sha256,
        ));
        assert!(snapshot.available("0.5.0").is_none());
    }

    #[test]
    fn versions_are_compared_as_numeric_components() {
        assert!(AppVersion::parse("0.10.0").unwrap() > AppVersion::parse("0.9.0").unwrap());
        assert!(AppVersion::parse("1.0.0").unwrap() > AppVersion::parse("0.99.99").unwrap());
        assert!(AppVersion::parse("01.2.3").is_err());
        assert!(AppVersion::parse("1.2").is_err());
        assert!(AppVersion::parse("1.2.3-beta").is_err());
    }

    #[test]
    fn manifest_validation_rejects_duplicates_and_bad_hashes() {
        let mut value = manifest();
        value.packages[1].distribution = value.packages[0].distribution;
        assert!(value.validate().is_err());

        let mut value = manifest();
        value.packages[0].sha256 = "bad".into();
        assert!(value.validate().is_err());
    }

    #[test]
    fn candidate_filters_downgrades_and_failed_targets() {
        let value = manifest();
        let state = UpdaterState::default();
        let candidate = value
            .candidate(
                DEFAULT_MANIFEST_URL,
                "0.5.0",
                Distribution::Portable,
                &state,
            )
            .unwrap();
        assert_eq!(candidate.unwrap().version, "0.6.0");

        assert!(value
            .candidate(
                DEFAULT_MANIFEST_URL,
                "0.6.0",
                Distribution::Portable,
                &state,
            )
            .unwrap()
            .is_none());

        let mut state = UpdaterState::default();
        state.record_failed_target(FailedUpdateTarget::new(
            DEFAULT_MANIFEST_URL,
            "0.6.0",
            Distribution::Portable,
            package(Distribution::Portable).sha256,
        ));
        assert!(value
            .candidate(
                DEFAULT_MANIFEST_URL,
                "0.5.0",
                Distribution::Portable,
                &state,
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn banner_allowance_is_scoped_to_installed_version() {
        let mut state = UpdaterState::default();
        assert!(state.should_show_banner("0.5.0"));
        state.mark_banner_shown("0.5.0");
        assert!(!state.should_show_banner("0.5.0"));
        assert!(state.should_show_banner("0.6.0"));
        state.mark_banner_shown("0.6.0");
        assert!(!state.should_show_banner("0.5.0"));
        assert!(!state.should_show_banner("0.6.0"));
        state.mark_banner_shown("0.6.0");
        assert_eq!(state.banner_shown_versions.len(), 2);
    }

    #[test]
    fn preferences_and_state_round_trip_atomically() {
        let (directory, store) = temporary_store("round-trip");
        let preferences = UpdaterPreferences {
            access_mode: UpdateAccessMode::CustomFile,
            manifest_url: Some("https://mirror.example.test/xmic/update.json".into()),
            download_url: Some("https://cdn.example.test/v{version}/{filename}".into()),
            mirror_prefix: Some("https://proxy.example.test/".into()),
            ..Default::default()
        };
        let state = UpdaterState {
            banner_shown_for_installed_version: Some("0.5.0".into()),
            available: Some(AvailableUpdate {
                source_url: preferences.effective_manifest_url(),
                version: "0.6.0".into(),
                release_notes: "notes".into(),
                package: package(Distribution::Portable),
            }),
            ..Default::default()
        };
        store.save_preferences(&preferences).unwrap();
        store.save_state(&state).unwrap();
        let loaded = store.load();
        assert_eq!(loaded.preferences, preferences);
        assert_eq!(loaded.state, state);
        assert!(!loaded.state.should_show_banner("0.5.0"));
        assert_eq!(loaded.check, UpdateCheckState::default());
        assert!(loaded.load_error.is_none());
        assert!(!directory
            .join(SETTINGS_FILE_NAME)
            .to_string_lossy()
            .is_empty());
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn all_access_modes_round_trip_with_inactive_addresses() {
        let (directory, store) = temporary_store("access-modes");
        for mode in UpdateAccessMode::ALL {
            let preferences = UpdaterPreferences {
                access_mode: mode,
                download_url: Some("https://cdn.example.test/{filename}".into()),
                mirror_prefix: Some("https://proxy.example.test/".into()),
                ..Default::default()
            };
            store.save_preferences(&preferences).unwrap();
            let loaded = store.load();
            assert_eq!(loaded.preferences, preferences);
            assert!(loaded.load_error.is_none());
            let stored: serde_json::Value =
                serde_json::from_slice(&fs::read(directory.join(SETTINGS_FILE_NAME)).unwrap())
                    .unwrap();
            assert_eq!(stored["accessMode"], serde_json::to_value(mode).unwrap());
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn migrated_combined_settings_keep_cached_candidates_and_download_records() {
        let (directory, store) = temporary_store("combined-access");
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join(SETTINGS_FILE_NAME),
            serde_json::to_vec(&serde_json::json!({
                "downloadUrl": "https://cdn.example.test/{filename}",
                "mirrorPrefix": "https://proxy.example.test/",
            }))
            .unwrap(),
        )
        .unwrap();
        let source = format!("https://proxy.example.test/{DEFAULT_MANIFEST_URL}");
        let state = UpdaterState {
            available: Some(AvailableUpdate {
                source_url: source.clone(),
                version: "0.6.0".into(),
                release_notes: "notes".into(),
                package: package(Distribution::Standalone),
            }),
            download: Some(DownloadRecord {
                source_url: source.clone(),
                version: "0.6.0".into(),
                distribution: Distribution::Standalone,
                package_url: "https://cdn.example.test/standalone.zip".into(),
                sha256: package(Distribution::Standalone).sha256,
                size: 10,
                path: directory.join("fixture.part"),
                bytes_downloaded: 5,
                ready: false,
            }),
            ..Default::default()
        };
        store.save_state(&state).unwrap();
        let mut loaded = store.load();
        assert!(loaded.load_error.is_none());
        assert_eq!(loaded.preferences.access_mode, UpdateAccessMode::CustomFile);
        assert_eq!(loaded.preferences.effective_manifest_url(), source);
        assert!(!loaded.reconcile("0.5.0"));
        assert_eq!(loaded.state, state);
        store.save_preferences(&loaded.preferences).unwrap();
        let mut reloaded = store.load();
        assert_eq!(reloaded.preferences, loaded.preferences);
        assert!(!reloaded.reconcile("0.5.0"));
        assert_eq!(reloaded.state, state);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn invalid_persisted_data_falls_back_without_poisoning_startup() {
        let (directory, store) = temporary_store("invalid");
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join(SETTINGS_FILE_NAME),
            br#"{"schemaVersion":99,"checkOnStartup":true}"#,
        )
        .unwrap();
        let loaded = store.load();
        assert_eq!(loaded.preferences, UpdaterPreferences::default());
        assert!(loaded.load_error.is_some());
        let _ = fs::remove_dir_all(directory);
    }
}
