use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use async_trait::async_trait;

use crate::error::{CoreError, CoreResult};
use crate::models::{Video, VideoId, Visibility};

#[derive(Debug, Clone, Default)]
pub struct VideoPage {
    pub videos: Vec<Video>,
    pub next_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistInfo {
    pub id: String,
    pub title: String,
    pub visibility: Visibility,
    pub video_count: Option<u64>,
    /// `None` when the listing did not include descriptions.
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaylistPage {
    pub playlists: Vec<PlaylistInfo>,
    pub next_token: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaylistItemsPage {
    pub video_ids: Vec<VideoId>,
    pub next_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadRequest {
    pub path: String,
    pub file_size: u64,
    pub title: String,
    pub made_for_kids: bool,
    /// Known before the upload starts: the driver may send the marker with the initial metadata.
    pub content_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UploadProgress {
    pub offset: u64,
    pub video_id: Option<VideoId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VideoMetadata {
    pub title: String,
    pub description: String,
    pub visibility: Visibility,
    /// `None` leaves the audience setting untouched.
    pub made_for_kids: Option<bool>,
    /// `None` leaves the tags untouched; `Some` replaces all of them.
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProcessingInfo {
    pub status: String,
    pub draft_status: Option<String>,
    pub failure_reason: Option<String>,
    pub processing_in_progress: bool,
    pub resolution_sd: Option<String>,
    pub resolution_hd: Option<String>,
    pub checks_status: Option<String>,
    pub length_secs: Option<f64>,
}

impl ProcessingInfo {
    pub fn processed(length_secs: f64) -> Self {
        Self {
            status: crate::verification::STATUS_PROCESSED.into(),
            draft_status: Some("DRAFT_STATUS_NONE".into()),
            failure_reason: None,
            processing_in_progress: false,
            resolution_sd: Some(crate::verification::RESOLUTION_DONE.into()),
            resolution_hd: Some(crate::verification::RESOLUTION_DONE.into()),
            checks_status: Some(crate::verification::CHECKS_COMPLETED.into()),
            length_secs: Some(length_secs),
        }
    }
}

#[async_trait]
pub trait StudioDriver: Send + Sync {
    async fn list_videos(&self, page_token: Option<String>) -> CoreResult<VideoPage>;
    async fn get_video(&self, id: &VideoId) -> CoreResult<Video>;

    /// Opens a resumable upload session and returns its handle.
    async fn start_upload(&self, req: &UploadRequest) -> CoreResult<String>;
    /// Server-side view of a session. `NotFound` means the session expired.
    async fn query_upload(&self, session: &str) -> CoreResult<UploadProgress>;
    /// Sends the next chunk starting at `offset`; returns the new server offset.
    async fn upload_chunk(
        &self,
        session: &str,
        path: &str,
        offset: u64,
        total: u64,
    ) -> CoreResult<UploadProgress>;
    async fn set_metadata(&self, id: &VideoId, meta: &VideoMetadata) -> CoreResult<()>;
    async fn processing_status(&self, id: &VideoId) -> CoreResult<ProcessingInfo>;

    async fn delete_video(&self, id: &VideoId) -> CoreResult<()>;
    async fn list_playlists(&self, page_token: Option<String>) -> CoreResult<PlaylistPage>;
    async fn create_playlist(
        &self,
        title: &str,
        visibility: Visibility,
        video_ids: &[VideoId],
    ) -> CoreResult<String>;
    async fn list_playlist_items(
        &self,
        playlist_id: &str,
        page_token: Option<String>,
    ) -> CoreResult<PlaylistItemsPage>;
    async fn delete_playlist(&self, playlist_id: &str) -> CoreResult<()>;
    async fn add_to_playlist(&self, playlist_id: &str, video_ids: &[VideoId]) -> CoreResult<()>;
    async fn remove_from_playlist(
        &self,
        playlist_id: &str,
        video_ids: &[VideoId],
    ) -> CoreResult<()>;
    async fn set_playlist_description(
        &self,
        _playlist_id: &str,
        _description: &str,
    ) -> CoreResult<()> {
        Err(CoreError::NotImplemented)
    }
    /// Uploads a custom thumbnail (jpg/png, <= 2 MB) read from `path`.
    async fn set_thumbnail(&self, id: &VideoId, path: &str) -> CoreResult<()>;

    /// Checks the browser session and returns the signed-in channel id.
    /// `AuthRequired` means reachable but signed out; other errors mean unreachable.
    async fn check_session(&self) -> CoreResult<String> {
        Ok("mock".into())
    }

    /// Whether this driver talks to a real backend (false for mocks).
    fn is_live(&self) -> bool {
        false
    }

    /// Changes the upload chunk size for subsequent chunks.
    fn set_chunk_size(&self, _size: u64) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MockOp {
    Start,
    Query,
    Chunk,
    Metadata,
    Status,
    Delete,
    ListPlaylists,
    CreatePlaylist,
    AddToPlaylist,
    RemoveFromPlaylist,
    ListPlaylistItems,
    DeletePlaylist,
    SetPlaylistDescription,
    Thumbnail,
    Session,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockFailure {
    Transient,
    Auth,
    Limit,
    Fatal,
    NotFound,
}

impl MockFailure {
    fn to_error(&self) -> CoreError {
        match self {
            Self::Transient => CoreError::Transient("mock".into()),
            Self::Auth => CoreError::AuthRequired,
            Self::Limit => CoreError::UploadLimit("mock".into()),
            Self::Fatal => CoreError::Invalid("mock".into()),
            Self::NotFound => CoreError::NotFound("mock".into()),
        }
    }
}

#[derive(Debug, Clone)]
struct MockSession {
    total: u64,
    offset: u64,
    video_id: Option<VideoId>,
    title: String,
    content_id: Option<String>,
}

#[derive(Debug, Default)]
struct MockState {
    sessions: HashMap<String, MockSession>,
    failures: VecDeque<(MockOp, MockFailure)>,
    metadata: HashMap<VideoId, VideoMetadata>,
    polls_left: HashMap<VideoId, u32>,
    final_status: HashMap<VideoId, String>,
    calls: Vec<MockOp>,
    next_id: u64,
    deleted: Vec<VideoId>,
    playlists: Vec<(PlaylistInfo, Vec<VideoId>)>,
    thumbnails: HashMap<VideoId, crate::thumbnails::ThumbnailImage>,
}

#[derive(Debug)]
pub struct MockDriver {
    pub videos: Vec<Video>,
    pub chunk_size: std::sync::atomic::AtomicU64,
    pub polls_until_processed: u32,
    /// Pretend to be a real backend so connection checks run.
    pub live: bool,
    /// Page size for list_playlist_items (0 = everything in one page).
    pub playlist_page_size: usize,
    /// list_videos leaves out tags and descriptions, like a narrow list mask.
    pub list_omits_details: bool,
    state: Mutex<MockState>,
}

impl Default for MockDriver {
    fn default() -> Self {
        Self {
            videos: Vec::new(),
            chunk_size: 4.into(),
            polls_until_processed: 0,
            live: false,
            playlist_page_size: 0,
            list_omits_details: false,
            state: Mutex::default(),
        }
    }
}

impl MockDriver {
    pub fn with_polls(mut self, polls: u32) -> Self {
        self.polls_until_processed = polls;
        self
    }

    pub fn with_chunk_size(mut self, size: u64) -> Self {
        self.chunk_size = size.into();
        self
    }

    pub fn fail_next(&self, op: MockOp, failure: MockFailure) {
        self.state.lock().unwrap().failures.push_back((op, failure));
    }

    pub fn set_final_status(&self, video: &str, status: &str) {
        self.state
            .lock()
            .unwrap()
            .final_status
            .insert(video.into(), status.into());
    }

    pub fn seed_processed(&self, video: &str) {
        self.state
            .lock()
            .unwrap()
            .polls_left
            .insert(video.into(), 0);
    }

    pub fn remove_video(&self, video: &str) {
        self.state.lock().unwrap().polls_left.remove(video);
    }

    pub fn metadata_of(&self, video: &str) -> Option<VideoMetadata> {
        self.state.lock().unwrap().metadata.get(video).cloned()
    }

    pub fn calls(&self, op: MockOp) -> usize {
        self.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| **c == op)
            .count()
    }

    pub fn deleted_videos(&self) -> Vec<VideoId> {
        self.state.lock().unwrap().deleted.clone()
    }

    pub fn seed_playlist(&self, id: &str, title: &str, videos: &[&str]) {
        self.state.lock().unwrap().playlists.push((
            PlaylistInfo {
                id: id.into(),
                title: title.into(),
                visibility: Visibility::Private,
                video_count: Some(videos.len() as u64),
                description: Some(String::new()),
            },
            videos.iter().map(|v| v.to_string()).collect(),
        ));
    }

    pub fn seed_playlist_with_description(&self, id: &str, title: &str, description: &str) {
        self.seed_playlist(id, title, &[]);
        if let Some((p, _)) = self.state.lock().unwrap().playlists.last_mut() {
            p.description = Some(description.into());
        }
    }

    pub fn playlists(&self) -> Vec<PlaylistInfo> {
        let st = self.state.lock().unwrap();
        st.playlists.iter().map(|(p, _)| p.clone()).collect()
    }

    pub fn playlist_videos(&self, id: &str) -> Option<Vec<VideoId>> {
        self.state
            .lock()
            .unwrap()
            .playlists
            .iter()
            .find(|(p, _)| p.id == id)
            .map(|(_, v)| v.clone())
    }

    pub fn thumbnail_of(&self, video: &str) -> Option<crate::thumbnails::ThumbnailImage> {
        self.state.lock().unwrap().thumbnails.get(video).cloned()
    }

    pub fn session_count(&self) -> usize {
        self.state.lock().unwrap().sessions.len()
    }

    /// Advances a session server-side without the client seeing the response.
    pub fn advance_session(&self, session: &str, bytes: u64) {
        let mut st = self.state.lock().unwrap();
        if let Some(s) = st.sessions.get_mut(session) {
            s.offset = (s.offset + bytes).min(s.total);
        }
    }

    pub fn expire_session(&self, session: &str) {
        self.state.lock().unwrap().sessions.remove(session);
    }

    fn enter(&self, op: MockOp) -> CoreResult<std::sync::MutexGuard<'_, MockState>> {
        let mut st = self.state.lock().unwrap();
        st.calls.push(op);
        if st.failures.front().is_some_and(|(o, _)| *o == op) {
            let (_, f) = st.failures.pop_front().unwrap();
            return Err(f.to_error());
        }
        Ok(st)
    }
}

fn finish(st: &mut MockState, session: &str, polls: u32) -> CoreResult<UploadProgress> {
    let s = st
        .sessions
        .get(session)
        .cloned()
        .ok_or_else(|| CoreError::NotFound(session.into()))?;
    let mut video_id = s.video_id.clone();
    if s.offset >= s.total && video_id.is_none() {
        st.next_id += 1;
        let id = format!("vid{}", st.next_id);
        st.polls_left.insert(id.clone(), polls);
        if let Some(cid) = &s.content_id {
            st.metadata.insert(
                id.clone(),
                VideoMetadata {
                    title: s.title.clone(),
                    description: crate::identity::marker_line(cid),
                    tags: Some(vec![crate::identity::marker_tag(cid)]),
                    ..Default::default()
                },
            );
        }
        st.sessions.get_mut(session).unwrap().video_id = Some(id.clone());
        video_id = Some(id);
    }
    Ok(UploadProgress {
        offset: s.offset,
        video_id,
    })
}

fn overlay_metadata(st: &MockState, v: &mut Video) {
    if let Some(m) = st.metadata.get(&v.id) {
        v.title = m.title.clone();
        v.description = m.description.clone();
        v.visibility = m.visibility;
        if let Some(t) = &m.tags {
            v.tags = t.clone();
        }
    }
}

fn uploaded_video(st: &MockState, id: &VideoId) -> Video {
    let meta = st.metadata.get(id);
    Video {
        id: id.clone(),
        title: meta.map_or_else(|| id.clone(), |m| m.title.clone()),
        description: meta.map(|m| m.description.clone()).unwrap_or_default(),
        visibility: meta.map(|m| m.visibility).unwrap_or_default(),
        tags: meta.and_then(|m| m.tags.clone()).unwrap_or_default(),
        duration_secs: Some(60),
        ..Default::default()
    }
}

#[async_trait]
impl StudioDriver for MockDriver {
    fn is_live(&self) -> bool {
        self.live
    }

    fn set_chunk_size(&self, size: u64) {
        self.chunk_size
            .store(size, std::sync::atomic::Ordering::Relaxed);
    }

    async fn check_session(&self) -> CoreResult<String> {
        drop(self.enter(MockOp::Session)?);
        Ok("UCmock".into())
    }

    /// Seeded videos plus uploaded ones, minus anything deleted through the driver.
    async fn list_videos(&self, _page_token: Option<String>) -> CoreResult<VideoPage> {
        let st = self.state.lock().unwrap();
        let mut videos: Vec<Video> = self
            .videos
            .iter()
            .filter(|v| !st.deleted.contains(&v.id))
            .cloned()
            .map(|mut v| {
                overlay_metadata(&st, &mut v);
                v
            })
            .collect();
        let mut uploaded: Vec<&VideoId> = st
            .polls_left
            .keys()
            .filter(|id| !self.videos.iter().any(|v| &v.id == *id))
            .collect();
        uploaded.sort();
        for id in uploaded {
            videos.push(uploaded_video(&st, id));
        }
        if self.list_omits_details {
            for v in &mut videos {
                v.description.clear();
                v.tags.clear();
            }
        }
        Ok(VideoPage {
            videos,
            next_token: None,
        })
    }

    async fn get_video(&self, id: &VideoId) -> CoreResult<Video> {
        let st = self.state.lock().unwrap();
        if let Some(v) = self.videos.iter().find(|v| &v.id == id) {
            let mut v = v.clone();
            overlay_metadata(&st, &mut v);
            return Ok(v);
        }
        if st.polls_left.contains_key(id) {
            return Ok(uploaded_video(&st, id));
        }
        Err(CoreError::NotFound(id.clone()))
    }

    async fn start_upload(&self, req: &UploadRequest) -> CoreResult<String> {
        let mut st = self.enter(MockOp::Start)?;
        st.next_id += 1;
        let session = format!("session{}", st.next_id);
        st.sessions.insert(
            session.clone(),
            MockSession {
                total: req.file_size,
                offset: 0,
                video_id: None,
                title: req.title.clone(),
                content_id: req.content_id.clone(),
            },
        );
        Ok(session)
    }

    async fn query_upload(&self, session: &str) -> CoreResult<UploadProgress> {
        let mut st = self.enter(MockOp::Query)?;
        finish(&mut st, session, self.polls_until_processed)
    }

    async fn upload_chunk(
        &self,
        session: &str,
        _path: &str,
        offset: u64,
        _total: u64,
    ) -> CoreResult<UploadProgress> {
        let mut st = self.enter(MockOp::Chunk)?;
        let s = st
            .sessions
            .get_mut(session)
            .ok_or_else(|| CoreError::NotFound(session.into()))?;
        if offset != s.offset {
            return Err(CoreError::Invalid(format!(
                "offset mismatch {offset} != {}",
                s.offset
            )));
        }
        s.offset =
            (s.offset + self.chunk_size.load(std::sync::atomic::Ordering::Relaxed)).min(s.total);
        finish(&mut st, session, self.polls_until_processed)
    }

    async fn set_metadata(&self, id: &VideoId, meta: &VideoMetadata) -> CoreResult<()> {
        let mut st = self.enter(MockOp::Metadata)?;
        let mut meta = meta.clone();
        if meta.tags.is_none() {
            meta.tags = st.metadata.get(id).and_then(|m| m.tags.clone());
        }
        st.metadata.insert(id.clone(), meta);
        Ok(())
    }

    async fn processing_status(&self, id: &VideoId) -> CoreResult<ProcessingInfo> {
        let mut st = self.enter(MockOp::Status)?;
        let left = st
            .polls_left
            .get_mut(id)
            .ok_or_else(|| CoreError::NotFound(id.clone()))?;
        if *left > 0 {
            *left -= 1;
            return Ok(ProcessingInfo {
                status: "VIDEO_STATUS_UPLOADED".into(),
                processing_in_progress: true,
                ..Default::default()
            });
        }
        let status = st
            .final_status
            .get(id)
            .cloned()
            .unwrap_or_else(|| "VIDEO_STATUS_PROCESSED".into());
        Ok(ProcessingInfo {
            status,
            ..ProcessingInfo::processed(60.0)
        })
    }

    async fn delete_video(&self, id: &VideoId) -> CoreResult<()> {
        let mut st = self.enter(MockOp::Delete)?;
        let known = self.videos.iter().any(|v| &v.id == id) || st.polls_left.contains_key(id);
        if !known || st.deleted.contains(id) {
            return Err(CoreError::NotFound(id.clone()));
        }
        st.deleted.push(id.clone());
        st.polls_left.remove(id);
        Ok(())
    }

    async fn list_playlists(&self, _page_token: Option<String>) -> CoreResult<PlaylistPage> {
        let st = self.enter(MockOp::ListPlaylists)?;
        Ok(PlaylistPage {
            playlists: st.playlists.iter().map(|(p, _)| p.clone()).collect(),
            next_token: None,
        })
    }

    async fn create_playlist(
        &self,
        title: &str,
        visibility: Visibility,
        video_ids: &[VideoId],
    ) -> CoreResult<String> {
        let mut st = self.enter(MockOp::CreatePlaylist)?;
        st.next_id += 1;
        let id = format!("PL{}", st.next_id);
        st.playlists.push((
            PlaylistInfo {
                id: id.clone(),
                title: title.into(),
                visibility,
                video_count: Some(video_ids.len() as u64),
                description: Some(String::new()),
            },
            video_ids.to_vec(),
        ));
        Ok(id)
    }

    async fn list_playlist_items(
        &self,
        playlist_id: &str,
        page_token: Option<String>,
    ) -> CoreResult<PlaylistItemsPage> {
        let st = self.enter(MockOp::ListPlaylistItems)?;
        let (_, vids) = st
            .playlists
            .iter()
            .find(|(p, _)| p.id == playlist_id)
            .ok_or_else(|| CoreError::NotFound(playlist_id.into()))?;
        let start: usize = page_token.and_then(|t| t.parse().ok()).unwrap_or(0);
        let size = if self.playlist_page_size == 0 {
            vids.len().max(1)
        } else {
            self.playlist_page_size
        };
        let end = (start + size).min(vids.len());
        Ok(PlaylistItemsPage {
            video_ids: vids.get(start..end).unwrap_or_default().to_vec(),
            next_token: (end < vids.len()).then(|| end.to_string()),
        })
    }

    async fn set_playlist_description(
        &self,
        playlist_id: &str,
        description: &str,
    ) -> CoreResult<()> {
        let mut st = self.enter(MockOp::SetPlaylistDescription)?;
        let (p, _) = st
            .playlists
            .iter_mut()
            .find(|(p, _)| p.id == playlist_id)
            .ok_or_else(|| CoreError::NotFound(playlist_id.into()))?;
        p.description = Some(description.into());
        Ok(())
    }

    async fn delete_playlist(&self, playlist_id: &str) -> CoreResult<()> {
        let mut st = self.enter(MockOp::DeletePlaylist)?;
        let before = st.playlists.len();
        st.playlists.retain(|(p, _)| p.id != playlist_id);
        if st.playlists.len() == before {
            return Err(CoreError::NotFound(playlist_id.into()));
        }
        Ok(())
    }

    async fn add_to_playlist(&self, playlist_id: &str, video_ids: &[VideoId]) -> CoreResult<()> {
        let mut st = self.enter(MockOp::AddToPlaylist)?;
        let (p, vids) = st
            .playlists
            .iter_mut()
            .find(|(p, _)| p.id == playlist_id)
            .ok_or_else(|| CoreError::NotFound(playlist_id.into()))?;
        vids.extend(video_ids.iter().cloned());
        p.video_count = Some(vids.len() as u64);
        Ok(())
    }

    async fn remove_from_playlist(
        &self,
        playlist_id: &str,
        video_ids: &[VideoId],
    ) -> CoreResult<()> {
        let mut st = self.enter(MockOp::RemoveFromPlaylist)?;
        let (p, vids) = st
            .playlists
            .iter_mut()
            .find(|(p, _)| p.id == playlist_id)
            .ok_or_else(|| CoreError::NotFound(playlist_id.into()))?;
        vids.retain(|v| !video_ids.contains(v));
        p.video_count = Some(vids.len() as u64);
        Ok(())
    }

    async fn set_thumbnail(&self, id: &VideoId, path: &str) -> CoreResult<()> {
        let image = crate::thumbnails::load_thumbnail(std::path::Path::new(path))?;
        let mut st = self.enter(MockOp::Thumbnail)?;
        if !self.videos.iter().any(|v| &v.id == id) && !st.polls_left.contains_key(id) {
            return Err(CoreError::NotFound(id.clone()));
        }
        st.thumbnails.insert(id.clone(), image);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_driver_missing_video_is_not_found() {
        let driver = MockDriver::default();
        let result = futures::executor::block_on(driver.get_video(&"x".to_string()));
        assert!(matches!(result, Err(CoreError::NotFound(_))));
    }
}
