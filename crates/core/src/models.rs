use serde::{Deserialize, Serialize};

pub type VideoId = String;
pub type FolderId = i64;
pub type JobId = i64;
pub type ProfileId = i64;
pub type Timestamp = i64;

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
    Processing,
    Done,
    Failed,
    Cancelled,
}
str_enum!(UploadState {
    Queued => "queued",
    Uploading => "uploading",
    Processing => "processing",
    Done => "done",
    Failed => "failed",
    Cancelled => "cancelled",
});

impl UploadState {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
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
    pub folder_id: Option<FolderId>,
    pub state: UploadState,
    pub video_id: Option<VideoId>,
    pub delete_local_after: bool,
    pub local_deleted: bool,
    pub attempts: u32,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewUploadJob {
    pub profile_id: ProfileId,
    pub path: String,
    pub title: String,
    pub description: String,
    pub visibility: Visibility,
    pub folder_id: Option<FolderId>,
    pub delete_local_after: bool,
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
        for v in [Visibility::Private, Visibility::Unlisted, Visibility::Public] {
            assert_eq!(Visibility::parse(v.as_str()), Some(v));
        }
        for s in [UploadState::Queued, UploadState::Done, UploadState::Cancelled] {
            assert_eq!(UploadState::parse(s.as_str()), Some(s));
        }
        assert!(UploadState::Failed.is_terminal());
        assert!(!UploadState::Processing.is_terminal());
    }
}
