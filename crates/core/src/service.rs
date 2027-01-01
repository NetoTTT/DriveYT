use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use crate::driver::{PlaylistInfo, StudioDriver, VideoMetadata};
use crate::error::{CoreError, CoreResult};
use crate::folders::{FolderNode, apply_counts, breadcrumb, flatten_tree, subtree_ids};
use crate::media::{MediaProbe, Mp4Probe};
use crate::models::{
    FolderId, JobId, NewUploadJob, ProfileId, Timestamp, UploadJob, UploadState, Video, VideoId,
    Visibility, WatchId,
};
use crate::queue::{Clock, LocalFs, QueueConfig, RealFs, SystemClock, UploadQueue};
use crate::rate_limit::{ActionClass, RateLimiter};
use crate::settings::{ConnectionStatus, Settings};
use crate::store::{Store, VideoQuery, VideoSort};
use crate::thumbnails::{ThumbnailCache, load_thumbnail};

mod bulk;
#[cfg(test)]
mod identity_tests;
mod persist;
mod watch;
pub use bulk::{BulkEdit, BulkItemResult, BulkReport};
pub use persist::{INDEX_DEBOUNCE_SECS, PERSIST_RETRY_SECS, PersistStatus};
pub use watch::{
    WatchCounts, WatchDirEntry, WatchDirView, WatchFileRow, WatchFileStatus, batch_days,
    watch_dir_view, watch_scan_interval,
};

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "mkv", "avi", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "3gp", "ts", "mts",
    "m2ts", "ogv",
];

