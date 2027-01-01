use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use super::{AppService, EnqueueOptions, ServiceEvent, is_video_file};
use crate::error::{CoreError, CoreResult};
use crate::models::{
    FolderId, JobId, UploadJob, UploadState, WatchFile, WatchId, WatchOptions, WatchedFolder,
};
use crate::store::Store;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchFileStatus {
    Waiting,
    Uploading,
    UploadedOnDisk,
    UploadedRemoved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchFileRow {
    pub rel_path: String,
    pub subfolder: String,
    pub file_name: String,
    pub size: u64,
    pub status: WatchFileStatus,
    pub job_state: Option<UploadState>,
    pub job_id: Option<JobId>,
    pub on_disk: bool,
    pub video_id: Option<String>,
    pub title: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WatchCounts {
    pub total: usize,
    pub waiting: usize,
    pub uploading: usize,
    pub uploaded: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchDirEntry {
    pub name: String,
    pub rel_path: String,
    pub counts: WatchCounts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchDirView {
    /// Root first; each crumb is (name, relative path).
    pub crumbs: Vec<(String, String)>,
    pub dirs: Vec<WatchDirEntry>,
    pub files: Vec<WatchFileRow>,
}

fn count(c: &mut WatchCounts, r: &WatchFileRow) {
    c.total += 1;
    match r.status {
        WatchFileStatus::Waiting => c.waiting += 1,
        WatchFileStatus::Uploading => c.uploading += 1,
        _ => c.uploaded += 1,
    }
}

/// One directory level of a watched folder; an unknown `dir` falls back to its nearest known ancestor.
pub fn watch_dir_view(root_name: &str, rows: &[WatchFileRow], dir: &str) -> WatchDirView {
    let mut dir = dir.trim_matches('/').to_string();
    let inside = |d: &str, r: &WatchFileRow| {
        d.is_empty()
            || r.subfolder == d
            || (r.subfolder.len() > d.len()
                && r.subfolder.starts_with(d)
                && r.subfolder.as_bytes()[d.len()] == b'/')
    };
    while !dir.is_empty() && !rows.iter().any(|r| inside(&dir, r)) {
        dir = split_rel(&dir).0.to_string();
    }
    let mut crumbs = vec![(root_name.to_string(), String::new())];
    let mut acc = String::new();
    for part in dir.split('/').filter(|p| !p.is_empty()) {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(part);
        crumbs.push((part.to_string(), acc.clone()));
    }
    let mut dirs: Vec<WatchDirEntry> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut files = Vec::new();
    for r in rows.iter().filter(|r| inside(&dir, r)) {
        if r.subfolder == dir {
            files.push(r.clone());
            continue;
        }
        let rest = if dir.is_empty() {
            r.subfolder.as_str()
        } else {
            &r.subfolder[dir.len() + 1..]
        };
        let name = rest.split('/').next().unwrap_or(rest);
        let i = match index.get(name) {
            Some(i) => *i,
            None => {
                let rel = if dir.is_empty() {
                    name.to_string()
                } else {
                    format!("{dir}/{name}")
                };
                dirs.push(WatchDirEntry {
                    name: name.to_string(),
                    rel_path: rel,
                    counts: WatchCounts::default(),
                });
                index.insert(name.to_string(), dirs.len() - 1);
                dirs.len() - 1
            }
        };
        count(&mut dirs[i].counts, r);
    }
    dirs.sort_by_cached_key(|d| d.name.to_lowercase());
    files.sort_by_cached_key(|f| f.file_name.to_lowercase());
    WatchDirView {
        crumbs,
        dirs,
        files,
    }
}

fn norm_key(p: PathBuf) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(p.to_string_lossy().to_lowercase())
    } else {
        p
    }
}

fn real_key(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok().map(norm_key)
}

struct DiskFile {
    rel: String,
    abs: PathBuf,
    real: PathBuf,
    size: u64,
    mtime: i64,
}

#[derive(Default)]
struct Tree {
    /// Canonical directories reached, following junctions and symlinks.
    dirs: Vec<PathBuf>,
    files: Vec<DiskFile>,
}

/// Walks a watched folder once. Only the root and linked directories are canonicalized;
/// plain entries derive their real path from their parent.
fn walk(root: &Path) -> Tree {
    let mut tree = Tree::default();
    let Some(real_root) = real_key(root) else {
        return tree;
    };
    let mut seen = HashSet::from([real_root.clone()]);
    let mut stack = vec![(root.to_path_buf(), real_root, String::new(), 0usize)];
    while let Some((dir, real, rel, depth)) = stack.pop() {
        tree.dirs.push(real.clone());
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            let (is_dir, link_meta) = if ft.is_symlink() {
                match std::fs::metadata(&p) {
                    Ok(m) => (m.is_dir(), Some(m)),
                    Err(_) => continue,
                }
            } else {
                (ft.is_dir(), None)
            };
            let name = e.file_name().to_string_lossy().into_owned();
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if is_dir {
                if depth >= 32 {
                    continue;
                }
                let child_real = if link_meta.is_some() {
                    match real_key(&p) {
                        Some(r) if seen.insert(r.clone()) => r,
                        _ => continue,
                    }
                } else {
                    real.join(norm_key(PathBuf::from(&name)))
                };
                stack.push((p, child_real, child_rel, depth + 1));
            } else if is_video_file(&p) {
                let meta = match link_meta {
                    Some(m) => m,
                    None => match e.metadata() {
                        Ok(m) => m,
                        Err(_) => continue,
                    },
                };
                if !meta.is_file() {
                    continue;
                }
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as i64);
                tree.files.push(DiskFile {
                    rel: child_rel,
                    real: real.join(norm_key(PathBuf::from(&name))),
                    abs: p,
                    size: meta.len(),
                    mtime,
                });
            }
        }
    }
    tree
}

/// Last scan of a watched folder; every view read comes from here, never from the disk.
#[derive(Debug, Default)]
pub(super) struct WatchCache {
    on_disk: HashMap<String, u64>,
    real_files: HashSet<PathBuf>,
    dirs: Vec<PathBuf>,
    titles: HashMap<String, String>,
    overlap: Option<String>,
}

