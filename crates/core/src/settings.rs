use crate::error::{CoreError, CoreResult};
use crate::models::{FolderId, Visibility};
use crate::queue::QueueConfig;

pub const DEFAULT_DEBUG_URL: &str = "http://127.0.0.1:9222";
pub const CHUNK_GRANULARITY: u64 = 256 * 1024;
pub const MAX_CHUNK_SIZE: u64 = 64 * 1024 * 1024;
pub const MAX_CONCURRENT_LIMIT: u32 = 8;

fn chunk_ok(size: u64) -> bool {
    (CHUNK_GRANULARITY..=MAX_CHUNK_SIZE).contains(&size) && size.is_multiple_of(CHUNK_GRANULARITY)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackendMode {
    #[default]
    Mock,
    /// Embedded webview with a DriveYT-owned profile.
    Webview,
    /// The user's own Chrome over the DevTools protocol (advanced).
    Cdp,
}

impl BackendMode {
    pub const ALL: [Self; 3] = [Self::Mock, Self::Webview, Self::Cdp];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mock => "mock",
            Self::Webview => "webview",
            Self::Cdp => "cdp",
        }
    }

    /// "studio" is the pre-webview name of the live mode and migrates to the webview.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "mock" => Some(Self::Mock),
            "webview" | "studio" => Some(Self::Webview),
            "cdp" => Some(Self::Cdp),
            _ => None,
        }
    }

    pub fn is_live(self) -> bool {
        self != Self::Mock
    }

    pub fn index(self) -> i32 {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0) as i32
    }

    pub fn from_index(i: i32) -> Self {
        Self::ALL
            .get(usize::try_from(i).unwrap_or(0))
            .copied()
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub backend: BackendMode,
    pub debug_url: String,
    pub max_concurrent: u32,
    pub chunk_size: u64,
    pub delete_local_default: bool,
    pub grace_period_secs: i64,
    pub use_recycle_bin: bool,
    /// Explicit Chrome executable; empty means auto-detect.
    pub chrome_path: String,
    /// Dedicated Chrome user-data dir; empty means the app default.
    pub chrome_profile_dir: String,
    pub default_visibility: Visibility,
    pub default_made_for_kids: bool,
    pub default_title_from_filename: bool,
    /// None uploads into the folder being viewed (or unfiled).
    pub default_folder_id: Option<FolderId>,
    /// A watched folder with more new videos than this waits for confirmation.
    pub watch_confirm_threshold: u32,
    /// Uploads per day assumed for the time estimate of a large batch.
    pub daily_upload_allowance: u32,
    /// Set once watched folders were paused on the first start with a live backend.
    pub live_guard_done: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let q = QueueConfig::default();
        Self {
            backend: BackendMode::Mock,
            debug_url: DEFAULT_DEBUG_URL.into(),
            max_concurrent: q.max_concurrent as u32,
            chunk_size: 4 * 1024 * 1024,
            delete_local_default: false,
            grace_period_secs: q.deletion.grace_period_secs,
            use_recycle_bin: q.deletion.use_recycle_bin,
            chrome_path: String::new(),
            chrome_profile_dir: String::new(),
            default_visibility: Visibility::Unlisted,
            default_made_for_kids: false,
            default_title_from_filename: true,
            default_folder_id: None,
            watch_confirm_threshold: 50,
            daily_upload_allowance: 15,
            live_guard_done: false,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> CoreResult<()> {
        let url = self.debug_url.trim();
        if !(url.starts_with("http://") || url.starts_with("ws://")) {
            return Err(CoreError::Invalid(
                "debug URL must start with http:// or ws://".into(),
            ));
        }
        if self.max_concurrent == 0 || self.max_concurrent > MAX_CONCURRENT_LIMIT {
            return Err(CoreError::Invalid(format!(
                "max concurrent must be 1..={MAX_CONCURRENT_LIMIT}"
            )));
        }
        if !chunk_ok(self.chunk_size) {
            return Err(CoreError::Invalid(
                "chunk size must be a multiple of 256 KiB, up to 64 MiB".into(),
            ));
        }
        if self.grace_period_secs < 0 {
            return Err(CoreError::Invalid("grace period cannot be negative".into()));
        }
        if self.watch_confirm_threshold == 0 || self.daily_upload_allowance == 0 {
            return Err(CoreError::Invalid(
                "batch confirmation threshold and daily uploads must be at least 1".into(),
            ));
        }
        Ok(())
    }

    pub fn apply_to(&self, config: &mut QueueConfig) {
        config.max_concurrent = self.max_concurrent.max(1) as usize;
        config.deletion.grace_period_secs = self.grace_period_secs.max(0);
        config.deletion.use_recycle_bin = self.use_recycle_bin;
        config.chunk_size = Some(self.chunk_size);
    }

    pub fn upload_folder(&self, current: Option<FolderId>) -> Option<FolderId> {
        self.default_folder_id.or(current)
    }

    pub fn queue_config(&self) -> QueueConfig {
        let mut c = QueueConfig::default();
        self.apply_to(&mut c);
        c
    }

    pub fn to_pairs(&self) -> Vec<(&'static str, String)> {
        vec![
            ("backend", self.backend.as_str().into()),
            ("debug_url", self.debug_url.trim().into()),
            ("max_concurrent", self.max_concurrent.to_string()),
            ("chunk_size", self.chunk_size.to_string()),
            (
                "delete_local_default",
                self.delete_local_default.to_string(),
            ),
            ("grace_period_secs", self.grace_period_secs.to_string()),
            ("use_recycle_bin", self.use_recycle_bin.to_string()),
            ("chrome_path", self.chrome_path.trim().into()),
            ("chrome_profile_dir", self.chrome_profile_dir.trim().into()),
            (
                "default_visibility",
                self.default_visibility.as_str().into(),
            ),
            (
                "default_made_for_kids",
                self.default_made_for_kids.to_string(),
            ),
            (
                "default_title_from_filename",
                self.default_title_from_filename.to_string(),
            ),
            (
                "default_folder_id",
                self.default_folder_id
                    .map(|f| f.to_string())
                    .unwrap_or_default(),
            ),
            (
                "watch_confirm_threshold",
                self.watch_confirm_threshold.to_string(),
            ),
            (
                "daily_upload_allowance",
                self.daily_upload_allowance.to_string(),
            ),
            ("live_guard_done", self.live_guard_done.to_string()),
        ]
    }

    /// Unknown keys and unparsable values fall back to defaults.
    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut s = Self::default();
        for (k, v) in pairs {
            match k {
                "backend" => {
                    if let Some(b) = BackendMode::parse(v) {
                        s.backend = b;
                    }
                }
                "debug_url" if !v.is_empty() => s.debug_url = v.into(),
                "max_concurrent" => s.max_concurrent = v.parse().unwrap_or(s.max_concurrent),
                "chunk_size" => s.chunk_size = v.parse().unwrap_or(s.chunk_size),
                "delete_local_default" => {
                    s.delete_local_default = v.parse().unwrap_or(s.delete_local_default)
                }
                "grace_period_secs" => {
                    s.grace_period_secs = v.parse().unwrap_or(s.grace_period_secs)
                }
                "use_recycle_bin" => s.use_recycle_bin = v.parse().unwrap_or(s.use_recycle_bin),
                "chrome_path" => s.chrome_path = v.into(),
                "chrome_profile_dir" => s.chrome_profile_dir = v.into(),
                "default_visibility" => {
                    if let Some(vis) = Visibility::parse(v) {
                        s.default_visibility = vis;
                    }
                }
                "default_made_for_kids" => {
                    s.default_made_for_kids = v.parse().unwrap_or(s.default_made_for_kids)
                }
                "default_title_from_filename" => {
                    s.default_title_from_filename =
                        v.parse().unwrap_or(s.default_title_from_filename)
                }
                "default_folder_id" => s.default_folder_id = v.parse().ok(),
                "watch_confirm_threshold" => {
                    s.watch_confirm_threshold = v.parse().unwrap_or(s.watch_confirm_threshold)
                }
                "daily_upload_allowance" => {
                    s.daily_upload_allowance = v.parse().unwrap_or(s.daily_upload_allowance)
                }
                "live_guard_done" => s.live_guard_done = v.parse().unwrap_or(false),
                _ => {}
            }
        }
        if s.validate().is_err() {
            let d = Self::default();
            if s.max_concurrent == 0 || s.max_concurrent > MAX_CONCURRENT_LIMIT {
                s.max_concurrent = d.max_concurrent;
            }
            if !chunk_ok(s.chunk_size) {
                s.chunk_size = d.chunk_size;
            }
            if s.grace_period_secs < 0 {
                s.grace_period_secs = d.grace_period_secs;
            }
            if s.watch_confirm_threshold == 0 {
                s.watch_confirm_threshold = d.watch_confirm_threshold;
            }
            if s.daily_upload_allowance == 0 {
                s.daily_upload_allowance = d.daily_upload_allowance;
            }
            if s.validate().is_err() {
                s.debug_url = d.debug_url;
            }
        }
        s
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionStatus {
    /// Mock backend, nothing to connect to.
    Offline,
    Connected {
        channel_id: String,
    },
    NotSignedIn,
    /// The backend (webview or Chrome) could not be reached.
    ChromeUnreachable(String),
}

impl ConnectionStatus {
    pub fn from_check(r: CoreResult<String>) -> Self {
        match r {
            Ok(channel_id) => Self::Connected { channel_id },
            Err(CoreError::AuthRequired) => Self::NotSignedIn,
            Err(e) => Self::ChromeUnreachable(e.to_string()),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Offline => "Mock backend (offline)".into(),
            Self::Connected { channel_id } => format!("Connected to channel {channel_id}"),
            Self::NotSignedIn => "Not signed in to YouTube Studio".into(),
            Self::ChromeUnreachable(e) => format!("YouTube Studio not reachable: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_pairs() {
        let s = Settings {
            backend: BackendMode::Cdp,
            debug_url: "http://127.0.0.1:9333".into(),
            max_concurrent: 3,
            chunk_size: 8 * 1024 * 1024,
            delete_local_default: true,
            grace_period_secs: 60,
            use_recycle_bin: false,
            chrome_path: "C:/chrome.exe".into(),
            chrome_profile_dir: "D:/prof".into(),
            default_visibility: Visibility::Public,
            default_made_for_kids: true,
            default_title_from_filename: false,
            default_folder_id: Some(7),
            watch_confirm_threshold: 80,
            daily_upload_allowance: 20,
            live_guard_done: true,
        };
        let pairs = s.to_pairs();
        let back = Settings::from_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())));
        assert_eq!(back, s);
    }

    #[test]
    fn backend_migration() {
        let old = Settings::from_pairs([("backend", "studio")]);
        assert_eq!(old.backend, BackendMode::Webview);
        assert!(!old.live_guard_done);
        assert_eq!(
            Settings::from_pairs([("backend", "cdp")]).backend,
            BackendMode::Cdp
        );
        assert_eq!(Settings::default().backend, BackendMode::Mock);
        for m in BackendMode::ALL {
            assert_eq!(BackendMode::parse(m.as_str()), Some(m));
            assert_eq!(BackendMode::from_index(m.index()), m);
        }
        assert_eq!(BackendMode::from_index(-1), BackendMode::Mock);
        assert_eq!(BackendMode::from_index(9), BackendMode::Mock);
        assert!(!BackendMode::Mock.is_live() && BackendMode::Webview.is_live());
    }

    #[test]
    fn upload_defaults() {
        let d = Settings::default();
        assert_eq!(d.default_visibility, Visibility::Unlisted);
        assert!(!d.default_made_for_kids);
        assert!(!d.delete_local_default);
        assert!(d.default_title_from_filename);
        assert_eq!(d.default_folder_id, None);
        assert_eq!(d.upload_folder(Some(3)), Some(3));
        let s = Settings {
            default_folder_id: Some(9),
            ..Default::default()
        };
        assert_eq!(s.upload_folder(Some(3)), Some(9));
        let bad = Settings::from_pairs([
            ("default_visibility", "weird"),
            ("default_folder_id", "x"),
            ("default_title_from_filename", "nope"),
        ]);
        assert_eq!(bad.default_visibility, Visibility::Unlisted);
        assert_eq!(bad.default_folder_id, None);
        assert!(bad.default_title_from_filename);
    }

    #[test]
    fn invalid_values_fall_back() {
        let s = Settings::from_pairs([
            ("max_concurrent", "0"),
            ("chunk_size", "1000"),
            ("backend", "weird"),
            ("grace_period_secs", "-5"),
        ]);
        let d = Settings::default();
        assert_eq!(s.max_concurrent, d.max_concurrent);
        assert_eq!(s.chunk_size, d.chunk_size);
        assert_eq!(s.backend, BackendMode::Mock);
        assert_eq!(s.grace_period_secs, d.grace_period_secs);
    }

    #[test]
    fn validate_rejects() {
        let mut s = Settings::default();
        assert!(s.validate().is_ok());
        s.debug_url = "localhost:9222".into();
        assert!(s.validate().is_err());
        s = Settings {
            chunk_size: 300 * 1024,
            ..Default::default()
        };
        assert!(s.validate().is_err());
        s = Settings {
            max_concurrent: 9,
            ..Default::default()
        };
        assert!(s.validate().is_err());
    }

    #[test]
    fn applies_to_queue() {
        let s = Settings {
            max_concurrent: 4,
            grace_period_secs: 10,
            use_recycle_bin: false,
            ..Default::default()
        };
        let c = s.queue_config();
        assert_eq!(c.max_concurrent, 4);
        assert_eq!(c.deletion.grace_period_secs, 10);
        assert!(!c.deletion.use_recycle_bin);
    }

    #[test]
    fn status_mapping() {
        assert_eq!(
            ConnectionStatus::from_check(Err(CoreError::AuthRequired)),
            ConnectionStatus::NotSignedIn
        );
        assert!(matches!(
            ConnectionStatus::from_check(Err(CoreError::Driver("refused".into()))),
            ConnectionStatus::ChromeUnreachable(_)
        ));
        assert_eq!(
            ConnectionStatus::from_check(Ok("UC1".into())),
            ConnectionStatus::Connected {
                channel_id: "UC1".into()
            }
        );
    }
}
