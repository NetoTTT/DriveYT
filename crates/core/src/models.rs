use serde::{Deserialize, Serialize};

pub type VideoId = String;
pub type FolderId = i64;
pub type JobId = i64;
pub type ProfileId = i64;
pub type Timestamp = i64;
pub type WatchId = i64;

macro_rules! str_enum {
    ($name:ident { $($variant:ident => $s:literal),+ $(,)? }) => {
        impl $name {
            pub fn as_str(&self) -> &'static str {
                match self { $(Self::$variant => $s),+ }
            }
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($s => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Visibility {
    #[default]
    Private,
    Unlisted,
    Public,
}
str_enum!(Visibility { Private => "PRIVATE", Unlisted => "UNLISTED", Public => "PUBLIC" });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: ProfileId,
    pub name: String,
    pub channel_id: Option<String>,
    pub browser_profile_dir: Option<String>,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Video {
    pub id: VideoId,
    pub title: String,
    pub description: String,
    pub visibility: Visibility,
    pub duration_secs: Option<u64>,
    pub thumbnail_url: Option<String>,
    pub status: Option<String>,
    pub published_at: Option<Timestamp>,
    pub view_count: Option<u64>,
    #[serde(default)]
    pub made_for_kids: Option<bool>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub content_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: FolderId,
    pub parent: Option<FolderId>,
    pub name: String,
    pub playlist_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UploadState {
    Queued,
    Uploading,
    Created,
    MetadataSet,
    Processing,
    Verified,
    LocalDeleted,
    Failed,
    BlockedAuth,
    BlockedLimit,
    Cancelled,
}
str_enum!(UploadState {
    Queued => "queued",
    Uploading => "uploading",
    Created => "created",
    MetadataSet => "metadata_set",
    Processing => "processing",
    Verified => "verified",
    LocalDeleted => "local_deleted",
    Failed => "failed",
    BlockedAuth => "blocked_auth",
    BlockedLimit => "blocked_limit",
    Cancelled => "cancelled",
});

impl UploadState {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::LocalDeleted | Self::Failed | Self::Cancelled)
    }

    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::BlockedAuth | Self::BlockedLimit)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UploadJob {
    pub id: JobId,
    pub profile_id: ProfileId,
    pub path: String,
    pub title: String,
    pub description: String,
    pub visibility: Visibility,
    #[serde(default)]
    pub made_for_kids: bool,
    pub folder_id: Option<FolderId>,
    pub state: UploadState,
    pub video_id: Option<VideoId>,
    pub delete_local_after: bool,
    pub local_deleted: bool,
    pub attempts: u32,
    pub error: Option<String>,
    pub file_size: Option<u64>,
    pub upload_offset: u64,
    pub upload_session: Option<String>,
    pub next_attempt_at: Timestamp,
    pub resume_state: Option<UploadState>,
    pub verified_at: Option<Timestamp>,
    pub local_duration_secs: Option<f64>,
    pub processing_started_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub content_id: Option<String>,
    /// Matched an existing video by content id and was linked instead of uploaded.
    #[serde(default)]
    pub linked: bool,
}

impl UploadJob {
    pub fn is_finished(&self) -> bool {
        self.state.is_terminal()
            || (self.state == UploadState::Verified && !self.delete_local_after)
    }

    pub fn progress(&self) -> f32 {
        match self.file_size {
            Some(total) if total > 0 => (self.upload_offset as f32 / total as f32).min(1.0),
            _ => 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewUploadJob {
    pub profile_id: ProfileId,
    pub path: String,
    pub title: String,
    pub description: String,
    pub visibility: Visibility,
    #[serde(default)]
    pub made_for_kids: bool,
    pub folder_id: Option<FolderId>,
    pub delete_local_after: bool,
    pub local_duration_secs: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchOptions {
    pub visibility: Visibility,
    pub made_for_kids: bool,
    pub title_from_filename: bool,
    pub delete_local_after: bool,
    /// DriveYT folder that holds the watched folder's own DriveYT folder; None is the root.
    pub parent_folder_id: Option<FolderId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedFolder {
    pub id: WatchId,
    pub profile_id: ProfileId,
    pub path: String,
    pub folder_id: Option<FolderId>,
    pub options: WatchOptions,
    pub paused: bool,
    pub created_at: Timestamp,
    /// New videos found above the batch threshold, waiting for "Upload all"; 0 when none.
    pub pending_confirm: usize,
    /// The user approved a large batch; the next scans enqueue everything that is ready.
    pub bulk_approved: bool,
}

/// A local file seen in a watched folder. `enqueued` is false while its size is not yet stable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchFile {
    pub id: i64,
    pub watch_id: WatchId,
    pub rel_path: String,
    pub size: u64,
    pub mtime: i64,
    pub enqueued: bool,
    pub job_id: Option<JobId>,
    pub video_id: Option<VideoId>,
    pub last_state: Option<UploadState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobEvent {
    pub id: i64,
    pub job_id: JobId,
    pub at: Timestamp,
    pub kind: String,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enums_round_trip() {
        for v in [
            Visibility::Private,
            Visibility::Unlisted,
            Visibility::Public,
        ] {
            assert_eq!(Visibility::parse(v.as_str()), Some(v));
        }
        for s in [
            UploadState::Queued,
            UploadState::LocalDeleted,
            UploadState::Cancelled,
        ] {
            assert_eq!(UploadState::parse(s.as_str()), Some(s));
        }
        assert!(UploadState::Failed.is_terminal());
        assert!(!UploadState::Processing.is_terminal());
        for s in [
            "metadata_set",
            "local_deleted",
            "blocked_auth",
            "blocked_limit",
        ] {
            assert_eq!(UploadState::parse(s).unwrap().as_str(), s);
        }
    }
}