#[derive(Default)]
pub(super) struct WatchRuntime {
    caches: HashMap<WatchId, Arc<WatchCache>>,
    scanning: HashSet<WatchId>,
    next_due: HashMap<WatchId, Instant>,
}

/// Bigger trees are rescanned less often.
pub fn watch_scan_interval(files: usize) -> Duration {
    Duration::from_secs(match files {
        0..500 => 5,
        500..2000 => 30,
        _ => 60,
    })
}

/// Days a batch takes at the assumed daily allowance.
pub fn batch_days(count: usize, per_day: u32) -> usize {
    count.div_ceil(per_day.max(1) as usize).max(1)
}

struct ScanGuard<'a> {
    svc: &'a AppService,
    id: WatchId,
}

impl Drop for ScanGuard<'_> {
    fn drop(&mut self) {
        self.svc.watch_rt().scanning.remove(&self.id);
    }
}

fn split_rel(rel: &str) -> (&str, &str) {
    match rel.rfind('/') {
        Some(i) => (&rel[..i], &rel[i + 1..]),
        None => ("", rel),
    }
}

fn job_active(j: &UploadJob) -> bool {
    !j.is_finished() && j.state != UploadState::Failed
}

fn is_uploaded(state: Option<UploadState>) -> bool {
    matches!(
        state,
        Some(UploadState::Verified | UploadState::LocalDeleted)
    )
}

fn folder_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            path.to_string_lossy()
                .replace([':', '\\', '/'], " ")
                .trim()
                .to_string()
        })
}

impl AppService {
    fn watch_rt(&self) -> std::sync::MutexGuard<'_, WatchRuntime> {
        self.watch_rt.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn watch_cache(&self, id: WatchId) -> Option<Arc<WatchCache>> {
        self.watch_rt().caches.get(&id).cloned()
    }

    /// Options for a new watched folder, taken from the upload defaults in Settings.
    pub fn default_watch_options(&self) -> CoreResult<WatchOptions> {
        let s = self.settings()?;
        Ok(WatchOptions {
            visibility: s.default_visibility,
            made_for_kids: s.default_made_for_kids,
            title_from_filename: s.default_title_from_filename,
            delete_local_after: s.delete_local_default,
            parent_folder_id: s.default_folder_id,
        })
    }

    pub fn watched_folders(&self) -> CoreResult<Vec<WatchedFolder>> {
        self.with_store(|s| s.list_watches(self.profile))
    }

    fn own_watch(&self, s: &Store, id: WatchId) -> CoreResult<WatchedFolder> {
        let w = s.get_watch(id)?;
        if w.profile_id != self.profile {
            return Err(CoreError::NotFound(format!("watched folder {id}")));
        }
        Ok(w)
    }

    fn child_folder(
        &self,
        s: &Store,
        parent: Option<FolderId>,
        name: &str,
    ) -> CoreResult<FolderId> {
        let name = name.trim();
        if let Some(f) = s
            .list_child_folders(self.profile, parent)?
            .into_iter()
            .find(|f| f.name.to_lowercase() == name.to_lowercase())
        {
            return Ok(f.id);
        }
        Ok(s.create_folder(self.profile, parent, name)?.id)
    }

    /// The watched folder's own DriveYT folder, recreated if it was deleted.
    fn watch_root(&self, s: &Store, w: &mut WatchedFolder) -> CoreResult<FolderId> {
        if let Some(f) = w.folder_id
            && s.get_folder(f).is_ok()
        {
            return Ok(f);
        }
        let parent = w
            .options
            .parent_folder_id
            .filter(|p| self.own_folder(s, *p).is_ok());
        let id = self.child_folder(s, parent, &folder_name_of(Path::new(&w.path)))?;
        w.folder_id = Some(id);
        s.update_watch(w)?;
        Ok(id)
    }

    fn folder_for(&self, s: &Store, root: FolderId, subfolder: &str) -> CoreResult<FolderId> {
        let mut cur = root;
        for part in subfolder.split('/').filter(|p| !p.trim().is_empty()) {
            cur = self.child_folder(s, Some(cur), part)?;
        }
        Ok(cur)
    }

    pub fn add_watched_folder(&self, path: &Path, opts: WatchOptions) -> CoreResult<WatchedFolder> {
        if !path.is_dir() {
            return Err(CoreError::Invalid(format!(
                "{} is not a folder",
                path.display()
            )));
        }
        self.check_overlap(path)?;
        let w = self.with_store(|s| {
            if let Some(p) = opts.parent_folder_id {
                self.own_folder(s, p)?;
            }
            let mut w = s.create_watch(self.profile, &path.to_string_lossy(), None, &opts)?;
            self.watch_root(s, &mut w)?;
            Ok(w)
        })?;
        self.emit(ServiceEvent::FoldersChanged);
        self.emit(ServiceEvent::QueueChanged);
        Ok(w)
    }

    fn watch_dirs(&self, w: &WatchedFolder) -> Vec<PathBuf> {
        match self.watch_cache(w.id) {
            Some(c) => c.dirs.clone(),
            None => walk(Path::new(&w.path)).dirs,
        }
    }

    fn check_overlap(&self, path: &Path) -> CoreResult<()> {
        let Some(new_root) = real_key(path) else {
            return Ok(());
        };
        let mut new_dirs = None;
        for w in self.watched_folders()? {
            let p = Path::new(&w.path);
            let name = folder_name_of(p);
            let Some(root) = real_key(p) else { continue };
            if root == new_root {
                return Err(CoreError::Invalid(format!("{} is already watched", w.path)));
            }
            if self.watch_dirs(&w).iter().any(|d| new_root.starts_with(d)) {
                return Err(CoreError::Invalid(format!(
                    "Already covered by watched folder {name}"
                )));
            }
            let new_dirs = new_dirs.get_or_insert_with(|| walk(path).dirs);
            if new_dirs.iter().any(|d| root.starts_with(d)) {
                return Err(CoreError::Invalid(format!(
                    "{name} is already watched inside this folder. Remove that watch first."
                )));
            }
        }
        Ok(())
    }

