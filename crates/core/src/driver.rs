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
pub struct UploadRequest {
    pub path: String,
    pub file_size: u64,
    pub title: String,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MockOp {
    Start,
    Query,
    Chunk,
    Metadata,
    Status,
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
}

#[derive(Debug)]
pub struct MockDriver {
    pub videos: Vec<Video>,
    pub chunk_size: u64,
    pub polls_until_processed: u32,
    state: Mutex<MockState>,
}

impl Default for MockDriver {
    fn default() -> Self {
        Self {
            videos: Vec::new(),
            chunk_size: 4,
            polls_until_processed: 0,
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
        self.chunk_size = size;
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
        st.sessions.get_mut(session).unwrap().video_id = Some(id.clone());
        video_id = Some(id);
    }
    Ok(UploadProgress {
        offset: s.offset,
        video_id,
    })
}

#[async_trait]
impl StudioDriver for MockDriver {
    async fn list_videos(&self, _page_token: Option<String>) -> CoreResult<VideoPage> {
        Ok(VideoPage {
            videos: self.videos.clone(),
            next_token: None,
        })
    }

    async fn get_video(&self, id: &VideoId) -> CoreResult<Video> {
        self.videos
            .iter()
            .find(|v| &v.id == id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(id.clone()))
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
        s.offset = (s.offset + self.chunk_size).min(s.total);
        finish(&mut st, session, self.polls_until_processed)
    }

    async fn set_metadata(&self, id: &VideoId, meta: &VideoMetadata) -> CoreResult<()> {
        let mut st = self.enter(MockOp::Metadata)?;
        st.metadata.insert(id.clone(), meta.clone());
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
