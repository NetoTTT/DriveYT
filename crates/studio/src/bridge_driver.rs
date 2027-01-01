use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use driveyt_core::driver::{
    PlaylistItemsPage, PlaylistPage, ProcessingInfo, StudioDriver, UploadProgress, UploadRequest,
    VideoMetadata, VideoPage,
};
use driveyt_core::models::{Video, VideoId, Visibility};
use driveyt_core::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::payloads::{self, ListQuery};

pub const CHUNK_SIZE: u64 = 4 * 1024 * 1024;
pub const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const MIN_CHUNK_TIMEOUT: Duration = Duration::from_secs(120);
const SLOWEST_BYTES_PER_SEC: u64 = 32 * 1024;

/// Timeout for sending `len` bytes, assuming a very slow link.
pub fn chunk_timeout(len: u64) -> Duration {
    MIN_CHUNK_TIMEOUT.max(Duration::from_secs(len / SLOWEST_BYTES_PER_SEC))
}

/// Runs bridge.js expressions inside a signed-in studio.youtube.com page.
#[async_trait]
pub trait PageEval: Send + Sync {
    /// Evaluates a promise-returning `window.__driveyt.*` expression and returns its value.
    async fn eval(&self, expr: String, timeout: Duration) -> CoreResult<Value>;

    /// Channel id of the signed-in session; `fresh` skips any cached value.
    async fn channel_id(&self, fresh: bool) -> CoreResult<String>;

    /// Sends bytes `[offset, offset + len)` of `path` to the resumable upload `url`.
    async fn upload_bytes(
        &self,
        url: &str,
        path: &str,
        offset: u64,
        len: u64,
        finalize: bool,
    ) -> CoreResult<Value> {
        inline_upload(self, url, path, offset, len, finalize).await
    }
}