    /// Canonical file paths tracked by watches created before `id`.
    fn claimed_before(&self, id: WatchId) -> CoreResult<HashMap<PathBuf, String>> {
        let mut out = HashMap::new();
        for w in self.watched_folders()?.into_iter().filter(|w| w.id < id) {
            let root = PathBuf::from(&w.path);
            let name = folder_name_of(&root);
            let files: Vec<PathBuf> = match self.watch_cache(w.id) {
                Some(c) => c.real_files.iter().cloned().collect(),
                None => walk(&root).files.into_iter().map(|d| d.real).collect(),
            };
            for r in files {
                out.entry(r).or_insert_with(|| name.clone());
            }
        }
        Ok(out)
    }

    /// Warning for a watch whose files are already tracked by an earlier watch (from the last scan).
    pub fn watch_overlap_warning(&self, id: WatchId) -> CoreResult<Option<String>> {
        Ok(self.watch_cache(id).and_then(|c| c.overlap.clone()))
    }

    /// False until the first scan of the watch has finished.
    pub fn watch_scanned(&self, id: WatchId) -> bool {
        self.watch_rt().caches.contains_key(&id)
    }

    /// Changes options; a new parent moves the watched folder's DriveYT folder there.
    pub fn update_watched_folder(
        &self,
        id: WatchId,
        opts: WatchOptions,
    ) -> CoreResult<WatchedFolder> {
        let w = self.with_store(|s| {
            let mut w = self.own_watch(s, id)?;
            if let Some(p) = opts.parent_folder_id {
                self.own_folder(s, p)?;
            }
            let moved = w.options.parent_folder_id != opts.parent_folder_id;
            w.options = opts;
            if moved && let Some(f) = w.folder_id.filter(|f| s.get_folder(*f).is_ok()) {
                s.move_folder(f, w.options.parent_folder_id)?;
            }
            s.update_watch(&w)?;
            Ok(w)
        })?;
        self.emit(ServiceEvent::FoldersChanged);
        self.emit(ServiceEvent::QueueChanged);
        Ok(w)
    }

    pub fn set_watch_paused(&self, id: WatchId, paused: bool) -> CoreResult<()> {
        self.with_store(|s| {
            let mut w = self.own_watch(s, id)?;
            w.paused = paused;
            s.update_watch(&w)
        })?;
        self.watch_rt().next_due.remove(&id);
        self.emit(ServiceEvent::QueueChanged);
        Ok(())
    }

    /// On the first start with a live backend, pauses every watched folder so nothing
    /// uploads to the real channel unexpectedly. Returns how many were paused; runs once.
    pub fn pause_watches_for_live_backend(&self) -> CoreResult<usize> {
        if !self.driver.is_live() {
            return Ok(0);
        }
        let mut settings = self.settings()?;
        if settings.live_guard_done {
            return Ok(0);
        }
        let mut paused = 0;
        for w in self.watched_folders()? {
            if !w.paused {
                self.set_watch_paused(w.id, true)?;
                paused += 1;
            }
        }
        settings.live_guard_done = true;
        self.save_settings(&settings)?;
        crate::log::write(
            "watch",
            &format!("live guard paused {paused} watched folders"),
        );
        Ok(paused)
    }

    /// Answers the large-batch notice: `upload_all` enqueues the batch on the next scans,
    /// otherwise the watch stays paused and nothing is enqueued.
    pub fn confirm_watch_batch(&self, id: WatchId, upload_all: bool) -> CoreResult<()> {
        self.with_store(|s| {
            let mut w = self.own_watch(s, id)?;
            w.pending_confirm = 0;
            w.paused = !upload_all;
            w.bulk_approved = upload_all;
            s.update_watch(&w)
        })?;
        self.watch_rt().next_due.remove(&id);
        self.emit(ServiceEvent::QueueChanged);
        Ok(())
    }

    /// Notice text for a watch waiting for batch confirmation.
    pub fn watch_batch_notice(&self, w: &WatchedFolder) -> Option<String> {
        if w.pending_confirm == 0 {
            return None;
        }
        let per_day = self.settings().map_or(15, |s| s.daily_upload_allowance);
        let days = batch_days(w.pending_confirm, per_day);
        Some(format!(
            "{} videos found in {}. YouTube usually allows about {per_day} uploads per day, so this would take about {days} day{}.",
            w.pending_confirm,
            folder_name_of(Path::new(&w.path)),
            if days == 1 { "" } else { "s" }
        ))
    }

    /// Stops watching; local files, DriveYT folders and queued jobs are kept.
    pub fn remove_watched_folder(&self, id: WatchId) -> CoreResult<()> {
        self.with_store(|s| {
            self.own_watch(s, id)?;
            s.delete_watch(id)
        })?;
        {
            let mut rt = self.watch_rt();
            rt.caches.remove(&id);
            rt.next_due.remove(&id);
        }
        self.emit(ServiceEvent::QueueChanged);
        Ok(())
    }

    /// Scans every watched folder now; returns the number of jobs enqueued.
    pub fn scan_watched_folders(&self) -> CoreResult<usize> {
        let mut added = 0;
        for w in self.watched_folders()? {
            added += self.scan_watched_folder(w.id)?;
        }
        Ok(added)
    }

    /// Scans the watched folders whose interval has elapsed; meant for a background thread.
    pub fn scan_due_watched_folders(&self) -> CoreResult<usize> {
        let now = Instant::now();
        let mut added = 0;
        for w in self.watched_folders()? {
            let due = self
                .watch_rt()
                .next_due
                .get(&w.id)
                .is_none_or(|t| now >= *t);
            if due {
                added += self.scan_watched_folder(w.id)?;
            }
        }
        Ok(added)
    }