pub const DEFAULT_PAGE_SIZE: u32 = 50;
pub const MARKER_FETCHES_PER_REFRESH: usize = 25;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceEvent {
    VideosChanged,
    FoldersChanged,
    QueueChanged,
    ConnectionChanged(ConnectionStatus),
    BulkProgress {
        done: usize,
        total: usize,
    },
    Error(String),
    WatchScanned(WatchId),
    /// Background folder persistence progress or failure, for the status bar.
    PersistStatus(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoFilter {
    pub search: Option<String>,
    pub visibility: Option<Visibility>,
    pub folder_id: Option<FolderId>,
    /// Only videos that belong to no folder; ignored when `folder_id` is set.
    pub unfiled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoListRequest {
    pub filter: VideoFilter,
    pub sort: VideoSort,
    pub page: u32,
    pub page_size: u32,
}

impl Default for VideoListRequest {
    fn default() -> Self {
        Self {
            filter: VideoFilter::default(),
            sort: VideoSort::default(),
            page: 0,
            page_size: DEFAULT_PAGE_SIZE,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoRow {
    pub id: VideoId,
    pub title: String,
    pub description: String,
    pub visibility: Visibility,
    pub duration_text: String,
    pub thumbnail_url: Option<String>,
    pub thumbnail_path: Option<PathBuf>,
    pub status: Option<String>,
    pub view_count: Option<u64>,
    pub published_at: Option<Timestamp>,
    pub folder_ids: Vec<FolderId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VideoListPage {
    pub rows: Vec<VideoRow>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
    pub page_count: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnqueueOptions {
    pub folder_id: Option<FolderId>,
    pub visibility: Visibility,
    pub made_for_kids: bool,
    pub description: String,
    pub delete_local_after: bool,
    pub recursive: bool,
    pub title_from_filename: bool,
}

/// Fields left as `None` are unchanged; `folder_id: Some(None)` clears the target folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobEdit {
    pub title: Option<String>,
    pub description: Option<String>,
    pub visibility: Option<Visibility>,
    pub made_for_kids: Option<bool>,
    pub folder_id: Option<Option<FolderId>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistLink {
    Existing(String),
    New {
        title: String,
        visibility: Visibility,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MirrorReport {
    pub added: usize,
    pub removed: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnqueueReport {
    pub added: Vec<JobId>,
    pub skipped: Vec<(String, String)>,
    /// Added anyway: (path, video id) of a channel video without a DriveYT marker that has
    /// the same title and duration.
    pub possible_duplicates: Vec<(String, VideoId)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct JobRow {
    pub id: JobId,
    pub path: String,
    pub title: String,
    pub state: UploadState,
    pub progress: f32,
    pub video_id: Option<VideoId>,
    pub error: Option<String>,
    pub attempts: u32,
    pub delete_local_after: bool,
    pub local_deleted: bool,
    pub can_retry: bool,
    pub can_cancel: bool,
    pub can_edit: bool,
    pub description: String,
    pub visibility: Visibility,
    pub made_for_kids: bool,
    pub folder_id: Option<FolderId>,
    pub file_size: Option<u64>,
    pub uploaded_bytes: u64,
    /// Same content as an existing video: linked to `video_id` instead of uploaded.
    pub linked: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueueSnapshot {
    pub jobs: Vec<JobRow>,
    pub active: usize,
    pub finished: usize,
    pub failed: usize,
    pub blocked: usize,
    pub paused: bool,
    pub pause_reason: Option<String>,
    pub consecutive_failures: u32,
    pub upload_limit: Option<UploadLimit>,
}

/// Uploads are held by a daily limit until `resume_at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadLimit {
    pub resume_at: Timestamp,
    /// True when YouTube reported the limit, false for the local daily cap.
    pub reported_by_youtube: bool,
}

pub fn format_duration(secs: Option<u64>) -> String {
    match secs {
        None => String::new(),
        Some(s) if s >= 3600 => format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60),
        Some(s) => format!("{}:{:02}", s / 60, s % 60),
    }
}

fn is_video_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| VIDEO_EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

fn title_from_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled")
        .chars()
        .take(100)
        .collect()
}

fn collect_files(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> CoreResult<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| CoreError::Io(format!("{}: {e}", dir.display())))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if recursive {
                collect_files(&p, recursive, out)?;
            }
        } else if is_video_file(&p) {
            out.push(p);
        }
    }
    Ok(())
}

fn job_row(j: &UploadJob) -> JobRow {
    JobRow {
        id: j.id,
        path: j.path.clone(),
        title: j.title.clone(),
        state: j.state,
        progress: j.progress(),
        video_id: j.video_id.clone(),
        error: j.error.clone(),
        attempts: j.attempts,
        delete_local_after: j.delete_local_after,
        local_deleted: j.local_deleted,
        can_retry: matches!(
            j.state,
            UploadState::Failed | UploadState::BlockedAuth | UploadState::BlockedLimit
        ),
        can_cancel: !j.is_finished() && j.video_id.is_none(),
        can_edit: job_editable(j),
        description: j.description.clone(),
        visibility: j.visibility,
        made_for_kids: j.made_for_kids,
        folder_id: j.folder_id,
        file_size: j.file_size,
        uploaded_bytes: j.upload_offset,
        linked: j.linked,
    }
}

fn job_editable(j: &UploadJob) -> bool {
    j.video_id.is_none() && (j.state == UploadState::Queued || j.state.is_blocked())
}

fn validate_title_description(title: &str, description: &str) -> CoreResult<()> {
    if title.trim().is_empty() {
        return Err(CoreError::Invalid("title is required".into()));
    }
    if title.chars().count() > 100 {
        return Err(CoreError::Invalid("title exceeds 100 characters".into()));
    }
    if description.chars().count() > 5000 {
        return Err(CoreError::Invalid(
            "description exceeds 5000 characters".into(),
        ));
    }
    Ok(())
}

/// Builds a readable title from a file name: drops the extension, turns `_`, `.` and
/// runs of `-` into spaces and collapses whitespace.
pub fn title_from_filename(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let replaced: String = stem
        .chars()
        .map(|c| if matches!(c, '_' | '.' | '-') { ' ' } else { c })
        .collect();
    let title: String = replaced
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(100)
        .collect();
    if title.is_empty() {
        title_from_path(path)
    } else {
        title
    }
}

pub struct AppService {
    profile: ProfileId,
    store: Arc<Mutex<Store>>,
    driver: Arc<dyn StudioDriver>,
    fs: Arc<dyn LocalFs>,
    clock: Arc<dyn Clock>,
    queue: UploadQueue,
    limiter: Arc<RateLimiter>,
    subscribers: Mutex<Vec<Sender<ServiceEvent>>>,
    synced: AtomicBool,
    thumbnails: Option<Arc<ThumbnailCache>>,
    settings_store: Arc<Mutex<Store>>,
    connection: Mutex<ConnectionPoll>,
    probe: Arc<dyn MediaProbe>,
    watch_rt: Mutex<watch::WatchRuntime>,
    persist: Mutex<persist::PersistRt>,
    index_synced: AtomicBool,
}

pub const CONNECTION_CHECK_INTERVAL_SECS: i64 = 30;

#[derive(Default)]
struct ConnectionPoll {
    last_check: Option<Timestamp>,
    last_status: Option<ConnectionStatus>,
}

impl AppService {
    /// Uses the first profile in the store, creating a default one if none exists.
    pub fn new(driver: Arc<dyn StudioDriver>, store: Store) -> CoreResult<Self> {
        Self::with_config(driver, store, QueueConfig::default())
    }

    pub fn with_config(
        driver: Arc<dyn StudioDriver>,
        store: Store,
        config: QueueConfig,
    ) -> CoreResult<Self> {
        let profile = match store.list_profiles()?.into_iter().next() {
            Some(p) => p.id,
            None => store.create_profile("default", None)?.id,
        };
        Ok(Self::with_parts(
            profile,
            Arc::new(Mutex::new(store)),
            driver,
            Arc::new(RealFs),
            Arc::new(SystemClock),
            config,
        ))
    }

    pub fn with_parts(
        profile: ProfileId,
        store: Arc<Mutex<Store>>,
        driver: Arc<dyn StudioDriver>,
        fs: Arc<dyn LocalFs>,
        clock: Arc<dyn Clock>,
        config: QueueConfig,
    ) -> Self {
        let limiter = Arc::new(RateLimiter::new(config.rate_limits.clone()));
        let queue = UploadQueue::new(
            profile,
            store.clone(),
            driver.clone(),
            fs.clone(),
            clock.clone(),
            config,
        )
        .with_limiter(limiter.clone());
        let _ = queue.restore_limits();
        Self {
            profile,
            settings_store: store.clone(),
            store,
            driver,
            fs,
            clock,
            queue,
            limiter,
            subscribers: Mutex::default(),
            synced: AtomicBool::new(false),
            thumbnails: None,
            connection: Mutex::default(),
            probe: Arc::new(Mp4Probe),
            watch_rt: Mutex::default(),
            persist: Mutex::default(),
            index_synced: AtomicBool::new(false),
        }
    }

    pub fn with_media_probe(mut self, probe: Arc<dyn MediaProbe>) -> Self {
        self.probe = probe;
        self
    }

    /// Keeps settings in a separate store (e.g. on disk while the data store is in memory).
    pub fn with_settings_store(mut self, store: Arc<Mutex<Store>>) -> Self {
        self.settings_store = store;
        self
    }

    // Settings and connection

    pub fn settings(&self) -> CoreResult<Settings> {
        self.settings_store
            .lock()
            .map_err(|_| CoreError::Invalid("store poisoned".into()))?
            .load_settings()
    }

    /// Persists settings and applies queue settings live. Returns true when the
    /// change needs a restart (backend mode or debug URL).
    pub fn save_settings(&self, s: &Settings) -> CoreResult<bool> {
        let old = self.settings()?;
        self.settings_store
            .lock()
            .map_err(|_| CoreError::Invalid("store poisoned".into()))?
            .save_settings(s)?;
        let mut config = self.queue.config();
        s.apply_to(&mut config);
        self.update_config(config);
        Ok(old.backend != s.backend || old.debug_url.trim() != s.debug_url.trim())
    }

    /// Applies queue config (concurrency, deletion, verification, chunk size) without restart.
    pub fn update_config(&self, config: QueueConfig) {
        self.queue.update_config(config);
        self.emit(ServiceEvent::QueueChanged);
    }

    pub async fn connection_status(&self) -> ConnectionStatus {
        let st = if !self.driver.is_live() {
            ConnectionStatus::Offline
        } else {
            ConnectionStatus::from_check(self.driver.check_session().await)
        };
        self.record_connection(&st);
        st
    }

    fn record_connection(&self, st: &ConnectionStatus) {
        let now = self.clock.now();
        let changed = {
            let mut c = self.connection.lock().unwrap_or_else(|e| e.into_inner());
            c.last_check = Some(now);
            let changed = c.last_status.as_ref() != Some(st);
            c.last_status = Some(st.clone());
            changed
        };
        if changed {
            self.emit(ServiceEvent::ConnectionChanged(st.clone()));
        }
    }

    /// Checks the connection if the last check is older than the interval.
    /// Emits `ConnectionChanged` when the status differs; returns the new status if checked.
    pub async fn poll_connection(&self) -> Option<ConnectionStatus> {
        let now = self.clock.now();
        {
            let c = self.connection.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(t) = c.last_check
                && now - t < CONNECTION_CHECK_INTERVAL_SECS
            {
                return None;
            }
        }
        Some(self.connection_status().await)
    }

    pub fn with_thumbnail_cache(mut self, cache: ThumbnailCache) -> Self {
        self.set_thumbnail_cache(cache);
        self
    }

    pub fn set_thumbnail_cache(&mut self, cache: ThumbnailCache) {
        self.thumbnails = Some(Arc::new(cache));
    }

    pub fn profile(&self) -> ProfileId {
        self.profile
    }

    pub fn driver(&self) -> &Arc<dyn StudioDriver> {
        &self.driver
    }

    pub fn queue(&self) -> &UploadQueue {
        &self.queue
    }

    fn with_store<T>(&self, f: impl FnOnce(&Store) -> CoreResult<T>) -> CoreResult<T> {
        let guard = self
            .store
            .lock()
            .map_err(|_| CoreError::Driver("store lock poisoned".into()))?;
        f(&guard)
    }

    // Events

    pub fn subscribe(&self) -> Receiver<ServiceEvent> {
        let (tx, rx) = channel();
        self.subscribers.lock().unwrap().push(tx);
        rx
    }

    fn emit(&self, ev: ServiceEvent) {
        self.subscribers
            .lock()
            .unwrap()
            .retain(|s| s.send(ev.clone()).is_ok());
    }

    fn acquire(&self, class: ActionClass) -> CoreResult<()> {
        self.limiter
            .try_acquire(class, self.clock.now())
            .map_err(|d| {
                CoreError::Transient(format!(
                    "rate limited ({}) until {}",
                    class.as_str(),
                    d.at()
                ))
            })
    }

    // Videos

    /// Pulls every page from Studio into the local cache and drops videos no longer on the channel.
    pub async fn refresh_videos(&self) -> CoreResult<usize> {
        let mut token = None;
        let mut seen = HashSet::new();
        let mut bare = Vec::new();
        loop {
            self.acquire(ActionClass::Read)?;
            let page = self.driver.list_videos(token.take()).await?;
            seen.extend(page.videos.iter().map(|v| v.id.clone()));
            bare.extend(
                page.videos
                    .iter()
                    .filter(|v| v.tags.is_empty() && v.description.is_empty())
                    .map(|v| v.id.clone()),
            );
            self.with_store(|s| s.upsert_videos(self.profile, &page.videos))?;
            match page.next_token {
                Some(t) if !t.is_empty() => token = Some(t),
                _ => break,
            }
        }
        self.with_store(|s| {
            for v in s.list_videos(self.profile, &VideoQuery::default())? {
                if !seen.contains(&v.id) {
                    s.delete_video(self.profile, &v.id)?;
                }
            }
            Ok(())
        })?;
        self.fill_missing_markers(&bare).await;
        if let Err(e) = self.sync_folders_from_channel().await {
            self.emit(ServiceEvent::PersistStatus(format!(
                "Could not read folders from the channel: {e}"
            )));
        }
        self.synced.store(true, Ordering::SeqCst);
        self.emit(ServiceEvent::VideosChanged);
        Ok(seen.len())
    }

    /// Serves from the cache, syncing from Studio on first use.
    /// Fetches full details for listed videos that came without tags or description and
    /// have no known content id, a few per refresh, within the read rate limit.
    async fn fill_missing_markers(&self, ids: &[VideoId]) {
        let missing: Vec<VideoId> = self
            .with_store(|s| {
                Ok(ids
                    .iter()
                    .filter(|id| {
                        s.get_video(self.profile, id)
                            .is_ok_and(|v| v.content_id.is_none())
                    })
                    .take(MARKER_FETCHES_PER_REFRESH)
                    .cloned()
                    .collect())
            })
            .unwrap_or_default();
        for id in missing {
            if self.acquire(ActionClass::Read).is_err() {
                break;
            }
            let Ok(full) = self.driver.get_video(&id).await else {
                continue;
            };
            let Some(cid) = crate::identity::parse_marker(&full.tags, &full.description) else {
                continue;
            };
            let _ = self.with_store(|s| {
                let mut v = s.get_video(self.profile, &id)?;
                v.content_id = Some(cid);
                if v.description.is_empty() {
                    v.description = full.description;
                }
                if v.tags.is_empty() {
                    v.tags = full.tags;
                }
                s.upsert_videos(self.profile, &[v])
            });
        }
    }

    pub async fn list_videos(&self, req: &VideoListRequest) -> CoreResult<VideoListPage> {
        if !self.synced.load(Ordering::SeqCst) {
            self.refresh_videos().await?;
        }
        self.cached_videos(req)
    }

    pub fn cached_videos(&self, req: &VideoListRequest) -> CoreResult<VideoListPage> {
        let page_size = if req.page_size == 0 {
            DEFAULT_PAGE_SIZE
        } else {
            req.page_size
        };
        let mut q = VideoQuery {
            search: req.filter.search.clone().filter(|s| !s.trim().is_empty()),
            visibility: req.filter.visibility,
            folder_id: req.filter.folder_id,
            unfiled: req.filter.unfiled && req.filter.folder_id.is_none(),
            sort: req.sort,
            limit: page_size,
            offset: 0,
        };
        self.with_store(|s| {
            let total = s.count_videos(self.profile, &q)?;
            let page_count = total.div_ceil(page_size as u64).max(1) as u32;
            let page = req.page.min(page_count - 1);
            q.offset = page * page_size;
            let rows = s
                .list_videos(self.profile, &q)?
                .into_iter()
                .map(|v| {
                    let folder_ids = s.folders_of_video(self.profile, &v.id)?;
                    Ok(VideoRow {
                        thumbnail_path: self.thumbnail_path(&v.id),
                        duration_text: format_duration(v.duration_secs),
                        description: crate::identity::strip_marker(&v.description),
                        id: v.id,
                        title: v.title,
                        visibility: v.visibility,
                        thumbnail_url: v.thumbnail_url,
                        status: v.status,
                        view_count: v.view_count,
                        published_at: v.published_at,
                        folder_ids,
                    })
                })
                .collect::<CoreResult<Vec<_>>>()?;
            Ok(VideoListPage {
                rows,
                total,
                page,
                page_size,
                page_count,
            })
        })
    }

    /// Keeps only ids still present in the local cache, preserving order.
    pub fn retain_cached_ids<I, S>(&self, ids: I) -> CoreResult<Vec<VideoId>>
    where
        I: IntoIterator<Item = S>,
        S: Into<VideoId>,
    {
        let known: HashSet<VideoId> = self.with_store(|s| {
            Ok(s.list_videos(self.profile, &VideoQuery::default())?
                .into_iter()
                .map(|v| v.id)
                .collect())
        })?;
        Ok(ids
            .into_iter()
            .map(Into::into)
            .filter(|id| known.contains(id))
            .collect())
    }

    /// Cached video with the marker line hidden from the description.
    pub fn video(&self, id: &str) -> CoreResult<Video> {
        let mut v = self.with_store(|s| s.get_video(self.profile, id))?;
        v.description = crate::identity::strip_marker(&v.description);
        Ok(v)
    }

    pub async fn edit_metadata(&self, id: &str, mut meta: VideoMetadata) -> CoreResult<()> {
        validate_title_description(&meta.title, &meta.description)?;
        self.keep_marker(id, &mut meta);
        validate_title_description(&meta.title, &meta.description)?;
        self.acquire(ActionClass::Write)?;
        let id = id.to_string();
        self.driver.set_metadata(&id, &meta).await?;
        self.with_store(|s| {
            let mut v = s.get_video(self.profile, &id).unwrap_or_else(|_| Video {
                id: id.clone(),
                ..Default::default()
            });
            v.title = meta.title.clone();
            v.description = meta.description.clone();
            v.visibility = meta.visibility;
            if meta.made_for_kids.is_some() {
                v.made_for_kids = meta.made_for_kids;
            }
            if let Some(t) = &meta.tags {
                v.tags = t.clone();
            }
            s.upsert_videos(self.profile, &[v])
        })?;
        self.emit(ServiceEvent::VideosChanged);
        Ok(())
    }

    // Thumbnails

    pub fn thumbnail_path(&self, id: &str) -> Option<PathBuf> {
        self.thumbnails.as_ref()?.cached(id)
    }

    /// Returns the local thumbnail file, downloading it into the cache if needed.
    pub async fn fetch_thumbnail(&self, id: &str) -> CoreResult<Option<PathBuf>> {
        let Some(cache) = self.thumbnails.as_ref() else {
            return Ok(None);
        };
        if let Some(p) = cache.cached(id) {
            return Ok(Some(p));
        }
        let url = self.with_store(|s| {
            Ok(s.get_video(self.profile, id)
                .ok()
                .and_then(|v| v.thumbnail_url))
        })?;
        match url.filter(|u| !u.is_empty()) {
            Some(u) => cache.get_or_fetch(id, &u).await.map(Some),
            None => Ok(None),
        }
    }

    /// Fetches missing thumbnails for `ids`; returns how many are now cached. Failures are skipped.
    pub async fn fetch_thumbnails(&self, ids: &[VideoId]) -> usize {
        self.fetch_thumbnails_with(ids, |_| {}).await
    }

    /// Fetches up to 6 thumbnails at a time and reports each one as soon as it is cached.
    pub async fn fetch_thumbnails_with(&self, ids: &[VideoId], on_ready: impl Fn(&str)) -> usize {
        use futures::StreamExt;
        let mut results = futures::stream::iter(ids.to_vec())
            .map(|id| async move {
                let ok = matches!(self.fetch_thumbnail(&id).await, Ok(Some(_)));
                (id, ok)
            })
            .buffer_unordered(6);
        let mut n = 0;
        while let Some((id, ok)) = results.next().await {
            if ok {
                n += 1;
                on_ready(&id);
            }
        }
        n
    }

    pub async fn set_thumbnail(&self, id: &str, path: &Path) -> CoreResult<()> {
        let image = load_thumbnail(path)?;
        self.acquire(ActionClass::Write)?;
        let id = id.to_string();
        self.driver
            .set_thumbnail(&id, &path.to_string_lossy())
            .await?;
        if let Some(cache) = &self.thumbnails {
            cache.store(&id, &image.bytes)?;
        }
        self.emit(ServiceEvent::VideosChanged);
        Ok(())
    }

    // Folders

    pub fn folder_tree(&self) -> CoreResult<Vec<FolderNode>> {
        self.with_store(|s| {
            let mut nodes = flatten_tree(&s.list_folders(self.profile)?);
            apply_counts(&mut nodes, &s.folder_memberships(self.profile)?);
            Ok(nodes)
        })
    }

    /// Videos in the cache that belong to no folder.
    pub fn unfiled_count(&self) -> CoreResult<u64> {
        let q = VideoQuery {
            unfiled: true,
            ..Default::default()
        };
        self.with_store(|s| s.count_videos(self.profile, &q))
    }

    /// Root-first (id, name) path to `id`.
    pub fn folder_breadcrumb(&self, id: FolderId) -> CoreResult<Vec<(FolderId, String)>> {
        self.with_store(|s| {
            self.own_folder(s, id)?;
            Ok(breadcrumb(&s.list_folders(self.profile)?, id))
        })
    }

    fn own_folder(&self, s: &Store, id: FolderId) -> CoreResult<()> {
        if s.list_folders(self.profile)?.iter().any(|f| f.id == id) {
            Ok(())
        } else {
            Err(CoreError::NotFound(format!("folder {id}")))
        }
    }

    fn tree_changed<T>(&self, r: CoreResult<T>) -> CoreResult<T> {
        if r.is_ok() {
            self.index_changed();
        }
        self.folders_changed(r)
    }

    fn folders_changed<T>(&self, r: CoreResult<T>) -> CoreResult<T> {
        if r.is_ok() {
            self.emit(ServiceEvent::FoldersChanged);
        }
        r
    }

    pub fn create_folder(&self, parent: Option<FolderId>, name: &str) -> CoreResult<FolderId> {
        let r = self.with_store(|s| Ok(s.create_folder(self.profile, parent, name)?.id));
        self.tree_changed(r)
    }

    /// Deletes a folder subtree; with `delete_playlists`, also deletes every linked playlist in it.
    pub async fn delete_folder_with_playlists(
        &self,
        id: FolderId,
        delete_playlists: bool,
    ) -> CoreResult<usize> {
        let playlists: Vec<String> = self.with_store(|s| {
            let all = s.list_folders(self.profile)?;
            if !all.iter().any(|f| f.id == id) {
                return Err(CoreError::NotFound(format!("folder {id}")));
            }
            let sub: HashSet<FolderId> = subtree_ids(&all, id).into_iter().collect();
            let mut ids: Vec<String> = all
                .into_iter()
                .filter(|f| sub.contains(&f.id))
                .filter_map(|f| f.playlist_id)
                .collect();
            ids.sort();
            ids.dedup();
            Ok(ids)
        })?;
        if delete_playlists {
            for pl in &playlists {
                self.acquire(ActionClass::Delete)?;
                match self.driver.delete_playlist(pl).await {
                    Ok(()) | Err(CoreError::NotFound(_)) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        self.delete_folder(id)
    }

    pub fn rename_folder(&self, id: FolderId, name: &str) -> CoreResult<()> {
        let r = self.with_store(|s| {
            self.own_folder(s, id)?;
            s.rename_folder(id, name)
        });
        self.tree_changed(r)
    }

    pub fn move_folder(&self, id: FolderId, new_parent: Option<FolderId>) -> CoreResult<()> {
        let r = self.with_store(|s| {
            self.own_folder(s, id)?;
            s.move_folder(id, new_parent)
        });
        self.tree_changed(r)
    }

    /// Removes the folder and its subfolders; videos stay on the channel.
    pub fn delete_folder(&self, id: FolderId) -> CoreResult<usize> {
        let r = self.with_store(|s| {
            let all = s.list_folders(self.profile)?;
            if !all.iter().any(|f| f.id == id) {
                return Err(CoreError::NotFound(format!("folder {id}")));
            }
            let sub = subtree_ids(&all, id);
            let mut videos = Vec::new();
            for f in &sub {
                videos.extend(s.folder_video_ids(*f)?);
            }
            videos.sort();
            videos.dedup();
            s.delete_folder(id)?;
            Ok((sub.len(), videos))
        });
        let (n, videos) = self.tree_changed(r)?;
        self.memberships_changed(&videos);
        Ok(n)
    }

    pub fn set_folder_auto_delete(&self, id: FolderId, value: Option<bool>) -> CoreResult<()> {
        let r = self.with_store(|s| {
            self.own_folder(s, id)?;
            s.set_folder_auto_delete(id, value)
        });
        self.folders_changed(r)
    }

    pub async fn add_videos_to_folder(
        &self,
        folder: FolderId,
        videos: &[VideoId],
    ) -> CoreResult<()> {
        let r = self.with_store(|s| {
            self.own_folder(s, folder)?;
            videos.iter().try_for_each(|v| s.add_to_folder(folder, v))
        });
        self.folders_changed(r)?;
        self.memberships_changed(videos);
        self.mirror_folders(&[folder]).await
    }

    pub async fn remove_videos_from_folder(
        &self,
        folder: FolderId,
        videos: &[VideoId],
    ) -> CoreResult<()> {
        let r = self.with_store(|s| {
            self.own_folder(s, folder)?;
            videos
                .iter()
                .try_for_each(|v| s.remove_from_folder(folder, v))
        });
        self.folders_changed(r)?;
        self.memberships_changed(videos);
        self.mirror_folders(&[folder]).await
    }

    /// Moves videos into `to`, removing them from `from` (or from every folder when `from` is `None`).
    pub async fn move_videos(
        &self,
        videos: &[VideoId],
        from: Option<FolderId>,
        to: FolderId,
    ) -> CoreResult<()> {
        let r = self.with_store(|s| {
            self.own_folder(s, to)?;
            if let Some(f) = from {
                self.own_folder(s, f)?;
            }
            let mut touched = vec![to];
            for v in videos {
                let sources = match from {
                    Some(f) => vec![f],
                    None => s.folders_of_video(self.profile, v)?,
                };
                for f in sources.into_iter().filter(|f| *f != to) {
                    s.remove_from_folder(f, v)?;
                    touched.push(f);
                }
                s.add_to_folder(to, v)?;
            }
            Ok(touched)
        });
        let touched = self.folders_changed(r)?;
        self.memberships_changed(videos);
        self.mirror_folders(&touched).await
    }

    // Playlist mirroring

    pub async fn list_playlists(&self) -> CoreResult<Vec<PlaylistInfo>> {
        let mut token = None;
        let mut out = Vec::new();
        loop {
            self.acquire(ActionClass::Read)?;
            let page = self.driver.list_playlists(token.take()).await?;
            out.extend(page.playlists);
            match page.next_token {
                Some(t) if !t.is_empty() => token = Some(t),
                _ => break,
            }
        }
        Ok(out)
    }

    /// Reads every video id currently in a playlist.
    pub async fn playlist_items(&self, playlist_id: &str) -> CoreResult<Vec<VideoId>> {
        let mut token = None;
        let mut out = Vec::new();
        loop {
            self.acquire(ActionClass::Read)?;
            let page = self
                .driver
                .list_playlist_items(playlist_id, token.take())
                .await?;
            out.extend(page.video_ids);
            match page.next_token {
                Some(t) if !t.is_empty() => token = Some(t),
                _ => break,
            }
        }
        Ok(out)
    }

    /// Links a folder to a playlist and pushes the folder's videos to it.
    pub async fn link_folder_playlist(
        &self,
        folder: FolderId,
        link: PlaylistLink,
    ) -> CoreResult<String> {
        let videos = self.with_store(|s| {
            self.own_folder(s, folder)?;
            s.folder_video_ids(folder)
        })?;
        let playlist = match link {
            PlaylistLink::Existing(id) => {
                let id = id.trim().to_string();
                if id.is_empty() {
                    return Err(CoreError::Invalid("playlist id is required".into()));
                }
                let current: HashSet<VideoId> =
                    self.playlist_items(&id).await?.into_iter().collect();
                self.with_store(|s| {
                    s.clear_mirrored(folder)?;
                    s.set_folder_playlist(folder, Some(&id))?;
                    videos
                        .iter()
                        .filter(|v| current.contains(*v))
                        .try_for_each(|v| s.set_mirrored(folder, v, true))
                })?;
                id
            }
            PlaylistLink::New { title, visibility } => {
                let title = title.trim().to_string();
                if title.is_empty() || title.chars().count() > 150 {
                    return Err(CoreError::Invalid(
                        "playlist title must be 1-150 chars".into(),
                    ));
                }
                self.acquire(ActionClass::Write)?;
                let id = self
                    .driver
                    .create_playlist(&title, visibility, &videos)
                    .await?;
                self.with_store(|s| {
                    s.clear_mirrored(folder)?;
                    s.set_folder_playlist(folder, Some(&id))?;
                    videos
                        .iter()
                        .try_for_each(|v| s.set_mirrored(folder, v, true))
                })?;
                id
            }
        };
        self.emit(ServiceEvent::FoldersChanged);
        self.resync_folder_playlist(folder).await?;
        Ok(playlist)
    }

    /// Stops mirroring; the playlist itself is left untouched on the channel.
    pub fn unlink_folder_playlist(&self, folder: FolderId) -> CoreResult<()> {
        let r = self.with_store(|s| {
            self.own_folder(s, folder)?;
            s.clear_mirrored(folder)?;
            s.set_folder_playlist(folder, None)
        });
        self.folders_changed(r)
    }

    /// Brings the linked playlist in line with the folder's contents.
    pub async fn resync_folder_playlist(&self, folder: FolderId) -> CoreResult<MirrorReport> {
        let (playlist, wanted, mirrored) = self.with_store(|s| {
            self.own_folder(s, folder)?;
            let f = s.get_folder(folder)?;
            let wanted: HashSet<VideoId> = s.folder_video_ids(folder)?.into_iter().collect();
            let mirrored: HashSet<VideoId> = s.mirrored_video_ids(folder)?.into_iter().collect();
            Ok((f.playlist_id, wanted, mirrored))
        })?;
        let Some(playlist) = playlist else {
            return Ok(MirrorReport::default());
        };
        let current: HashSet<VideoId> = self.playlist_items(&playlist).await?.into_iter().collect();
        self.with_store(|s| {
            mirrored
                .iter()
                .filter(|v| !current.contains(*v))
                .try_for_each(|v| s.set_mirrored(folder, v, false))?;
            wanted
                .iter()
                .filter(|v| current.contains(*v) && !mirrored.contains(*v))
                .try_for_each(|v| s.set_mirrored(folder, v, true))
        })?;
        let mut to_add: Vec<VideoId> = wanted.difference(&current).cloned().collect();
        let mut to_remove: Vec<VideoId> = mirrored
            .iter()
            .filter(|v| current.contains(*v) && !wanted.contains(*v))
            .cloned()
            .collect();
        to_add.sort();
        to_remove.sort();
        if !to_remove.is_empty() {
            self.acquire(ActionClass::Write)?;
            self.driver
                .remove_from_playlist(&playlist, &to_remove)
                .await?;
            self.with_store(|s| {
                to_remove
                    .iter()
                    .try_for_each(|v| s.set_mirrored(folder, v, false))
            })?;
        }
        if !to_add.is_empty() {
            self.acquire(ActionClass::Write)?;
            self.driver.add_to_playlist(&playlist, &to_add).await?;
            self.with_store(|s| {
                to_add
                    .iter()
                    .try_for_each(|v| s.set_mirrored(folder, v, true))
            })?;
        }
        Ok(MirrorReport {
            added: to_add.len(),
            removed: to_remove.len(),
        })
    }

    /// Resyncs every linked folder; returns the combined report.
    pub async fn resync_all_playlists(&self) -> CoreResult<MirrorReport> {
        let linked: Vec<FolderId> = self.with_store(|s| {
            Ok(s.list_folders(self.profile)?
                .into_iter()
                .filter(|f| f.playlist_id.is_some())
                .map(|f| f.id)
                .collect())
        })?;
        let mut total = MirrorReport::default();
        for f in linked {
            let r = self.resync_folder_playlist(f).await?;
            total.added += r.added;
            total.removed += r.removed;
        }
        Ok(total)
    }

    async fn mirror_folders(&self, folders: &[FolderId]) -> CoreResult<()> {
        let mut seen = HashSet::new();
        for f in folders {
            if seen.insert(*f) {
                self.resync_folder_playlist(*f).await.map_err(|e| {
                    CoreError::Transient(format!("playlist mirror failed (resync later): {e}"))
                })?;
            }
        }
        Ok(())
    }

    // Channel deletion

    /// Permanently deletes videos from the channel. Requires `confirmed`.
    pub async fn delete_videos(&self, ids: &[VideoId], confirmed: bool) -> CoreResult<usize> {
        if !confirmed {
            return Err(CoreError::Invalid(
                "channel deletion requires confirmation".into(),
            ));
        }
        let mut deleted = 0;
        let mut result = Ok(());
        for id in ids {
            if let Err(e) = self.acquire(ActionClass::Delete) {
                result = Err(e);
                break;
            }
            match self.driver.delete_video(id).await {
                Ok(()) | Err(CoreError::NotFound(_)) => {}
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
            self.with_store(|s| match s.delete_video(self.profile, id) {
                Ok(()) | Err(CoreError::NotFound(_)) => Ok(()),
                Err(e) => Err(e),
            })?;
            deleted += 1;
        }
        if deleted > 0 {
            self.emit(ServiceEvent::VideosChanged);
            self.emit(ServiceEvent::FoldersChanged);
        }
        result.map(|_| deleted)
    }

    // Upload queue

    /// Accepts files and directories; directories contribute their video files.
    pub fn enqueue(&self, paths: &[PathBuf], opts: &EnqueueOptions) -> CoreResult<EnqueueReport> {
        if let Some(f) = opts.folder_id {
            self.with_store(|s| self.own_folder(s, f))?;
        }
        let mut report = EnqueueReport::default();
        let mut files = Vec::new();
        for p in paths {
            if p.is_dir() {
                collect_files(p, opts.recursive, &mut files)?;
            } else {
                files.push(p.clone());
            }
        }
        let mut active: HashSet<String> = self.with_store(|s| {
            Ok(s.list_jobs(self.profile, None)?
                .into_iter()
                .filter(|j| !j.is_finished())
                .map(|j| j.path)
                .collect())
        })?;
        for file in files {
            let path = file.to_string_lossy().into_owned();
            if !is_video_file(&file) {
                report.skipped.push((path, "not a video file".into()));
                continue;
            }
            if active.contains(&path) {
                report.skipped.push((path, "already queued".into()));
                continue;
            }
            if let Err(e) = self.fs.file_size(&path) {
                report.skipped.push((path, e.to_string()));
                continue;
            }
            let job = self.with_store(|s| self.create_upload_job(s, &file, opts))?;
            if let Some(v) = self.possible_duplicate(&job)? {
                report.possible_duplicates.push((path.clone(), v));
            }
            active.insert(path);
            report.added.push(job.id);
        }
        if !report.added.is_empty() {
            self.emit(ServiceEvent::QueueChanged);
        }
        Ok(report)
    }

    /// A cached video without a marker with the same title and duration (within 1 s).
    fn possible_duplicate(&self, job: &UploadJob) -> CoreResult<Option<VideoId>> {
        let Some(local) = job.local_duration_secs else {
            return Ok(None);
        };
        let title = job.title.trim().to_lowercase();
        self.with_store(|s| {
            Ok(s.list_videos(self.profile, &VideoQuery::default())?
                .into_iter()
                .find(|v| {
                    v.content_id.is_none()
                        && v.title.trim().to_lowercase() == title
                        && v.duration_secs
                            .is_some_and(|d| (d as f64 - local).abs() <= 1.0)
                })
                .map(|v| v.id))
        })
    }

    fn create_upload_job(
        &self,
        s: &Store,
        file: &Path,
        opts: &EnqueueOptions,
    ) -> CoreResult<UploadJob> {
        let path = file.to_string_lossy().into_owned();
        s.create_job(&NewUploadJob {
            profile_id: self.profile,
            title: if opts.title_from_filename {
                title_from_filename(file)
            } else {
                title_from_path(file)
            },
            description: opts.description.clone(),
            visibility: opts.visibility,
            made_for_kids: opts.made_for_kids,
            folder_id: opts.folder_id,
            delete_local_after: opts.delete_local_after,
            local_duration_secs: self.probe.duration_secs(&path),
            path,
        })
    }

    pub fn job(&self, id: JobId) -> CoreResult<JobRow> {
        self.with_store(|s| self.own_job(s, id))
            .map(|j| job_row(&j))
    }

    fn own_job(&self, s: &Store, id: JobId) -> CoreResult<UploadJob> {
        let j = s.get_job(id)?;
        if j.profile_id != self.profile {
            return Err(CoreError::NotFound(format!("job {id}")));
        }
        Ok(j)
    }

    /// Edits upload metadata of a job that has not created its video yet.
    pub fn edit_job(&self, id: JobId, edit: JobEdit) -> CoreResult<JobRow> {
        let job = self.with_store(|s| {
            let mut j = self.own_job(s, id)?;
            if !job_editable(&j) {
                return Err(CoreError::Invalid(format!(
                    "job {id} can no longer be edited ({})",
                    if j.video_id.is_some() {
                        "video already exists"
                    } else {
                        j.state.as_str()
                    }
                )));
            }
            if let Some(Some(f)) = edit.folder_id {
                self.own_folder(s, f)?;
            }
            if let Some(t) = edit.title {
                j.title = t.trim().to_string();
            }
            if let Some(d) = edit.description {
                j.description = d;
            }
            if let Some(v) = edit.visibility {
                j.visibility = v;
            }
            if let Some(k) = edit.made_for_kids {
                j.made_for_kids = k;
            }
            if let Some(f) = edit.folder_id {
                j.folder_id = f;
            }
            validate_title_description(&j.title, &j.description)?;
            s.update_job(&j)
        })?;
        self.emit(ServiceEvent::QueueChanged);
        Ok(job_row(&job))
    }

    pub fn set_job_title(&self, id: JobId, title: &str) -> CoreResult<JobRow> {
        self.edit_job(
            id,
            JobEdit {
                title: Some(title.into()),
                ..Default::default()
            },
        )
    }

    pub fn set_job_description(&self, id: JobId, description: &str) -> CoreResult<JobRow> {
        self.edit_job(
            id,
            JobEdit {
                description: Some(description.into()),
                ..Default::default()
            },
        )
    }

    pub fn set_job_visibility(&self, id: JobId, visibility: Visibility) -> CoreResult<JobRow> {
        self.edit_job(
            id,
            JobEdit {
                visibility: Some(visibility),
                ..Default::default()
            },
        )
    }

    pub fn set_job_folder(&self, id: JobId, folder: Option<FolderId>) -> CoreResult<JobRow> {
        self.edit_job(
            id,
            JobEdit {
                folder_id: Some(folder),
                ..Default::default()
            },
        )
    }

    pub fn queue_snapshot(&self) -> CoreResult<QueueSnapshot> {
        let jobs = self.with_store(|s| s.list_jobs(self.profile, None))?;
        let mut snap = QueueSnapshot::default();
        for j in &jobs {
            match j.state {
                UploadState::Failed => snap.failed += 1,
                s if s.is_blocked() => snap.blocked += 1,
                _ if j.is_finished() => snap.finished += 1,
                _ => snap.active += 1,
            }
        }
        snap.jobs = jobs.iter().map(job_row).collect();
        let b = self.queue.breaker_status();
        snap.paused = b.paused;
        snap.pause_reason = b.reason;
        snap.consecutive_failures = b.consecutive_failures;
        snap.upload_limit = self.upload_limit(&jobs);
        Ok(snap)
    }

    /// The limiter counts uploads per UTC day: the local cap frees at the next UTC midnight and
    /// a YouTube-reported limit blocks until then too. Blocked jobs may carry a later retry time.
    fn upload_limit(&self, jobs: &[UploadJob]) -> Option<UploadLimit> {
        let now = self.clock.now();
        let daily = self.limiter.daily_status(now);
        let job_retry = jobs
            .iter()
            .filter(|j| j.state == UploadState::BlockedLimit && j.next_attempt_at > now)
            .map(|j| j.next_attempt_at)
            .max();
        if let Some(t) = daily.blocked_until {
            return Some(UploadLimit {
                resume_at: job_retry.map_or(t, |r| r.max(t)),
                reported_by_youtube: true,
            });
        }
        if let Some(t) = job_retry {
            return Some(UploadLimit {
                resume_at: t,
                reported_by_youtube: true,
            });
        }
        match daily.limit {
            Some(max) if daily.used >= max => Some(UploadLimit {
                resume_at: crate::rate_limit::next_day_start(now),
                reported_by_youtube: false,
            }),
            _ => None,
        }
    }

    /// Runs one queue step, files created videos into their folders and notifies subscribers.
    pub async fn run_queue_tick(&self) -> CoreResult<usize> {
        let before = self.queue_snapshot()?;
        let result = self.queue.tick().await;
        let filed = self.with_store(|s| {
            let mut n = Vec::new();
            for j in s.list_jobs(self.profile, None)? {
                if let (Some(f), Some(v)) = (j.folder_id, j.video_id.as_ref())
                    && !s.folders_of_video(self.profile, v)?.contains(&f)
                {
                    s.add_to_folder(f, v)?;
                    n.push((f, v.clone()));
                }
            }
            Ok(n)
        })?;
        if !filed.is_empty() {
            let (filed, videos): (Vec<FolderId>, Vec<VideoId>) = filed.into_iter().unzip();
            self.memberships_changed(&videos);
            self.emit(ServiceEvent::FoldersChanged);
            if let Err(e) = self.mirror_folders(&filed).await {
                self.emit(ServiceEvent::Error(e.to_string()));
            }
        }
        if self.queue_snapshot()? != before {
            self.emit(ServiceEvent::QueueChanged);
        }
        if let Err(e) = &result {
            self.emit(ServiceEvent::Error(e.to_string()));
        }
        result
    }

    pub fn next_queue_wakeup(&self) -> CoreResult<Option<Timestamp>> {
        self.queue.next_wakeup()
    }

    pub fn pause_queue(&self) -> CoreResult<()> {
        self.queue.pause("paused by user")?;
        self.emit(ServiceEvent::QueueChanged);
        Ok(())
    }

    pub fn resume_queue(&self) -> CoreResult<()> {
        self.queue.resume()?;
        self.emit(ServiceEvent::QueueChanged);
        Ok(())
    }

    pub fn retry_job(&self, id: JobId) -> CoreResult<()> {
        self.queue.retry(id)?;
        self.emit(ServiceEvent::QueueChanged);
        Ok(())
    }

    pub fn cancel_job(&self, id: JobId) -> CoreResult<()> {
        self.queue.cancel(id)?;
        self.emit(ServiceEvent::QueueChanged);
        Ok(())
    }

    pub fn unblock(&self, state: UploadState) -> CoreResult<usize> {
        let n = self.queue.unblock(state)?;
        if n > 0 {
            self.emit(ServiceEvent::QueueChanged);
        }
        Ok(n)
    }

    /// Removes finished jobs from the list.
    pub fn clear_finished(&self) -> CoreResult<usize> {
        let n = self.with_store(|s| {
            let done: Vec<_> = s
                .list_jobs(self.profile, None)?
                .into_iter()
                .filter(|j| j.is_finished())
                .collect();
            done.iter().try_for_each(|j| s.delete_job(j.id))?;
            Ok(done.len())
        })?;
        if n > 0 {
            self.emit(ServiceEvent::QueueChanged);
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{MockDriver, MockOp};
    use std::sync::atomic::AtomicI64;

    pub(super) struct TestClock(pub(super) AtomicI64);
    impl Clock for TestClock {
        fn now(&self) -> Timestamp {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn video(id: &str, title: &str, vis: Visibility, published: i64, views: u64) -> Video {
        Video {
            id: id.into(),
            title: title.into(),
            visibility: vis,
            published_at: Some(published),
            view_count: Some(views),
            duration_secs: Some(75),
            ..Default::default()
        }
    }

    pub(super) struct Env {
        pub(super) svc: AppService,
        pub(super) driver: Arc<MockDriver>,
        clock: Arc<TestClock>,
        pub(super) dir: PathBuf,
    }

    impl Env {
        pub(super) fn now(&self) -> Timestamp {
            self.clock.now()
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    pub(super) fn env_with(videos: Vec<Video>, tag: &str) -> Env {
        let mut d = MockDriver::default();
        d.videos = videos;
        env_with_driver(d, tag)
    }

    pub(super) fn env_with_driver(d: MockDriver, tag: &str) -> Env {
        let driver = Arc::new(d.with_chunk_size(1 << 20));
        let clock = Arc::new(TestClock(AtomicI64::new(1_000_000)));
        let store = Store::open_in_memory().unwrap();
        let profile = store.create_profile("p", None).unwrap().id;
        let svc = AppService::with_parts(
            profile,
            Arc::new(Mutex::new(store)),
            driver.clone(),
            Arc::new(RealFs),
            clock.clone(),
            QueueConfig::default(),
        );
        let dir = std::env::temp_dir().join(format!("driveyt-svc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Env {
            svc,
            driver,
            clock,
            dir,
        }
    }

    pub(super) fn sample() -> Vec<Video> {
        vec![
            video("a", "Alpha trip", Visibility::Public, 30, 5),
            video("b", "beta vlog", Visibility::Private, 10, 50),
            video("c", "Gamma trip", Visibility::Unlisted, 20, 1),
        ]
    }

    pub(super) fn block<F: std::future::Future>(f: F) -> F::Output {
        futures::executor::block_on(f)
    }

    #[test]
    fn list_videos_syncs_then_filters_sorts_and_paginates() {
        let env = env_with(sample(), "list");
        let rx = env.svc.subscribe();
        let all = block(env.svc.list_videos(&VideoListRequest::default())).unwrap();
        assert_eq!(all.total, 3);
        assert_eq!(
            all.rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["a", "c", "b"]
        );
        assert_eq!(all.rows[0].duration_text, "1:15");
        assert_eq!(rx.try_recv().unwrap(), ServiceEvent::VideosChanged);

        let req = VideoListRequest {
            filter: VideoFilter {
                search: Some("trip".into()),
                ..Default::default()
            },
            sort: VideoSort::TitleDesc,
            page: 0,
            page_size: 1,
        };
        let p0 = env.svc.cached_videos(&req).unwrap();
        assert_eq!(
            (p0.total, p0.page_count, p0.rows[0].id.as_str()),
            (2, 2, "c")
        );
        let p9 = env
            .svc
            .cached_videos(&VideoListRequest {
                page: 9,
                ..req.clone()
            })
            .unwrap();
        assert_eq!((p9.page, p9.rows[0].id.as_str()), (1, "a"));

        let private = VideoListRequest {
            filter: VideoFilter {
                visibility: Some(Visibility::Private),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(env.svc.cached_videos(&private).unwrap().rows[0].id, "b");
        let views = VideoListRequest {
            sort: VideoSort::ViewsDesc,
            ..Default::default()
        };
        assert_eq!(env.svc.cached_videos(&views).unwrap().rows[0].id, "b");
    }

    #[test]
    fn refresh_drops_videos_removed_from_channel() {
        let env = env_with(sample(), "refresh");
        block(env.svc.refresh_videos()).unwrap();
        let store = env.svc.store.clone();
        store
            .lock()
            .unwrap()
            .upsert_videos(
                env.svc.profile,
                &[video("gone", "x", Visibility::Public, 1, 1)],
            )
            .unwrap();
        assert_eq!(block(env.svc.refresh_videos()).unwrap(), 3);
        assert!(env.svc.video("gone").is_err());
    }

    #[test]
    fn folder_operations_and_video_moves() {
        let env = env_with(sample(), "folders");
        block(env.svc.refresh_videos()).unwrap();
        let rx = env.svc.subscribe();
        let trips = env.svc.create_folder(None, "Trips").unwrap();
        let y = env.svc.create_folder(Some(trips), "2026").unwrap();
        let other = env.svc.create_folder(None, "Archive").unwrap();
        assert!(env.svc.create_folder(None, "Trips").is_err());
        assert_eq!(rx.try_recv().unwrap(), ServiceEvent::FoldersChanged);

        env.svc.rename_folder(y, "2027").unwrap();
        assert!(env.svc.move_folder(trips, Some(y)).is_err());
        env.svc.move_folder(y, Some(other)).unwrap();
        let tree = env.svc.folder_tree().unwrap();
        let paths: Vec<_> = tree.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(paths, ["Archive", "Archive/2027", "Trips"]);

        block(
            env.svc
                .add_videos_to_folder(trips, &["a".into(), "c".into()]),
        )
        .unwrap();
        block(env.svc.add_videos_to_folder(y, &["a".into()])).unwrap();
        let in_trips = VideoListRequest {
            filter: VideoFilter {
                folder_id: Some(trips),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(env.svc.cached_videos(&in_trips).unwrap().total, 2);

        block(env.svc.move_videos(&["a".into()], None, other)).unwrap();
        let row = env
            .svc
            .cached_videos(&VideoListRequest::default())
            .unwrap()
            .rows
            .remove(0);
        assert_eq!((row.id.as_str(), row.folder_ids), ("a", vec![other]));

        block(env.svc.move_videos(&["c".into()], Some(trips), other)).unwrap();
        assert_eq!(env.svc.cached_videos(&in_trips).unwrap().total, 0);
        block(env.svc.remove_videos_from_folder(other, &["c".into()])).unwrap();

        assert_eq!(env.svc.delete_folder(other).unwrap(), 2);
        assert_eq!(env.svc.folder_tree().unwrap().len(), 1);
        assert_eq!(
            env.svc
                .cached_videos(&VideoListRequest::default())
                .unwrap()
                .total,
            3
        );
        assert!(env.svc.rename_folder(other, "x").is_err());
    }

    #[test]
    fn folder_counts_unfiled_view_and_breadcrumb() {
        let env = env_with(sample(), "counts");
        block(env.svc.refresh_videos()).unwrap();
        let trips = env.svc.create_folder(None, "Trips").unwrap();
        let y = env.svc.create_folder(Some(trips), "2026").unwrap();
        let z = env.svc.create_folder(Some(y), "June").unwrap();
        block(env.svc.add_videos_to_folder(trips, &["a".into()])).unwrap();
        block(env.svc.add_videos_to_folder(z, &["a".into(), "b".into()])).unwrap();

        let tree = env.svc.folder_tree().unwrap();
        let counts: Vec<_> = tree
            .iter()
            .map(|n| (n.name.as_str(), n.video_count, n.total_count))
            .collect();
        assert_eq!(counts, [("Trips", 1, 2), ("2026", 0, 2), ("June", 2, 2)]);

        let unfiled = VideoListRequest {
            filter: VideoFilter {
                unfiled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let page = env.svc.cached_videos(&unfiled).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.rows[0].id.as_str(), "c");
        assert_eq!(env.svc.unfiled_count().unwrap(), 1);

        let names: Vec<_> = env
            .svc
            .folder_breadcrumb(z)
            .unwrap()
            .into_iter()
            .map(|(_, n)| n)
            .collect();
        assert_eq!(names, ["Trips", "2026", "June"]);

        env.svc.move_folder(z, None).unwrap();
        assert!(env.svc.move_folder(trips, Some(y)).is_err());
        let tree = env.svc.folder_tree().unwrap();
        let trips_row = tree.iter().find(|n| n.id == trips).unwrap();
        assert_eq!((trips_row.video_count, trips_row.total_count), (1, 1));
        assert_eq!(env.svc.folder_breadcrumb(z).unwrap().len(), 1);
    }

    #[test]
    fn enqueue_probes_local_duration() {
        struct Fixed;
        impl MediaProbe for Fixed {
            fn duration_secs(&self, path: &str) -> Option<f64> {
                path.ends_with("b.mov").then_some(42.0)
            }
        }
        let mut env = env_with(vec![], "probe");
        std::fs::write(
            env.dir.join("a.mp4"),
            crate::media::fixtures::mp4(0, 1000, 7250),
        )
        .unwrap();
        std::fs::write(env.dir.join("b.mov"), vec![0u8; 4]).unwrap();
        let r = env
            .svc
            .enqueue(&[env.dir.join("a.mp4")], &EnqueueOptions::default())
            .unwrap();
        let j = env.svc.with_store(|s| s.get_job(r.added[0])).unwrap();
        assert_eq!(j.local_duration_secs, Some(7.25));

        env.svc.probe = Arc::new(Fixed);
        let svc = &env.svc;
        let r = svc
            .enqueue(&[env.dir.join("b.mov")], &EnqueueOptions::default())
            .unwrap();
        let j = svc.with_store(|s| s.get_job(r.added[0])).unwrap();
        assert_eq!(j.local_duration_secs, Some(42.0));
    }

    #[test]
    fn enqueue_files_and_folders_then_upload_into_folder() {
        let env = env_with(vec![], "enqueue");
        let sub = env.dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        for (p, bytes) in [("a.mp4", 10), ("notes.txt", 3), ("sub/b.MKV", 20)] {
            std::fs::write(env.dir.join(p), vec![0u8; bytes]).unwrap();
        }
        let folder = env.svc.create_folder(None, "Inbox").unwrap();
        let rx = env.svc.subscribe();
        let opts = EnqueueOptions {
            folder_id: Some(folder),
            recursive: false,
            ..Default::default()
        };
        let r = env
            .svc
            .enqueue(std::slice::from_ref(&env.dir), &opts)
            .unwrap();
        assert_eq!(r.added.len(), 1);
        assert_eq!(rx.try_recv().unwrap(), ServiceEvent::QueueChanged);

        let opts = EnqueueOptions {
            recursive: true,
            ..opts
        };
        let r = env
            .svc
            .enqueue(
                &[
                    env.dir.clone(),
                    env.dir.join("missing.mp4"),
                    env.dir.join("notes.txt"),
                ],
                &opts,
            )
            .unwrap();
        assert_eq!(r.added.len(), 1);
        let reasons: Vec<_> = r.skipped.iter().map(|(_, why)| why.as_str()).collect();
        assert!(reasons.contains(&"already queued"));
        assert!(reasons.contains(&"not a video file"));
        assert_eq!(r.skipped.len(), 3);

        let snap = env.svc.queue_snapshot().unwrap();
        assert_eq!(snap.active, 2);
        assert_eq!(snap.jobs[0].title, "a");
        assert!(snap.jobs[0].can_cancel);

        for _ in 0..50 {
            block(env.svc.run_queue_tick()).unwrap();
            env.clock.0.fetch_add(600, Ordering::SeqCst);
        }
        let snap = env.svc.queue_snapshot().unwrap();
        assert_eq!(snap.finished, 2, "{snap:?}");
        assert!(
            snap.jobs
                .iter()
                .all(|j| j.state == UploadState::Verified && j.progress == 1.0)
        );
        let vid = snap.jobs[0].video_id.clone().unwrap();
        assert!(
            env.svc
                .with_store(|s| s.folder_video_ids(folder))
                .unwrap()
                .contains(&vid)
        );
        assert!(rx.try_iter().any(|e| e == ServiceEvent::FoldersChanged));
        assert!(env.dir.join("a.mp4").exists());

        assert_eq!(env.svc.clear_finished().unwrap(), 2);
        assert!(env.svc.queue_snapshot().unwrap().jobs.is_empty());
    }

    #[test]
    fn title_from_filename_strips_extension_and_separators() {
        assert_eq!(
            title_from_filename(Path::new("/x/My_trip--day.2.mp4")),
            "My trip day 2"
        );
        assert_eq!(title_from_filename(Path::new("___.mkv")), "___");
    }

    #[test]
    fn queued_job_metadata_edits_reach_set_metadata_and_lock_after_upload() {
        let env = env_with(vec![], "jobedit");
        std::fs::write(env.dir.join("summer_trip.mp4"), vec![0u8; 10]).unwrap();
        let folder = env.svc.create_folder(None, "Trips").unwrap();
        let r = env
            .svc
            .enqueue(
                &[env.dir.join("summer_trip.mp4")],
                &EnqueueOptions {
                    title_from_filename: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let id = r.added[0];
        let row = env.svc.job(id).unwrap();
        assert_eq!(row.title, "summer trip");
        assert!(row.can_edit);

        let rx = env.svc.subscribe();
        let row = env
            .svc
            .edit_job(
                id,
                JobEdit {
                    title: Some("  Summer 2026 ".into()),
                    description: Some("beach day".into()),
                    made_for_kids: Some(true),
                    visibility: Some(Visibility::Unlisted),
                    folder_id: Some(Some(folder)),
                },
            )
            .unwrap();
        assert_eq!(row.title, "Summer 2026");
        assert_eq!(rx.try_recv().unwrap(), ServiceEvent::QueueChanged);
        assert!(env.svc.set_job_title(id, " ").is_err());
        assert!(env.svc.set_job_folder(id, Some(9999)).is_err());
        assert_eq!(env.svc.job(id).unwrap().title, "Summer 2026");

        for _ in 0..50 {
            block(env.svc.run_queue_tick()).unwrap();
            env.clock.0.fetch_add(600, Ordering::SeqCst);
        }
        let row = env.svc.job(id).unwrap();
        assert_eq!(row.state, UploadState::Verified);
        assert!(!row.can_edit);
        let vid = row.video_id.clone().unwrap();
        let err = env.svc.set_job_description(id, "late").unwrap_err();
        assert!(err.to_string().contains("video already exists"), "{err}");
        let v = block(env.svc.list_videos(&VideoListRequest::default())).unwrap();
        let v = v.rows.iter().find(|r| r.id == vid).unwrap();
        assert_eq!(v.title, "Summer 2026");
        assert_eq!(v.description, "beach day");
        assert_eq!(v.visibility, Visibility::Unlisted);
        assert_eq!(
            env.driver.metadata_of(&vid).unwrap().made_for_kids,
            Some(true)
        );
        assert!(
            env.svc
                .with_store(|s| s.folder_video_ids(folder))
                .unwrap()
                .contains(&vid)
        );
    }

    #[test]
    fn uploads_default_to_not_made_for_kids() {
        let env = env_with(vec![], "mfk-default");
        std::fs::write(env.dir.join("a.mp4"), vec![0u8; 10]).unwrap();
        let id = env
            .svc
            .enqueue(&[env.dir.join("a.mp4")], &EnqueueOptions::default())
            .unwrap()
            .added[0];
        assert!(!env.svc.job(id).unwrap().made_for_kids);
        for _ in 0..50 {
            block(env.svc.run_queue_tick()).unwrap();
            env.clock.0.fetch_add(600, Ordering::SeqCst);
        }
        let vid = env.svc.job(id).unwrap().video_id.unwrap();
        assert_eq!(
            env.driver.metadata_of(&vid).unwrap().made_for_kids,
            Some(false)
        );
    }

    #[test]
    fn blocked_job_is_editable_but_uploading_is_not() {
        let env = env_with(vec![], "jobedit2");
        std::fs::write(env.dir.join("a.mp4"), vec![0u8; 10]).unwrap();
        let id = env
            .svc
            .enqueue(&[env.dir.join("a.mp4")], &EnqueueOptions::default())
            .unwrap()
            .added[0];
        env.svc
            .with_store(|s| {
                let mut j = s.get_job(id)?;
                j.state = UploadState::BlockedAuth;
                s.update_job(&j)
            })
            .unwrap();
        assert!(env.svc.set_job_visibility(id, Visibility::Public).is_ok());
        env.svc
            .with_store(|s| {
                let mut j = s.get_job(id)?;
                j.state = UploadState::Uploading;
                s.update_job(&j)
            })
            .unwrap();
        assert!(env.svc.set_job_visibility(id, Visibility::Private).is_err());
    }

    #[test]
    fn cancel_and_retry_pass_through() {
        let env = env_with(vec![], "cancel");
        std::fs::write(env.dir.join("x.mp4"), [0u8; 4]).unwrap();
        let r = env
            .svc
            .enqueue(&[env.dir.join("x.mp4")], &EnqueueOptions::default())
            .unwrap();
        let id = r.added[0];
        assert!(env.svc.retry_job(id).is_err());
        env.svc.cancel_job(id).unwrap();
        let snap = env.svc.queue_snapshot().unwrap();
        assert_eq!(
            (snap.jobs[0].state, snap.finished),
            (UploadState::Cancelled, 1)
        );
        assert!(!snap.jobs[0].can_cancel);
    }

    #[test]
    fn edit_metadata_validates_calls_driver_and_updates_cache() {
        let env = env_with(sample(), "edit");
        block(env.svc.refresh_videos()).unwrap();
        let bad = VideoMetadata {
            title: " ".into(),
            ..Default::default()
        };
        assert!(block(env.svc.edit_metadata("a", bad)).is_err());
        assert_eq!(env.driver.calls(MockOp::Metadata), 0);

        let meta = VideoMetadata {
            title: "New".into(),
            description: "d".into(),
            visibility: Visibility::Unlisted,
            made_for_kids: Some(true),
            tags: None,
        };
        block(env.svc.edit_metadata("a", meta.clone())).unwrap();
        assert_eq!(env.driver.metadata_of("a"), Some(meta));
        let v = env.svc.video("a").unwrap();
        assert_eq!(
            (v.title.as_str(), v.visibility, v.view_count),
            ("New", Visibility::Unlisted, Some(5))
        );
    }

    #[test]
    fn linked_folder_mirrors_add_remove_move_and_resync() {
        let env = env_with(sample(), "mirror");
        block(env.svc.refresh_videos()).unwrap();
        let trips = env.svc.create_folder(None, "Trips").unwrap();
        let vlogs = env.svc.create_folder(None, "Vlogs").unwrap();
        block(
            env.svc
                .add_videos_to_folder(trips, &["a".into(), "c".into()]),
        )
        .unwrap();
        assert_eq!(env.driver.calls(MockOp::AddToPlaylist), 0);

        let pl = block(env.svc.link_folder_playlist(
            trips,
            PlaylistLink::New {
                title: "Trips".into(),
                visibility: Visibility::Private,
            },
        ))
        .unwrap();
        assert_eq!(env.driver.playlist_videos(&pl).unwrap(), ["a", "c"]);
        assert_eq!(env.driver.calls(MockOp::AddToPlaylist), 0);
        let node = env
            .svc
            .folder_tree()
            .unwrap()
            .into_iter()
            .find(|n| n.id == trips);
        assert_eq!(node.unwrap().playlist_id.as_deref(), Some(pl.as_str()));

        env.driver.seed_playlist("PLv", "Vlogs", &["x"]);
        assert_eq!(block(env.svc.list_playlists()).unwrap().len(), 2);
        block(
            env.svc
                .link_folder_playlist(vlogs, PlaylistLink::Existing("PLv".into())),
        )
        .unwrap();

        block(env.svc.add_videos_to_folder(trips, &["b".into()])).unwrap();
        assert_eq!(env.driver.playlist_videos(&pl).unwrap(), ["a", "c", "b"]);
        block(env.svc.remove_videos_from_folder(trips, &["a".into()])).unwrap();
        assert_eq!(env.driver.playlist_videos(&pl).unwrap(), ["c", "b"]);
        block(env.svc.move_videos(&["c".into()], Some(trips), vlogs)).unwrap();
        assert_eq!(env.driver.playlist_videos(&pl).unwrap(), ["b"]);
        assert_eq!(env.driver.playlist_videos("PLv").unwrap(), ["x", "c"]);

        let r = block(env.svc.resync_all_playlists()).unwrap();
        assert_eq!(r, MirrorReport::default());

        env.driver
            .fail_next(MockOp::AddToPlaylist, crate::driver::MockFailure::Transient);
        assert!(block(env.svc.add_videos_to_folder(vlogs, &["a".into()])).is_err());
        assert!(
            env.svc
                .with_store(|s| s.folder_video_ids(vlogs))
                .unwrap()
                .contains(&"a".to_string())
        );
        let r = block(env.svc.resync_folder_playlist(vlogs)).unwrap();
        assert_eq!((r.added, r.removed), (1, 0));
        assert_eq!(env.driver.playlist_videos("PLv").unwrap(), ["x", "c", "a"]);

        env.svc.unlink_folder_playlist(vlogs).unwrap();
        block(env.svc.remove_videos_from_folder(vlogs, &["a".into()])).unwrap();
        assert_eq!(env.driver.playlist_videos("PLv").unwrap(), ["x", "c", "a"]);
        assert!(
            block(
                env.svc
                    .link_folder_playlist(vlogs, PlaylistLink::Existing(" ".into()))
            )
            .is_err()
        );
    }

    #[test]
    fn linking_existing_playlist_reads_contents_and_avoids_duplicates() {
        let mut driver = MockDriver::default();
        driver.videos = sample();
        driver.playlist_page_size = 1;
        let env = env_with_driver(driver, "link-existing");
        block(env.svc.refresh_videos()).unwrap();
        let f = env.svc.create_folder(None, "F").unwrap();
        block(env.svc.add_videos_to_folder(f, &["a".into(), "b".into()])).unwrap();
        env.driver.seed_playlist("PLe", "Existing", &["a", "x"]);
        assert_eq!(block(env.svc.playlist_items("PLe")).unwrap(), ["a", "x"]);
        block(
            env.svc
                .link_folder_playlist(f, PlaylistLink::Existing("PLe".into())),
        )
        .unwrap();
        assert_eq!(env.driver.playlist_videos("PLe").unwrap(), ["a", "x", "b"]);
        assert!(env.driver.calls(MockOp::ListPlaylistItems) >= 3);
        assert_eq!(
            block(env.svc.resync_folder_playlist(f)).unwrap(),
            MirrorReport::default()
        );
        block(env.svc.remove_videos_from_folder(f, &["a".into()])).unwrap();
        assert_eq!(env.driver.playlist_videos("PLe").unwrap(), ["x", "b"]);
    }

    #[test]
    fn resync_diffs_against_real_playlist_contents() {
        let env = env_with(sample(), "resync-real");
        block(env.svc.refresh_videos()).unwrap();
        let f = env.svc.create_folder(None, "F").unwrap();
        block(env.svc.add_videos_to_folder(f, &["a".into(), "b".into()])).unwrap();
        let pl = block(env.svc.link_folder_playlist(
            f,
            PlaylistLink::New {
                title: "F".into(),
                visibility: Visibility::Private,
            },
        ))
        .unwrap();
        block(env.driver.remove_from_playlist(&pl, &["a".into()])).unwrap();
        let r = block(env.svc.resync_folder_playlist(f)).unwrap();
        assert_eq!((r.added, r.removed), (1, 0));
        assert_eq!(env.driver.playlist_videos(&pl).unwrap(), ["b", "a"]);

        block(env.driver.remove_from_playlist(&pl, &["b".into()])).unwrap();
        env.svc
            .with_store(|s| s.remove_from_folder(f, "b"))
            .unwrap();
        let removes = env.driver.calls(MockOp::RemoveFromPlaylist);
        let r = block(env.svc.resync_folder_playlist(f)).unwrap();
        assert_eq!(r, MirrorReport::default());
        assert_eq!(env.driver.calls(MockOp::RemoveFromPlaylist), removes);

        env.driver.fail_next(
            MockOp::ListPlaylistItems,
            crate::driver::MockFailure::Transient,
        );
        assert!(block(env.svc.resync_folder_playlist(f)).is_err());
    }

    #[test]
    fn deleting_linked_folder_keeps_or_deletes_playlist() {
        let env = env_with(sample(), "delete-linked");
        block(env.svc.refresh_videos()).unwrap();
        let keep = env.svc.create_folder(None, "Keep").unwrap();
        let drop_root = env.svc.create_folder(None, "Drop").unwrap();
        let child = env.svc.create_folder(Some(drop_root), "Child").unwrap();
        env.driver.seed_playlist("PLk", "Keep", &[]);
        env.driver.seed_playlist("PLc", "Child", &[]);
        block(
            env.svc
                .link_folder_playlist(keep, PlaylistLink::Existing("PLk".into())),
        )
        .unwrap();
        block(
            env.svc
                .link_folder_playlist(child, PlaylistLink::Existing("PLc".into())),
        )
        .unwrap();

        assert_eq!(
            block(env.svc.delete_folder_with_playlists(keep, false)).unwrap(),
            1
        );
        assert!(env.driver.playlist_videos("PLk").is_some());
        assert_eq!(env.driver.calls(MockOp::DeletePlaylist), 0);

        env.driver.fail_next(
            MockOp::DeletePlaylist,
            crate::driver::MockFailure::Transient,
        );
        assert!(block(env.svc.delete_folder_with_playlists(drop_root, true)).is_err());
        assert!(env.svc.folder_tree().unwrap().iter().any(|n| n.id == child));

        assert_eq!(
            block(env.svc.delete_folder_with_playlists(drop_root, true)).unwrap(),
            2
        );
        assert!(env.driver.playlist_videos("PLc").is_none());
        assert!(block(env.svc.delete_folder_with_playlists(drop_root, true)).is_err());
    }

    #[test]
    fn delete_videos_requires_confirmation_and_cleans_cache() {
        let env = env_with(sample(), "delete");
        block(env.svc.refresh_videos()).unwrap();
        let f = env.svc.create_folder(None, "F").unwrap();
        block(env.svc.add_videos_to_folder(f, &["a".into(), "b".into()])).unwrap();
        assert!(block(env.svc.delete_videos(&["a".into()], false)).is_err());
        assert_eq!(env.driver.calls(MockOp::Delete), 0);

        let rx = env.svc.subscribe();
        assert_eq!(
            block(env.svc.delete_videos(&["a".into(), "zz".into()], true)).unwrap(),
            2
        );
        assert_eq!(env.driver.deleted_videos(), ["a"]);
        assert!(env.svc.video("a").is_err());
        assert_eq!(
            env.svc.with_store(|s| s.folder_video_ids(f)).unwrap(),
            ["b"]
        );
        assert!(rx.try_iter().any(|e| e == ServiceEvent::VideosChanged));

        env.driver
            .fail_next(MockOp::Delete, crate::driver::MockFailure::Transient);
        assert!(block(env.svc.delete_videos(&["b".into()], true)).is_err());
        assert!(env.svc.video("b").is_ok());
    }

    #[test]
    fn thumbnails_fetch_cache_and_set() {
        use crate::thumbnails::tests::{FakeFetcher, JPEG, PNG};
        let mut vids = sample();
        vids[0].thumbnail_url = Some("https://img/a.jpg".into());
        let mut env = env_with(vids, "thumbs");
        assert_eq!(block(env.svc.fetch_thumbnail("a")).unwrap(), None);
        let fetcher = Arc::new(FakeFetcher::default());
        fetcher
            .responses
            .lock()
            .unwrap()
            .insert("https://img/a.jpg".into(), JPEG.to_vec());
        let cache_dir = env.dir.join("cache");
        env.svc
            .set_thumbnail_cache(ThumbnailCache::new(&cache_dir, fetcher.clone()));
        block(env.svc.refresh_videos()).unwrap();

        let ids: Vec<VideoId> = vec!["a".into(), "b".into()];
        assert_eq!(block(env.svc.fetch_thumbnails(&ids)), 1);
        assert_eq!(block(env.svc.fetch_thumbnails(&ids)), 1);
        assert_eq!(fetcher.calls.lock().unwrap().len(), 1);
        let page = env.svc.cached_videos(&VideoListRequest::default()).unwrap();
        let a = page.rows.iter().find(|r| r.id == "a").unwrap();
        assert!(a.thumbnail_path.as_ref().unwrap().starts_with(&cache_dir));
        assert!(
            page.rows
                .iter()
                .find(|r| r.id == "b")
                .unwrap()
                .thumbnail_path
                .is_none()
        );

        let bad = env.dir.join("t.gif");
        std::fs::write(&bad, PNG).unwrap();
        assert!(matches!(
            block(env.svc.set_thumbnail("b", &bad)),
            Err(CoreError::Invalid(_))
        ));
        assert_eq!(env.driver.calls(MockOp::Thumbnail), 0);

        let good = env.dir.join("t.png");
        std::fs::write(&good, PNG).unwrap();
        let rx = env.svc.subscribe();
        block(env.svc.set_thumbnail("a", &good)).unwrap();
        assert_eq!(env.driver.thumbnail_of("a").unwrap().bytes, PNG);
        let p = env.svc.thumbnail_path("a").unwrap();
        assert_eq!(p.extension().unwrap(), "png");
        assert_eq!(std::fs::read(p).unwrap(), PNG);
        assert!(rx.try_iter().any(|e| e == ServiceEvent::VideosChanged));
        assert!(block(env.svc.set_thumbnail("zzz", &good)).is_err());
    }

    #[test]
    fn format_duration_cases() {
        assert_eq!(format_duration(None), "");
        assert_eq!(format_duration(Some(5)), "0:05");
        assert_eq!(format_duration(Some(3725)), "1:02:05");
    }

    #[test]
    fn limiter_state_restored_on_startup_and_breaker_exposed() {
        let clock = Arc::new(TestClock(AtomicI64::new(1_000_000)));
        let store = Store::open_in_memory().unwrap();
        let profile = store.create_profile("p", None).unwrap().id;
        store
            .save_rate_state(
                profile,
                &crate::rate_limit::RateSnapshot {
                    day: crate::rate_limit::day_of(1_000_000),
                    uploads: 4,
                    blocked_until: Some(crate::rate_limit::next_day_start(1_000_000)),
                },
            )
            .unwrap();
        let svc = AppService::with_parts(
            profile,
            Arc::new(Mutex::new(store)),
            Arc::new(MockDriver::default()),
            Arc::new(RealFs),
            clock.clone(),
            QueueConfig::default(),
        );
        let status = svc.queue().limiter().daily_status(1_000_000);
        assert_eq!(status.used, 4);
        assert!(status.blocked_until.is_some());

        assert!(!svc.queue_snapshot().unwrap().paused);
        svc.pause_queue().unwrap();
        let snap = svc.queue_snapshot().unwrap();
        assert!(snap.paused);
        assert_eq!(snap.pause_reason.as_deref(), Some("paused by user"));
        assert_eq!(svc.next_queue_wakeup().unwrap(), None);
        svc.resume_queue().unwrap();
        assert!(!svc.queue_snapshot().unwrap().paused);
    }

    #[test]
    fn connection_poll_is_rate_limited_and_emits_changes() {
        let mut d = MockDriver::default();
        d.live = true;
        let env = env_with_driver(d, "connpoll");
        let rx = env.svc.subscribe();
        let first = block(env.svc.poll_connection()).unwrap();
        assert!(matches!(first, ConnectionStatus::Connected { .. }));
        assert!(matches!(
            rx.try_recv(),
            Ok(ServiceEvent::ConnectionChanged(
                ConnectionStatus::Connected { .. }
            ))
        ));
        assert!(block(env.svc.poll_connection()).is_none());
        env.clock
            .0
            .fetch_add(CONNECTION_CHECK_INTERVAL_SECS - 1, Ordering::SeqCst);
        assert!(block(env.svc.poll_connection()).is_none());
        env.clock.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(block(env.svc.poll_connection()), Some(first.clone()));
        assert!(rx.try_recv().is_err(), "unchanged status emits nothing");

        env.driver
            .fail_next(MockOp::Session, crate::driver::MockFailure::Auth);
        env.clock
            .0
            .fetch_add(CONNECTION_CHECK_INTERVAL_SECS, Ordering::SeqCst);
        assert_eq!(
            block(env.svc.poll_connection()),
            Some(ConnectionStatus::NotSignedIn)
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(ServiceEvent::ConnectionChanged(
                ConnectionStatus::NotSignedIn
            ))
        ));
    }

    #[test]
    fn settings_facade_roundtrip() {
        let env = env_with(vec![], "settings");
        let mut s = env.svc.settings().unwrap();
        assert_eq!(s, Settings::default());
        assert!(!env.svc.save_settings(&s).unwrap());
        s.delete_local_default = true;
        assert!(!env.svc.save_settings(&s).unwrap());
        s.max_concurrent = 4;
        s.grace_period_secs = 7;
        s.use_recycle_bin = false;
        s.chunk_size = 2 * 1024 * 1024;
        assert!(!env.svc.save_settings(&s).unwrap());
        let c = env.svc.queue().config();
        assert_eq!(c.max_concurrent, 4);
        assert_eq!(c.deletion.grace_period_secs, 7);
        assert!(!c.deletion.use_recycle_bin);
        assert_eq!(
            env.driver.chunk_size.load(Ordering::Relaxed),
            2 * 1024 * 1024
        );
        s.debug_url = "http://127.0.0.1:9333".into();
        assert!(env.svc.save_settings(&s).unwrap());
        s.backend = crate::settings::BackendMode::Webview;
        assert!(env.svc.save_settings(&s).unwrap());
        assert_eq!(env.svc.settings().unwrap(), s);
        s.chunk_size = 1;
        assert!(env.svc.save_settings(&s).is_err());
    }

    #[test]
    fn separate_settings_store() {
        let other = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let svc = AppService::new(
            Arc::new(MockDriver::default()),
            Store::open_in_memory().unwrap(),
        )
        .unwrap()
        .with_settings_store(other.clone());
        let s = Settings {
            max_concurrent: 3,
            ..Default::default()
        };
        svc.save_settings(&s).unwrap();
        assert_eq!(
            other
                .lock()
                .unwrap()
                .load_settings()
                .unwrap()
                .max_concurrent,
            3
        );
        assert_eq!(
            svc.store
                .lock()
                .unwrap()
                .load_settings()
                .unwrap()
                .max_concurrent,
            2
        );
    }

    #[test]
    fn connection_status_mapping() {
        let mut d = MockDriver::default();
        let offline = AppService::new(
            Arc::new(MockDriver::default()),
            Store::open_in_memory().unwrap(),
        )
        .unwrap();
        assert_eq!(
            block(offline.connection_status()),
            ConnectionStatus::Offline
        );
        d.live = true;
        let d = Arc::new(d);
        let svc = AppService::new(d.clone(), Store::open_in_memory().unwrap()).unwrap();
        assert_eq!(
            block(svc.connection_status()),
            ConnectionStatus::Connected {
                channel_id: "UCmock".into()
            }
        );
        d.fail_next(MockOp::Session, crate::driver::MockFailure::Auth);
        assert_eq!(
            block(svc.connection_status()),
            ConnectionStatus::NotSignedIn
        );
        d.fail_next(MockOp::Session, crate::driver::MockFailure::Transient);
        assert!(matches!(
            block(svc.connection_status()),
            ConnectionStatus::ChromeUnreachable(_)
        ));
    }
}