/// Upload with the chunk inlined as base64 in the evaluated script.
pub async fn inline_upload<P: PageEval + ?Sized>(
    page: &P,
    url: &str,
    path: &str,
    offset: u64,
    len: u64,
    finalize: bool,
) -> CoreResult<Value> {
    let data = read_chunk(path, offset, len).await?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
    let expr = format!(
        "window.__driveyt.uploadChunk({}, {offset}, {}, {finalize})",
        json!(url),
        json!(b64)
    );
    page.eval(expr, chunk_timeout(len)).await
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadSession {
    pub url: String,
    pub frontend_upload_id: String,
    pub title: String,
    #[serde(default)]
    pub made_for_kids: bool,
    #[serde(default)]
    pub content_id: Option<String>,
}

impl UploadSession {
    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn decode(s: &str) -> CoreResult<Self> {
        serde_json::from_str(s).map_err(|_| CoreError::NotFound("bad upload session".into()))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CallResult {
    status: u16,
    body: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct UploadResult {
    pub status: u16,
    pub url: Option<String>,
    pub upload_status: Option<String>,
    pub size_received: Option<String>,
    pub body: String,
}

pub(crate) fn driver_err(e: impl std::fmt::Display) -> CoreError {
    CoreError::Driver(e.to_string())
}

fn upload_status_err(r: &UploadResult) -> Option<CoreError> {
    match r.status {
        200..=299 => None,
        401 | 403 => Some(CoreError::AuthRequired),
        404 | 410 => Some(CoreError::NotFound("upload session".into())),
        429 => Some(CoreError::UploadLimit("upload rejected".into())),
        500..=599 => Some(CoreError::Transient(format!("upload http {}", r.status))),
        s => Some(CoreError::Driver(format!("upload http {s}"))),
    }
}

fn log_result<T>(what: &str, started: Instant, status: Option<u16>, r: &CoreResult<T>) {
    let status = status.map(|s| s.to_string()).unwrap_or_else(|| "-".into());
    let ms = started.elapsed().as_millis();
    let outcome = match r {
        Ok(_) => "ok".to_string(),
        Err(e) => format!("error={e}"),
    };
    driveyt_core::log::write(
        "backend",
        &format!("{what} status={status} ms={ms} {outcome}"),
    );
}

/// StudioDriver that runs every youtubei and upload call inside a Studio page through
/// bridge.js. The page comes from CDP (user's Chrome) or the embedded webview.
pub struct BridgeDriver<P: PageEval> {
    page: P,
    counter: AtomicU64,
    chunk_size: AtomicU64,
}

impl<P: PageEval> BridgeDriver<P> {
    pub fn from_page(page: P) -> Self {
        Self {
            page,
            counter: AtomicU64::new(0),
            chunk_size: AtomicU64::new(CHUNK_SIZE),
        }
    }

    pub fn page(&self) -> &P {
        &self.page
    }

    /// Rounded down to the 256 KiB granularity resumable uploads require.
    pub fn with_chunk_size(self, size: u64) -> Self {
        self.set_chunk_size(size);
        self
    }

    fn rounded_chunk(size: u64) -> u64 {
        let g = driveyt_core::settings::CHUNK_GRANULARITY;
        (size / g).max(1) * g
    }

    pub(crate) fn chunk(&self) -> u64 {
        self.chunk_size.load(Ordering::Relaxed)
    }

    async fn eval<T: for<'de> Deserialize<'de>>(&self, expr: String) -> CoreResult<T> {
        let v = self.page.eval(expr, CALL_TIMEOUT).await?;
        serde_json::from_value(v).map_err(driver_err)
    }

    async fn channel_id(&self) -> CoreResult<String> {
        self.page.channel_id(false).await
    }

    async fn call(&self, path: &str, body: &Value) -> CoreResult<String> {
        let started = Instant::now();
        let expr = format!("window.__driveyt.call({}, {})", json!(path), body);
        let (status, r) = match self.eval::<CallResult>(expr).await {
            Ok(c) => (
                Some(c.status),
                payloads::check_response(c.status, &c.body).map(|_| c.body),
            ),
            Err(e) => (None, Err(e)),
        };
        log_result(path, started, status, &r);
        r
    }

    async fn upload_call(&self, what: &str, expr: String) -> CoreResult<UploadResult> {
        let started = Instant::now();
        let r = self.eval::<UploadResult>(expr).await;
        let status = r.as_ref().ok().map(|u| u.status);
        let r = r.and_then(|u| upload_status_err(&u).map_or(Ok(u), Err));
        log_result(what, started, status, &r);
        r
    }

    pub async fn list_videos_query(&self, q: &ListQuery) -> CoreResult<VideoPage> {
        let channel = self.channel_id().await?;
        let mut req = payloads::list_creator_videos(&channel, q);
        let mut body = None;
        for _ in 0..3 {
            match self.call(payloads::LIST_CREATOR_VIDEOS, &req).await {
                Ok(b) => {
                    body = Some(b);
                    break;
                }
                Err(CoreError::Invalid(e)) => {
                    let Some(field) = payloads::rejected_mask_field(&e) else {
                        return Err(CoreError::Invalid(e));
                    };
                    driveyt_core::log::write(
                        "backend",
                        &format!("mask field {field} rejected, retrying without it"),
                    );
                    if let Some(m) = req.get_mut("mask").and_then(|m| m.as_object_mut()) {
                        m.remove(&field);
                    }
                }
                Err(e) => return Err(e),
            }
        }
        let body = body.ok_or_else(|| CoreError::Invalid("list mask rejected".into()))?;
        if q.page_token.is_none()
            && let Some(shape) = payloads::video_shape(&body)
        {
            driveyt_core::log::write("shape", &format!("list video keys: {shape}"));
        }
        payloads::parse_video_page(&body)
    }

    async fn raw_video(&self, id: &str) -> CoreResult<payloads::RawVideo> {
        let body = self
            .call(
                payloads::GET_CREATOR_VIDEOS,
                &payloads::get_creator_videos(&[id]),
            )
            .await?;
        payloads::parse_raw_videos(&body)?
            .into_iter()
            .find(|v| v.video_id == id)
            .ok_or_else(|| CoreError::NotFound(id.into()))
    }

    async fn finalize(&self, session: &UploadSession, body: &str) -> CoreResult<VideoId> {
        let scotty = payloads::parse_scotty_resource_id(body)?;
        let channel = self.channel_id().await?;
        let body = self
            .call(
                payloads::CREATE_VIDEO,
                &payloads::create_video(
                    &channel,
                    &scotty,
                    &session.frontend_upload_id,
                    &session.title,
                    session.made_for_kids,
                    session.content_id.as_deref(),
                ),
            )
            .await?;
        payloads::parse_created_video_id(&body)
    }

    pub(crate) fn frontend_id(&self) -> String {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        format!("innertube_studio:driveyt-{t:x}-{n}:0")
    }
}

pub(crate) async fn read_chunk(path: &str, offset: u64, len: u64) -> CoreResult<Vec<u8>> {
    let mut f = tokio::fs::File::open(path)
        .await
        .map_err(|e| CoreError::Io(e.to_string()))?;
    f.seek(std::io::SeekFrom::Start(offset))
        .await
        .map_err(|e| CoreError::Io(e.to_string()))?;
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf)
        .await
        .map_err(|e| CoreError::Io(e.to_string()))?;
    Ok(buf)
}

fn str_refs(ids: &[VideoId]) -> Vec<&str> {
    ids.iter().map(String::as_str).collect()
}

#[async_trait]
impl<P: PageEval> StudioDriver for BridgeDriver<P> {
    fn is_live(&self) -> bool {
        true
    }

    fn set_chunk_size(&self, size: u64) {
        self.chunk_size
            .store(Self::rounded_chunk(size), Ordering::Relaxed);
    }

    async fn check_session(&self) -> CoreResult<String> {
        let started = Instant::now();
        let r = self.page.channel_id(true).await;
        log_result("session", started, None, &r);
        r
    }

    async fn list_videos(&self, page_token: Option<String>) -> CoreResult<VideoPage> {
        self.list_videos_query(&ListQuery {
            page_token,
            ..Default::default()
        })
        .await
    }

    async fn get_video(&self, id: &VideoId) -> CoreResult<Video> {
        Ok(self.raw_video(id).await?.into_video())
    }

    async fn start_upload(&self, req: &UploadRequest) -> CoreResult<String> {
        let fid = self.frontend_id();
        let expr = format!(
            "window.__driveyt.uploadStart({}, {})",
            json!(fid),
            req.file_size
        );
        let r = self.upload_call("upload/start", expr).await?;
        let url = r
            .url
            .ok_or_else(|| CoreError::Driver("upload: no session url".into()))?;
        Ok(UploadSession {
            url,
            frontend_upload_id: fid,
            title: req.title.clone(),
            made_for_kids: req.made_for_kids,
            content_id: req.content_id.clone(),
        }
        .encode())
    }

    async fn query_upload(&self, session: &str) -> CoreResult<UploadProgress> {
        let s = UploadSession::decode(session)?;
        let expr = format!("window.__driveyt.uploadQuery({})", json!(s.url));
        let r = self.upload_call("upload/query", expr).await?;
        let offset = r
            .size_received
            .as_deref()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let video_id = if r.upload_status.as_deref() == Some("final") {
            Some(self.finalize(&s, &r.body).await?)
        } else {
            None
        };
        Ok(UploadProgress { offset, video_id })
    }

    async fn upload_chunk(
        &self,
        session: &str,
        path: &str,
        offset: u64,
        total: u64,
    ) -> CoreResult<UploadProgress> {
        let s = UploadSession::decode(session)?;
        let len = self.chunk().min(total.saturating_sub(offset));
        let finalize = offset + len >= total;
        let started = Instant::now();
        let r = self
            .page
            .upload_bytes(&s.url, path, offset, len, finalize)
            .await
            .and_then(|v| serde_json::from_value::<UploadResult>(v).map_err(driver_err));
        let status = r.as_ref().ok().map(|u| u.status);
        let r = r.and_then(|u| upload_status_err(&u).map_or(Ok(u), Err));
        log_result(
            &format!("upload/chunk offset={offset} len={len} final={finalize}"),
            started,
            status,
            &r,
        );
        let r = r?;
        let video_id = if finalize {
            Some(self.finalize(&s, &r.body).await?)
        } else {
            None
        };
        Ok(UploadProgress {
            offset: offset + len,
            video_id,
        })
    }

    async fn set_metadata(&self, id: &VideoId, meta: &VideoMetadata) -> CoreResult<()> {
        let body = self
            .call(
                payloads::METADATA_UPDATE,
                &payloads::metadata_update(id, meta),
            )
            .await?;
        payloads::check_metadata_update(&body)
    }

    async fn set_thumbnail(&self, id: &VideoId, path: &str) -> CoreResult<()> {
        let image = driveyt_core::thumbnails::load_thumbnail(std::path::Path::new(path))?;
        let body = self
            .call(
                payloads::METADATA_UPDATE,
                &payloads::metadata_update_thumbnail(id, &image),
            )
            .await?;
        payloads::check_metadata_update(&body)
    }

    async fn processing_status(&self, id: &VideoId) -> CoreResult<ProcessingInfo> {
        Ok(self.raw_video(id).await?.processing_info())
    }

    async fn delete_video(&self, id: &VideoId) -> CoreResult<()> {
        self.call(payloads::VIDEO_DELETE, &payloads::video_delete(id))
            .await?;
        Ok(())
    }

    async fn list_playlists(&self, page_token: Option<String>) -> CoreResult<PlaylistPage> {
        let channel = self.channel_id().await?;
        let mut req = payloads::list_creator_playlists(&channel, page_token.as_deref());
        for _ in 0..3 {
            match self.call(payloads::LIST_CREATOR_PLAYLISTS, &req).await {
                Ok(body) => return payloads::parse_playlist_page(&body),
                Err(CoreError::Invalid(e)) => {
                    let Some(field) = payloads::rejected_mask_field(&e) else {
                        return Err(CoreError::Invalid(e));
                    };
                    driveyt_core::log::write(
                        "backend",
                        &format!("playlist mask field {field} rejected, retrying without it"),
                    );
                    if let Some(m) = req.get_mut("mask").and_then(|m| m.as_object_mut()) {
                        m.remove(&field);
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Err(CoreError::Invalid("playlist list mask rejected".into()))
    }

    async fn create_playlist(
        &self,
        title: &str,
        visibility: Visibility,
        video_ids: &[VideoId],
    ) -> CoreResult<String> {
        let body = self
            .call(
                payloads::PLAYLIST_CREATE,
                &payloads::playlist_create(title, visibility, &str_refs(video_ids)),
            )
            .await?;
        payloads::parse_playlist_id(&body)
    }

    async fn list_playlist_items(
        &self,
        playlist_id: &str,
        page_token: Option<String>,
    ) -> CoreResult<PlaylistItemsPage> {
        let body = self
            .call(
                payloads::LIST_CREATOR_PLAYLIST_VIDEOS,
                &payloads::list_creator_playlist_videos(playlist_id, page_token.as_deref()),
            )
            .await?;
        payloads::parse_playlist_items_page(&body)
    }

    async fn set_playlist_description(
        &self,
        playlist_id: &str,
        description: &str,
    ) -> CoreResult<()> {
        self.call(
            payloads::EDIT_PLAYLIST,
            &payloads::playlist_set_description(playlist_id, description),
        )
        .await?;
        Ok(())
    }

    async fn delete_playlist(&self, playlist_id: &str) -> CoreResult<()> {
        self.call(
            payloads::PLAYLIST_DELETE,
            &payloads::playlist_delete(playlist_id),
        )
        .await?;
        Ok(())
    }

    async fn add_to_playlist(&self, playlist_id: &str, video_ids: &[VideoId]) -> CoreResult<()> {
        self.call(
            payloads::EDIT_PLAYLIST,
            &payloads::playlist_add_videos(playlist_id, &str_refs(video_ids)),
        )
        .await?;
        Ok(())
    }

    async fn remove_from_playlist(
        &self,
        playlist_id: &str,
        video_ids: &[VideoId],
    ) -> CoreResult<()> {
        self.call(
            payloads::EDIT_PLAYLIST,
            &payloads::playlist_remove_videos(playlist_id, &str_refs(video_ids)),
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_roundtrip() {
        let s = UploadSession {
            url: "https://upload.youtube.com/x?id=1".into(),
            frontend_upload_id: "f".into(),
            title: "t".into(),
            made_for_kids: true,
            content_id: Some("c".into()),
        };
        assert_eq!(UploadSession::decode(&s.encode()).unwrap(), s);
        let old = r#"{"url":"u","frontend_upload_id":"f","title":"t"}"#;
        assert_eq!(UploadSession::decode(old).unwrap().content_id, None);
        assert!(matches!(
            UploadSession::decode("nope"),
            Err(CoreError::NotFound(_))
        ));
    }

    #[test]
    fn chunk_timeout_scales() {
        assert_eq!(chunk_timeout(1024), MIN_CHUNK_TIMEOUT);
        assert!(chunk_timeout(64 * 1024 * 1024) > MIN_CHUNK_TIMEOUT);
    }

    #[test]
    fn bridge_defines_api() {
        for f in [
            "call",
            "session",
            "uploadStart",
            "uploadQuery",
            "uploadChunk",
            "uploadChunkFrom",
            "__driveyt",
        ] {
            assert!(crate::BRIDGE_JS.contains(f));
        }
    }
}