    fn begin_scan(&self, id: WatchId) -> Option<ScanGuard<'_>> {
        let fresh = self.watch_rt().scanning.insert(id);
        fresh.then(|| ScanGuard { svc: self, id })
    }

    /// Walks the folder (never on the UI thread), refreshes the cache and, unless paused,
    /// enqueues files whose size and mtime are unchanged since the previous scan.
    /// Files already seen with the same size and mtime are never enqueued again.
    /// Skips silently when the same watch is already being scanned.
    pub fn scan_watched_folder(&self, id: WatchId) -> CoreResult<usize> {
        let Some(_guard) = self.begin_scan(id) else {
            return Ok(0);
        };
        let w = self.with_store(|s| self.own_watch(s, id))?;
        let tree = walk(Path::new(&w.path));
        let claimed = self.claimed_before(id)?;
        let overlap = tree
            .files
            .iter()
            .find_map(|d| claimed.get(&d.real))
            .map(|name| {
                format!(
                    "This folder overlaps watched folder {name}; files tracked there are skipped here. Remove this watch."
                )
            });
        let eligible: Vec<&DiskFile> = tree
            .files
            .iter()
            .filter(|d| !claimed.contains_key(&d.real))
            .collect();
        let (added, changed) = if w.paused {
            (0, false)
        } else {
            let threshold = self.settings()?.watch_confirm_threshold as usize;
            self.with_store(|s| s.in_tx(|s| self.apply_scan(s, id, &eligible, threshold)))?
        };
        let titles = self.with_store(|s| {
            let mut t = HashMap::new();
            for f in s.list_watch_files(id)? {
                if let Some(v) = f.video_id
                    && let Ok(video) = s.get_video(self.profile, &v)
                {
                    t.insert(v, video.title);
                }
            }
            Ok(t)
        })?;
        let cache = WatchCache {
            on_disk: tree.files.iter().map(|d| (d.rel.clone(), d.size)).collect(),
            real_files: tree.files.iter().map(|d| d.real.clone()).collect(),
            dirs: tree.dirs,
            titles,
            overlap,
        };
        {
            let mut rt = self.watch_rt();
            rt.next_due.insert(
                id,
                Instant::now() + watch_scan_interval(cache.on_disk.len()),
            );
            rt.caches.insert(id, Arc::new(cache));
        }
        if added > 0 {
            self.emit(ServiceEvent::FoldersChanged);
        }
        if changed {
            self.emit(ServiceEvent::QueueChanged);
        }
        self.emit(ServiceEvent::WatchScanned(id));
        Ok(added)
    }

    fn apply_scan(
        &self,
        s: &Store,
        id: WatchId,
        disk: &[&DiskFile],
        threshold: usize,
    ) -> CoreResult<(usize, bool)> {
        let mut w = self.own_watch(s, id)?;
        let jobs: HashMap<JobId, UploadJob> = s
            .list_jobs(self.profile, None)?
            .into_iter()
            .map(|j| (j.id, j))
            .collect();
        let jobs_by_path: HashMap<String, &UploadJob> =
            jobs.values().map(|j| (j.path.to_lowercase(), j)).collect();
        let mut rows: HashMap<String, WatchFile> = HashMap::new();
        let mut changed = false;
        for mut f in s.list_watch_files(id)? {
            if let Some(j) = f.job_id.and_then(|jid| jobs.get(&jid)) {
                let video = j.video_id.clone().or(f.video_id.clone());
                if f.last_state != Some(j.state) || f.video_id != video {
                    f.last_state = Some(j.state);
                    f.video_id = video;
                    f = s.save_watch_file(&f)?;
                    changed = true;
                }
            }
            rows.insert(f.rel_path.clone(), f);
        }
        let mut active_paths: HashSet<String> = jobs
            .values()
            .filter(|j| !j.is_finished())
            .map(|j| j.path.to_lowercase())
            .collect();
        let mut pending = 0usize;
        let mut ready: Vec<(&DiskFile, WatchFile)> = Vec::new();
        for d in disk {
            let abs = d.abs.to_string_lossy().to_lowercase();
            let mut row = match rows.remove(&d.rel) {
                Some(r) => r,
                None => {
                    let existing = jobs_by_path
                        .get(&abs)
                        .filter(|j| j.file_size.is_none_or(|sz| sz == d.size));
                    s.save_watch_file(&WatchFile {
                        id: 0,
                        watch_id: id,
                        rel_path: d.rel.clone(),
                        size: d.size,
                        mtime: d.mtime,
                        enqueued: existing.is_some(),
                        job_id: existing.map(|j| j.id),
                        video_id: existing.and_then(|j| j.video_id.clone()),
                        last_state: existing.map(|j| j.state),
                    })?;
                    changed = true;
                    if existing.is_none() && !active_paths.contains(&abs) {
                        pending += 1;
                    }
                    continue;
                }
            };
            let same = row.size == d.size && row.mtime == d.mtime;
            if row.enqueued {
                let busy = row
                    .job_id
                    .and_then(|j| jobs.get(&j))
                    .is_some_and(job_active);
                if same || busy {
                    continue;
                }
                row.enqueued = false;
                row.job_id = None;
                row.video_id = None;
                row.last_state = None;
                row.size = d.size;
                row.mtime = d.mtime;
                s.save_watch_file(&row)?;
                changed = true;
                pending += 1;
                continue;
            }
            let active = active_paths.contains(&abs);
            if !active {
                pending += 1;
            }
            if !same {
                row.size = d.size;
                row.mtime = d.mtime;
                s.save_watch_file(&row)?;
                changed = true;
                continue;
            }
            if !active {
                ready.push((d, row));
            }
        }
        if !w.bulk_approved && pending > threshold {
            w.paused = true;
            w.pending_confirm = pending;
            s.update_watch(&w)?;
            return Ok((0, true));
        }
        let mut added = 0;
        for (d, mut row) in ready {
            let root = self.watch_root(s, &mut w)?;
            let (sub, _) = split_rel(&d.rel);
            let folder = self.folder_for(s, root, sub)?;
            let opts = EnqueueOptions {
                folder_id: Some(folder),
                visibility: w.options.visibility,
                made_for_kids: w.options.made_for_kids,
                description: String::new(),
                delete_local_after: w.options.delete_local_after,
                recursive: false,
                title_from_filename: w.options.title_from_filename,
            };
            let job = self.create_upload_job(s, &d.abs, &opts)?;
            row.enqueued = true;
            row.job_id = Some(job.id);
            row.last_state = Some(job.state);
            s.save_watch_file(&row)?;
            active_paths.insert(d.abs.to_string_lossy().to_lowercase());
            added += 1;
            changed = true;
        }
        if w.bulk_approved && pending == added {
            w.bulk_approved = false;
            s.update_watch(&w)?;
        }
        Ok((added, changed))
    }

    /// Video files of a watched folder as of the last scan, plus uploaded files no longer
    /// on disk. Reads the cache and the database only; empty before the first scan.
    pub fn watched_files(&self, id: WatchId) -> CoreResult<Vec<WatchFileRow>> {
        let Some(cache) = self.watch_cache(id) else {
            return Ok(Vec::new());
        };
        let (rows, jobs) = self.with_store(|s| {
            self.own_watch(s, id)?;
            let rows = s.list_watch_files(id)?;
            let jobs: HashMap<JobId, UploadJob> = s
                .list_jobs(self.profile, None)?
                .into_iter()
                .map(|j| (j.id, j))
                .collect();
            Ok((rows, jobs))
        })?;
        let on_disk = &cache.on_disk;
        let mut out = Vec::with_capacity(on_disk.len());
        let mut seen = HashSet::new();
        for f in rows {
            let state = f
                .job_id
                .and_then(|j| jobs.get(&j))
                .map(|j| j.state)
                .or(f.last_state);
            let present = on_disk.get(&f.rel_path).copied();
            let status = if !f.enqueued {
                WatchFileStatus::Waiting
            } else if is_uploaded(state) {
                if present.is_some() {
                    WatchFileStatus::UploadedOnDisk
                } else {
                    WatchFileStatus::UploadedRemoved
                }
            } else {
                WatchFileStatus::Uploading
            };
            if present.is_none() && status != WatchFileStatus::UploadedRemoved {
                continue;
            }
            seen.insert(f.rel_path.clone());
            let job = f.job_id.and_then(|j| jobs.get(&j));
            let video_id = job.and_then(|j| j.video_id.clone()).or(f.video_id.clone());
            let title = video_id
                .as_ref()
                .and_then(|v| cache.titles.get(v).cloned())
                .or_else(|| job.map(|j| j.title.clone()))
                .unwrap_or_default();
            let mut row = row_for(
                &f.rel_path,
                present.unwrap_or(f.size),
                status,
                state,
                f.job_id,
                present.is_some(),
            );
            row.video_id = video_id;
            row.title = title;
            out.push(row);
        }
        for (rel, size) in on_disk {
            if !seen.contains(rel) {
                out.push(row_for(
                    rel,
                    *size,
                    WatchFileStatus::Waiting,
                    None,
                    None,
                    true,
                ));
            }
        }
        out.sort_by_cached_key(|r| r.rel_path.to_lowercase());
        Ok(out)
    }
}

