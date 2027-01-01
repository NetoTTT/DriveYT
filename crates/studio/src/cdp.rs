use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use base64::Engine;
use chromiumoxide::{Browser, Page};
use driveyt_core::driver::{
    PlaylistItemsPage, PlaylistPage, ProcessingInfo, StudioDriver, UploadProgress, UploadRequest,
    VideoMetadata, VideoPage,
};
use driveyt_core::models::{Video, VideoId, Visibility};
use driveyt_core::{CoreError, CoreResult};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::Mutex;

use crate::payloads::{self, ListQuery};

pub const DEFAULT_DEBUG_URL: &str = driveyt_core::settings::DEFAULT_DEBUG_URL;
pub const STUDIO_URL: &str = "https://studio.youtube.com/";
pub const CHUNK_SIZE: u64 = 4 * 1024 * 1024;

struct Connection {
    _browser: Browser,
    page: Page,
    channel_id: String,
}

/// StudioDriver over CDP, talking to an already-running Chrome with remote debugging
/// enabled and a signed-in studio.youtube.com tab. All youtubei calls run inside the page.
pub struct CdpStudioDriver {
    debug_url: String,
    conn: Mutex<Option<Connection>>,
    counter: AtomicU64,
    chunk_size: AtomicU64,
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
        serde_json::from_str(s).map_err(|_| CoreError::NotFound(format!("bad session: {s}")))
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
struct UploadResult {
    status: u16,
    url: Option<String>,
    upload_status: Option<String>,
    size_received: Option<String>,
    body: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SessionInfo {
    logged_in: bool,
    channel_id: Option<String>,
}

fn driver_err(e: impl std::fmt::Display) -> CoreError {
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

impl CdpStudioDriver {
    pub fn new(debug_url: impl Into<String>) -> Self {
        Self {
            debug_url: debug_url.into(),
            conn: Mutex::new(None),
            counter: AtomicU64::new(0),
            chunk_size: AtomicU64::new(CHUNK_SIZE),
        }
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

    fn chunk(&self) -> u64 {
        self.chunk_size.load(Ordering::Relaxed)
    }

    async fn connect(&self) -> CoreResult<Connection> {
        let (browser, mut handler) = Browser::connect(&self.debug_url)
            .await
            .map_err(driver_err)?;
        tokio::spawn(async move { while handler.next().await.is_some() {} });
        let mut page = None;
        for p in browser.pages().await.map_err(driver_err)? {
            if let Ok(Some(url)) = p.url().await
                && url.starts_with(STUDIO_URL)
            {
                page = Some(p);
                break;
            }
        }
        let page = match page {
            Some(p) => p,
            None => browser.new_page(STUDIO_URL).await.map_err(driver_err)?,
        };
        page.evaluate(crate::BRIDGE_JS).await.map_err(driver_err)?;
        let info: SessionInfo = page
            .evaluate("window.__driveyt.session()")
            .await
            .map_err(driver_err)?
            .into_value()
            .map_err(driver_err)?;
        if !info.logged_in {
            return Err(CoreError::AuthRequired);
        }
        let channel_id = info.channel_id.ok_or(CoreError::AuthRequired)?;
        Ok(Connection {
            _browser: browser,
            page,
            channel_id,
        })
    }

    async fn eval<T: for<'de> Deserialize<'de>>(&self, expr: String) -> CoreResult<(T, String)> {
        let mut guard = self.conn.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect().await?);
        }
        let conn = guard.as_ref().unwrap();
        let channel = conn.channel_id.clone();
        let full = format!(
            "(async () => {{ {} return await {expr}; }})()",
            crate::BRIDGE_JS
        );
        match conn.page.evaluate(full).await {
            Ok(r) => Ok((r.into_value().map_err(driver_err)?, channel)),
            Err(e) => {
                *guard = None;
                Err(CoreError::Transient(e.to_string()))
            }
        }
    }

    async fn channel_id(&self) -> CoreResult<String> {
        Ok(self.eval::<Value>("null".into()).await?.1)
    }

    async fn call(&self, path: &str, body: &Value) -> CoreResult<String> {
        let expr = format!("window.__driveyt.call({}, {})", json!(path), body);
        let (r, _): (CallResult, _) = self.eval(expr).await?;
        payloads::check_response(r.status, &r.body)?;
        Ok(r.body)
    }

    pub async fn list_videos_query(&self, q: &ListQuery) -> CoreResult<VideoPage> {
        let channel = self.channel_id().await?;
        let body = self
            .call(
                payloads::LIST_CREATOR_VIDEOS,
                &payloads::list_creator_videos(&channel, q),
            )
            .await?;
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

    pub async fn delete_video(&self, id: &VideoId) -> CoreResult<()> {
        self.call(payloads::VIDEO_DELETE, &payloads::video_delete(id))
            .await?;
        Ok(())
    }

    pub async fn list_playlists(&self, page_token: Option<&str>) -> CoreResult<PlaylistPage> {
        let channel = self.channel_id().await?;
        let body = self
            .call(
                payloads::LIST_CREATOR_PLAYLISTS,
                &payloads::list_creator_playlists(&channel, page_token),
            )
            .await?;
        payloads::parse_playlist_page(&body)
    }

    pub async fn create_playlist(
        &self,
        title: &str,
        visibility: Visibility,
        video_ids: &[&str],
    ) -> CoreResult<String> {
        let body = self
            .call(
                payloads::PLAYLIST_CREATE,
                &payloads::playlist_create(title, visibility, video_ids),
            )
            .await?;
        payloads::parse_playlist_id(&body)
    }

    pub async fn list_playlist_items(
        &self,
        playlist_id: &str,
        page_token: Option<&str>,
    ) -> CoreResult<PlaylistItemsPage> {
        let body = self
            .call(
                payloads::LIST_CREATOR_PLAYLIST_VIDEOS,
                &payloads::list_creator_playlist_videos(playlist_id, page_token),
            )
            .await?;
        payloads::parse_playlist_items_page(&body)
    }

    pub async fn delete_playlist(&self, playlist_id: &str) -> CoreResult<()> {
        self.call(
            payloads::PLAYLIST_DELETE,
            &payloads::playlist_delete(playlist_id),
        )
        .await?;
        Ok(())
    }

    pub async fn add_to_playlist(&self, playlist_id: &str, video_ids: &[&str]) -> CoreResult<()> {
        self.call(
            payloads::EDIT_PLAYLIST,
            &payloads::playlist_add_videos(playlist_id, video_ids),
        )
        .await?;
        Ok(())
    }

    pub async fn remove_from_playlist(
        &self,
        playlist_id: &str,
        video_ids: &[&str],
    ) -> CoreResult<()> {
        self.call(
            payloads::EDIT_PLAYLIST,
            &payloads::playlist_remove_videos(playlist_id, video_ids),
        )
        .await?;
        Ok(())
    }

    async fn finalize(&self, session: &UploadSession, r: &UploadResult) -> CoreResult<VideoId> {
        let scotty = payloads::parse_scotty_resource_id(&r.body)?;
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

    fn frontend_id(&self) -> String {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        format!("innertube_studio:driveyt-{t:x}-{n}:0")
    }
}

async fn read_chunk(path: &str, offset: u64, len: u64) -> CoreResult<Vec<u8>> {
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

#[async_trait]
impl StudioDriver for CdpStudioDriver {
    fn is_live(&self) -> bool {
        true
    }

    fn set_chunk_size(&self, size: u64) {
        self.chunk_size
            .store(Self::rounded_chunk(size), Ordering::Relaxed);
    }

    async fn check_session(&self) -> CoreResult<String> {
        self.channel_id().await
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
        let (r, _): (UploadResult, _) = self.eval(expr).await?;
        if let Some(e) = upload_status_err(&r) {
            return Err(e);
        }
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
        let (r, _): (UploadResult, _) = self.eval(expr).await?;
        if let Some(e) = upload_status_err(&r) {
            return Err(e);
        }
        let offset = r
            .size_received
            .as_deref()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let video_id = if r.upload_status.as_deref() == Some("final") {
            Some(self.finalize(&s, &r).await?)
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
        let data = read_chunk(path, offset, len).await?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
        let expr = format!(
            "window.__driveyt.uploadChunk({}, {offset}, {}, {finalize})",
            json!(s.url),
            json!(b64)
        );
        let (r, _): (UploadResult, _) = self.eval(expr).await?;
        if let Some(e) = upload_status_err(&r) {
            return Err(e);
        }
        let new_offset = offset + len;
        let video_id = if finalize {
            Some(self.finalize(&s, &r).await?)
        } else {
            None
        };
        Ok(UploadProgress {
            offset: new_offset,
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
        CdpStudioDriver::delete_video(self, id).await
    }

    async fn list_playlists(&self, page_token: Option<String>) -> CoreResult<PlaylistPage> {
        CdpStudioDriver::list_playlists(self, page_token.as_deref()).await
    }

    async fn create_playlist(
        &self,
        title: &str,
        visibility: Visibility,
        video_ids: &[VideoId],
    ) -> CoreResult<String> {
        CdpStudioDriver::create_playlist(self, title, visibility, &str_refs(video_ids)).await
    }

    async fn list_playlist_items(
        &self,
        playlist_id: &str,
        page_token: Option<String>,
    ) -> CoreResult<PlaylistItemsPage> {
        CdpStudioDriver::list_playlist_items(self, playlist_id, page_token.as_deref()).await
    }

    async fn delete_playlist(&self, playlist_id: &str) -> CoreResult<()> {
        CdpStudioDriver::delete_playlist(self, playlist_id).await
    }

    async fn add_to_playlist(&self, playlist_id: &str, video_ids: &[VideoId]) -> CoreResult<()> {
        CdpStudioDriver::add_to_playlist(self, playlist_id, &str_refs(video_ids)).await
    }

    async fn remove_from_playlist(
        &self,
        playlist_id: &str,
        video_ids: &[VideoId],
    ) -> CoreResult<()> {
        CdpStudioDriver::remove_from_playlist(self, playlist_id, &str_refs(video_ids)).await
    }
}

fn str_refs(ids: &[VideoId]) -> Vec<&str> {
    ids.iter().map(String::as_str).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_size_rounds_to_granularity() {
        let d = CdpStudioDriver::new(DEFAULT_DEBUG_URL).with_chunk_size(1_000_000);
        assert_eq!(d.chunk(), 3 * 256 * 1024);
        let d = CdpStudioDriver::new(DEFAULT_DEBUG_URL).with_chunk_size(1);
        assert_eq!(d.chunk(), 256 * 1024);
        assert_eq!(CdpStudioDriver::new(DEFAULT_DEBUG_URL).chunk(), CHUNK_SIZE);
    }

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
    fn frontend_ids_are_unique() {
        let d = CdpStudioDriver::new(DEFAULT_DEBUG_URL);
        assert_ne!(d.frontend_id(), d.frontend_id());
    }

    #[test]
    fn bridge_defines_api() {
        for f in [
            "call",
            "session",
            "uploadStart",
            "uploadQuery",
            "uploadChunk",
            "__driveyt",
        ] {
            assert!(crate::BRIDGE_JS.contains(f));
        }
    }
}