fn row_for(
    rel: &str,
    size: u64,
    status: WatchFileStatus,
    job_state: Option<UploadState>,
    job_id: Option<JobId>,
    on_disk: bool,
) -> WatchFileRow {
    let (sub, name) = split_rel(rel);
    WatchFileRow {
        rel_path: rel.to_string(),
        subfolder: sub.to_string(),
        file_name: name.to_string(),
        size,
        status,
        job_state,
        job_id,
        on_disk,
        video_id: None,
        title: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::env_with;
    use super::*;
    use crate::models::Visibility;
    use std::io::Write;

    fn write(path: &Path, bytes: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0u8; bytes]).unwrap();
    }

    fn opts() -> WatchOptions {
        WatchOptions {
            visibility: Visibility::Unlisted,
            title_from_filename: true,
            ..Default::default()
        }
    }

    #[test]
    fn live_backend_pauses_watches_once() {
        let mock = super::super::tests::env_with(vec![], "watch-guard-mock");
        let root = mock.dir.join("A");
        std::fs::create_dir_all(&root).unwrap();
        mock.svc.add_watched_folder(&root, opts()).unwrap();
        assert_eq!(mock.svc.pause_watches_for_live_backend().unwrap(), 0);
        assert!(!mock.svc.watched_folders().unwrap()[0].paused);

        let mut d = crate::driver::MockDriver::default();
        d.live = true;
        let env = super::super::tests::env_with_driver(d, "watch-guard");
        for name in ["A", "B", "C"] {
            let p = env.dir.join(name);
            std::fs::create_dir_all(&p).unwrap();
            env.svc.add_watched_folder(&p, opts()).unwrap();
        }
        let first = env.svc.watched_folders().unwrap()[0].id;
        env.svc.set_watch_paused(first, true).unwrap();
        assert_eq!(env.svc.pause_watches_for_live_backend().unwrap(), 2);
        assert!(env.svc.watched_folders().unwrap().iter().all(|w| w.paused));
        assert!(env.svc.settings().unwrap().live_guard_done);

        let id = env.svc.watched_folders().unwrap()[1].id;
        env.svc.set_watch_paused(id, false).unwrap();
        assert_eq!(env.svc.pause_watches_for_live_backend().unwrap(), 0);
        assert!(!env.svc.watched_folders().unwrap()[1].paused);
    }

    #[test]
    fn new_file_is_enqueued_after_size_is_stable() {
        let env = env_with(vec![], "watch-stable");
        let root = env.dir.join("Vids");
        std::fs::create_dir_all(&root).unwrap();
        let w = env.svc.add_watched_folder(&root, opts()).unwrap();
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 0);

        let file = root.join("clip_one.mp4");
        write(&file, 100);
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 0);
        let files = env.svc.watched_files(w.id).unwrap();
        assert_eq!(files[0].status, WatchFileStatus::Waiting);

        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(&[1; 50])
            .unwrap();
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 0);
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 1);
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 0);

        let snap = env.svc.queue_snapshot().unwrap();
        assert_eq!(snap.jobs.len(), 1);
        assert_eq!(snap.jobs[0].title, "clip one");
        assert_eq!(snap.jobs[0].visibility, Visibility::Unlisted);
        let files = env.svc.watched_files(w.id).unwrap();
        assert_eq!(files[0].status, WatchFileStatus::Uploading);
    }

    #[test]
    fn paused_watch_is_not_scanned() {
        let env = env_with(vec![], "watch-paused");
        let root = env.dir.join("P");
        write(&root.join("a.mp4"), 10);
        let w = env.svc.add_watched_folder(&root, opts()).unwrap();
        env.svc.set_watch_paused(w.id, true).unwrap();
        env.svc.scan_watched_folders().unwrap();
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 0);
        env.svc.set_watch_paused(w.id, false).unwrap();
        env.svc.scan_watched_folders().unwrap();
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 1);
        env.svc.remove_watched_folder(w.id).unwrap();
        assert!(env.svc.watched_folders().unwrap().is_empty());
        assert!(root.join("a.mp4").exists());
    }

    #[test]
    fn subfolders_map_to_nested_folders() {
        let env = env_with(vec![], "watch-nested");
        let root = env.dir.join("Trips");
        write(&root.join("top.mp4"), 10);
        write(&root.join("a/b/deep.mov"), 10);
        write(&root.join("a/notes.txt"), 10);
        let parent = env.svc.create_folder(None, "Archive").unwrap();
        let w = env
            .svc
            .add_watched_folder(
                &root,
                WatchOptions {
                    parent_folder_id: Some(parent),
                    ..opts()
                },
            )
            .unwrap();
        env.svc.scan_watched_folders().unwrap();
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 2);

        let tree = env.svc.folder_tree().unwrap();
        let path_of = |id: Option<FolderId>| {
            tree.iter()
                .find(|n| Some(n.id) == id)
                .map(|n| n.path.clone())
                .unwrap()
        };
        let jobs = env.svc.queue_snapshot().unwrap().jobs;
        let deep = jobs.iter().find(|j| j.path.ends_with("deep.mov")).unwrap();
        let top = jobs.iter().find(|j| j.path.ends_with("top.mp4")).unwrap();
        assert_eq!(path_of(deep.folder_id), "Archive/Trips/a/b");
        assert_eq!(path_of(top.folder_id), "Archive/Trips");
        assert_eq!(w.folder_id, top.folder_id);

        let files = env.svc.watched_files(w.id).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].subfolder, "a/b");
        assert_eq!(files[0].file_name, "deep.mov");
    }

    #[test]
    fn uploaded_files_are_not_uploaded_again_after_restart() {
        let dir =
            std::env::temp_dir().join(format!("driveyt-watch-restart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("Cam");
        write(&root.join("x.mp4"), 64);
        let db = dir.join("db.sqlite");
        let make = || {
            let store = Store::open(&db).unwrap();
            let profile = match store.list_profiles().unwrap().into_iter().next() {
                Some(p) => p.id,
                None => store.create_profile("p", None).unwrap().id,
            };
            AppService::with_parts(
                profile,
                std::sync::Arc::new(std::sync::Mutex::new(store)),
                std::sync::Arc::new(crate::driver::MockDriver::default()),
                std::sync::Arc::new(crate::queue::RealFs),
                std::sync::Arc::new(crate::queue::SystemClock),
                crate::queue::QueueConfig::default(),
            )
        };
        {
            let svc = make();
            let w = svc.add_watched_folder(&root, opts()).unwrap();
            svc.scan_watched_folders().unwrap();
            assert_eq!(svc.scan_watched_folders().unwrap(), 1);
            svc.with_store(|s| {
                let mut j = s.list_jobs(svc.profile, None)?.remove(0);
                j.state = UploadState::Verified;
                j.video_id = Some("vid1".into());
                s.update_job(&j)?;
                Ok(())
            })
            .unwrap();
            svc.scan_watched_folders().unwrap();
            assert_eq!(svc.clear_finished().unwrap(), 1);
            let files = svc.watched_files(w.id).unwrap();
            assert_eq!(files[0].status, WatchFileStatus::UploadedOnDisk);
        }
        {
            let svc = make();
            for _ in 0..3 {
                assert_eq!(svc.scan_watched_folders().unwrap(), 0);
            }
            assert!(svc.queue_snapshot().unwrap().jobs.is_empty());
            let w = svc.watched_folders().unwrap().remove(0);
            std::fs::remove_file(root.join("x.mp4")).unwrap();
            svc.scan_watched_folders().unwrap();
            let files = svc.watched_files(w.id).unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].status, WatchFileStatus::UploadedRemoved);

            write(&root.join("x.mp4"), 80);
            svc.scan_watched_folders().unwrap();
            assert_eq!(svc.scan_watched_folders().unwrap(), 1);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upload_limit_reports_resume_time() {
        let env = env_with(vec![], "watch-quota");
        let now = env.now();
        assert_eq!(env.svc.queue_snapshot().unwrap().upload_limit, None);
        let cap = env.svc.limiter.limits().daily_uploads.unwrap();
        env.svc.limiter.set_daily_used(now, cap);
        let next = crate::rate_limit::next_day_start(now);
        assert_eq!(
            env.svc.queue_snapshot().unwrap().upload_limit,
            Some(crate::service::UploadLimit {
                resume_at: next,
                reported_by_youtube: false
            })
        );
        env.svc.limiter.set_daily_used(now, 0);
        env.svc.limiter.block_daily(now);
        let lim = env.svc.queue_snapshot().unwrap().upload_limit.unwrap();
        assert!(lim.reported_by_youtube);
        assert_eq!(lim.resume_at, next);
        env.svc.unblock(UploadState::BlockedLimit).unwrap();
        assert_eq!(env.svc.queue_snapshot().unwrap().upload_limit, None);
    }

    fn row(rel: &str, status: WatchFileStatus) -> WatchFileRow {
        row_for(rel, 1, status, None, None, true)
    }

    #[test]
    fn dir_view_groups_subfolders_with_totals() {
        let rows = vec![
            row("top.mp4", WatchFileStatus::Waiting),
            row("Labs/a.mp4", WatchFileStatus::UploadedOnDisk),
            row("Labs/b.mp4", WatchFileStatus::Waiting),
            row("Labs/deep/c.mp4", WatchFileStatus::Uploading),
            row("Other/d.mp4", WatchFileStatus::UploadedRemoved),
        ];
        let v = watch_dir_view("Root", &rows, "");
        assert_eq!(v.crumbs, vec![("Root".into(), String::new())]);
        assert_eq!(v.files.len(), 1);
        assert_eq!(v.dirs.len(), 2);
        assert_eq!(v.dirs[0].name, "Labs");
        assert_eq!(
            v.dirs[0].counts,
            WatchCounts {
                total: 3,
                waiting: 1,
                uploading: 1,
                uploaded: 1
            }
        );
        let v = watch_dir_view("Root", &rows, "Labs");
        assert_eq!(v.crumbs[1], ("Labs".into(), "Labs".into()));
        assert_eq!(v.files.len(), 2);
        assert_eq!(v.dirs[0].rel_path, "Labs/deep");
        let v = watch_dir_view("Root", &rows, "Labs/deep");
        assert_eq!(v.crumbs.len(), 3);
        assert_eq!(v.files[0].file_name, "c.mp4");
        let v = watch_dir_view("Root", &rows, "Labs/gone");
        assert_eq!(v.crumbs.len(), 2);
    }

    #[test]
    fn overlapping_watches_are_rejected() {
        let env = env_with(vec![], "watch-overlap");
        let root = env.dir.join("Over");
        let sub = root.join("Sub");
        std::fs::create_dir_all(&sub).unwrap();
        let other = env.dir.join("Other");
        std::fs::create_dir_all(other.join("Inner")).unwrap();
        env.svc.add_watched_folder(&root, opts()).unwrap();
        assert!(env.svc.add_watched_folder(&root, opts()).is_err());
        let e = env.svc.add_watched_folder(&sub, opts()).unwrap_err();
        assert!(e.to_string().contains("Already covered"));
        env.svc
            .add_watched_folder(&other.join("Inner"), opts())
            .unwrap();
        let e = env.svc.add_watched_folder(&other, opts()).unwrap_err();
        assert!(e.to_string().contains("already watched inside"));
    }

    #[test]
    fn overlapping_saved_watch_skips_claimed_files() {
        let env = env_with(vec![], "watch-overlap-saved");
        let root = env.dir.join("O");
        write(&root.join("S/a.mp4"), 10);
        let a = env.svc.add_watched_folder(&root, opts()).unwrap();
        let b = env
            .svc
            .with_store(|s| {
                s.create_watch(
                    env.svc.profile,
                    &root.join("S").to_string_lossy(),
                    None,
                    &opts(),
                )
            })
            .unwrap();
        env.svc.scan_watched_folders().unwrap();
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 1);
        assert_eq!(env.svc.queue_snapshot().unwrap().jobs.len(), 1);
        assert!(env.svc.watch_overlap_warning(a.id).unwrap().is_none());
        assert!(env.svc.watch_overlap_warning(b.id).unwrap().is_some());
    }

    #[test]
    fn file_already_queued_by_hand_is_not_duplicated() {
        let env = env_with(vec![], "watch-manual");
        let root = env.dir.join("M");
        let file = root.join("m.mp4");
        write(&file, 10);
        env.svc
            .enqueue(std::slice::from_ref(&file), &EnqueueOptions::default())
            .unwrap();
        env.svc.add_watched_folder(&root, opts()).unwrap();
        env.svc.scan_watched_folders().unwrap();
        env.svc.scan_watched_folders().unwrap();
        assert_eq!(env.svc.queue_snapshot().unwrap().jobs.len(), 1);
    }

    fn with_deadline(f: impl FnOnce() + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        let h = std::thread::spawn(move || {
            f();
            let _ = tx.send(());
        });
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(()) => h.join().unwrap(),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if let Err(e) = h.join() {
                    std::panic::resume_unwind(e);
                }
            }
            Err(_) => panic!("watch scan test timed out (possible deadlock)"),
        }
    }

    fn env_threshold(tag: &str, threshold: u32) -> super::super::tests::Env {
        let env = env_with(vec![], tag);
        let mut st = env.svc.settings().unwrap();
        st.watch_confirm_threshold = threshold;
        st.daily_upload_allowance = 2;
        env.svc.save_settings(&st).unwrap();
        env
    }

    #[test]
    fn large_batch_waits_for_confirmation() {
        with_deadline(large_batch_waits_for_confirmation_body);
    }

    fn large_batch_waits_for_confirmation_body() {
        let env = env_threshold("watch-batch", 3);
        let root = env.dir.join("Big");
        for i in 0..5 {
            write(&root.join(format!("s/v{i}.mp4")), 10);
        }
        let w = env.svc.add_watched_folder(&root, opts()).unwrap();
        for _ in 0..3 {
            assert_eq!(env.svc.scan_watched_folders().unwrap(), 0);
        }
        let w = env
            .svc
            .watched_folders()
            .unwrap()
            .into_iter()
            .find(|x| x.id == w.id)
            .unwrap();
        assert!(w.paused);
        assert_eq!(w.pending_confirm, 5);
        let notice = env.svc.watch_batch_notice(&w).unwrap();
        assert!(notice.starts_with("5 videos found in Big."), "{notice}");
        assert!(notice.contains("about 3 days"), "{notice}");
        assert!(env.svc.queue_snapshot().unwrap().jobs.is_empty());
        assert_eq!(env.svc.watched_files(w.id).unwrap().len(), 5);

        env.svc.confirm_watch_batch(w.id, false).unwrap();
        env.svc.scan_watched_folders().unwrap();
        let kept = env.svc.watched_folders().unwrap().remove(0);
        assert!(kept.paused);
        assert_eq!(kept.pending_confirm, 0);
        assert!(env.svc.queue_snapshot().unwrap().jobs.is_empty());

        env.svc.confirm_watch_batch(w.id, true).unwrap();
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 5);
        let after = env.svc.watched_folders().unwrap().remove(0);
        assert!(!after.paused && !after.bulk_approved);

        write(&root.join("new1.mp4"), 10);
        write(&root.join("new2.mp4"), 10);
        env.svc.scan_watched_folders().unwrap();
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 2);
        assert_eq!(env.svc.queue_snapshot().unwrap().jobs.len(), 7);
    }

    #[test]
    fn guard_applies_to_detected_files_and_keeps_existing_jobs() {
        let env = env_threshold("watch-batch-existing", 3);
        let root = env.dir.join("Old");
        for i in 0..6 {
            write(&root.join(format!("v{i}.mp4")), 10);
        }
        let queued = root.join("v0.mp4");
        env.svc
            .enqueue(std::slice::from_ref(&queued), &EnqueueOptions::default())
            .unwrap();
        let w = env.svc.add_watched_folder(&root, opts()).unwrap();
        env.svc
            .with_store(|s| {
                for i in 1..6 {
                    s.save_watch_file(&WatchFile {
                        id: 0,
                        watch_id: w.id,
                        rel_path: format!("v{i}.mp4"),
                        size: 10,
                        mtime: 0,
                        enqueued: false,
                        job_id: None,
                        video_id: None,
                        last_state: None,
                    })?;
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(env.svc.scan_watched_folders().unwrap(), 0);
        let w = env.svc.watched_folders().unwrap().remove(0);
        assert!(w.paused);
        assert_eq!(w.pending_confirm, 5);
        assert_eq!(env.svc.queue_snapshot().unwrap().jobs.len(), 1);
    }

    #[test]
    fn batch_state_survives_restart() {
        let dir =
            std::env::temp_dir().join(format!("driveyt-watch-batch-rs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("R");
        for i in 0..4 {
            write(&root.join(format!("v{i}.mp4")), 10);
        }
        let db = dir.join("db.sqlite");
        let make = || {
            let store = Store::open(&db).unwrap();
            let profile = match store.list_profiles().unwrap().into_iter().next() {
                Some(p) => p.id,
                None => store.create_profile("p", None).unwrap().id,
            };
            let svc = AppService::with_parts(
                profile,
                std::sync::Arc::new(std::sync::Mutex::new(store)),
                std::sync::Arc::new(crate::driver::MockDriver::default()),
                std::sync::Arc::new(crate::queue::RealFs),
                std::sync::Arc::new(crate::queue::SystemClock),
                crate::queue::QueueConfig::default(),
            );
            let mut st = svc.settings().unwrap();
            st.watch_confirm_threshold = 2;
            svc.save_settings(&st).unwrap();
            svc
        };
        {
            let svc = make();
            svc.add_watched_folder(&root, opts()).unwrap();
            svc.scan_watched_folders().unwrap();
        }
        {
            let svc = make();
            let w = svc.watched_folders().unwrap().remove(0);
            assert!(w.paused);
            assert_eq!(w.pending_confirm, 4);
            assert!(!svc.watch_scanned(w.id));
            assert!(svc.watched_files(w.id).unwrap().is_empty());
            svc.scan_watched_folders().unwrap();
            assert_eq!(svc.watched_files(w.id).unwrap().len(), 4);
            assert!(svc.queue_snapshot().unwrap().jobs.is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn big_tree_scans_fast_and_views_read_the_cache() {
        with_deadline(big_tree_scans_fast_and_views_read_the_cache_body);
    }

    fn big_tree_scans_fast_and_views_read_the_cache_body() {
        let env = env_with(vec![], "watch-big");
        let root = env.dir.join("Huge");
        let (dirs, per) = (40, 75);
        for d in 0..dirs {
            let sub = root.join(format!("g{}/d{d}", d % 5));
            std::fs::create_dir_all(&sub).unwrap();
            for f in 0..per {
                std::fs::write(sub.join(format!("clip{f}.mp4")), [1u8]).unwrap();
            }
            std::fs::write(sub.join("notes.txt"), [1u8]).unwrap();
        }
        let total = dirs * per;
        let w = env.svc.add_watched_folder(&root, opts()).unwrap();

        let t = Instant::now();
        env.svc.scan_watched_folder(w.id).unwrap();
        let first = t.elapsed();
        let t = Instant::now();
        env.svc.scan_watched_folder(w.id).unwrap();
        let second = t.elapsed();
        let t = Instant::now();
        let rows = env.svc.watched_files(w.id).unwrap();
        let view = watch_dir_view("Huge", &rows, "g1/d6");
        let root_view = watch_dir_view("Huge", &rows, "");
        let read = t.elapsed();
        eprintln!(
            "{total} files: first scan {first:?}, second scan {second:?}, rows+views {read:?}"
        );
        assert_eq!(rows.len(), total);
        assert_eq!(view.files.len(), per);
        assert_eq!(root_view.dirs.len(), 5);
        assert!(first < Duration::from_secs(20), "first scan {first:?}");
        assert!(second < Duration::from_secs(20), "second scan {second:?}");
        assert!(read < Duration::from_secs(2), "view {read:?}");
        let w = env.svc.watched_folders().unwrap().remove(0);
        assert!(w.paused);
        assert_eq!(w.pending_confirm, total);
        assert_eq!(watch_scan_interval(total), Duration::from_secs(60));
        assert!(env.svc.scan_due_watched_folders().is_ok());

        let moved = env.dir.join("Gone");
        std::fs::rename(&root, &moved).unwrap();
        let t = Instant::now();
        let rows = env.svc.watched_files(w.id).unwrap();
        assert!(t.elapsed() < Duration::from_secs(2));
        assert_eq!(rows.len(), total);
        assert!(rows.iter().all(|r| r.on_disk));
        assert!(env.svc.watch_overlap_warning(w.id).unwrap().is_none());
    }

    #[test]
    fn concurrent_scan_of_same_watch_is_skipped() {
        with_deadline(concurrent_scan_of_same_watch_is_skipped_body);
    }

    fn concurrent_scan_of_same_watch_is_skipped_body() {
        let env = env_with(vec![], "watch-concurrent");
        let root = env.dir.join("C");
        write(&root.join("a.mp4"), 10);
        let w = env.svc.add_watched_folder(&root, opts()).unwrap();
        let guard = env.svc.begin_scan(w.id).unwrap();
        assert!(env.svc.begin_scan(w.id).is_none());
        env.svc.scan_watched_folder(w.id).unwrap();
        assert!(!env.svc.watch_scanned(w.id));
        drop(guard);
        env.svc.scan_watched_folder(w.id).unwrap();
        assert!(env.svc.watch_scanned(w.id));
        assert_eq!(batch_days(31, 15), 3);
        assert_eq!(batch_days(0, 15), 1);
    }
}
