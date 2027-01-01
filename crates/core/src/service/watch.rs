use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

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
        d.is_empty() || r.subfolder == d || r.subfolder.starts_with(&format!("{d}/"))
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
        let rel = if dir.is_empty() {
            name.to_string()
        } else {
            format!("{dir}/{name}")
        };
        let i = match dirs.iter().position(|d| d.rel_path == rel) {
            Some(i) => i,
            None => {
                dirs.push(WatchDirEntry {
                    name: name.to_string(),
                    rel_path: rel,
                    counts: WatchCounts::default(),
                });
                dirs.len() - 1
            }
        };
        count(&mut dirs[i].counts, r);
    }
    dirs.sort_by_key(|d| d.name.to_lowercase());
    files.sort_by_key(|f| f.file_name.to_lowercase());
    WatchDirView {
        crumbs,
        dirs,
        files,
    }
}

fn real_key(p: &Path) -> Option<PathBuf> {
    let r = std::fs::canonicalize(p).ok()?;
    let s = r.to_string_lossy().into_owned();
    Some(PathBuf::from(if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }))
}

/// Canonical directories reachable from `root`, following junctions and symlinks.
fn reached_dirs(root: &Path) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut out = Vec::new();
    while let Some((d, depth)) = stack.pop() {
        let Some(k) = real_key(&d) else { continue };
        if depth > 32 || !seen.insert(k.clone()) {
            continue;
        }
        out.push(k);
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                if std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir()) {
                    stack.push((e.path(), depth + 1));
                }
            }
        }
    }
    out
}

struct DiskFile {
    rel: String,
    abs: PathBuf,
    real: Option<PathBuf>,
    size: u64,
    mtime: i64,
}

fn scan_dir(root: &Path, dir: &Path, out: &mut Vec<DiskFile>) {
    let mut seen = std::collections::HashSet::new();
    scan_dir_inner(root, dir, out, &mut seen, 0);
}

fn scan_dir_inner(
    root: &Path,
    dir: &Path,
    out: &mut Vec<DiskFile>,
    seen: &mut std::collections::HashSet<std::path::PathBuf>,
    depth: usize,
) {
    if depth > 32 {
        return;
    }
    if let Ok(real) = std::fs::canonicalize(dir)
        && !seen.insert(real)
    {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(meta) = std::fs::metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            scan_dir_inner(root, &p, out, seen, depth + 1);
        } else if meta.is_file() && is_video_file(&p) {
            let Ok(rel) = p.strip_prefix(root) else {
                continue;
            };
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as i64);
            out.push(DiskFile {
                rel,
                real: real_key(&p),
                abs: p,
                size: meta.len(),
                mtime,
            });
        }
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

    fn check_overlap(&self, path: &Path) -> CoreResult<()> {
        let Some(new_root) = real_key(path) else {
            return Ok(());
        };
        let new_dirs = reached_dirs(path);
        for w in self.watched_folders()? {
            let p = Path::new(&w.path);
            let name = folder_name_of(p);
            let Some(root) = real_key(p) else { continue };
            if root == new_root {
                return Err(CoreError::Invalid(format!("{} is already watched", w.path)));
            }
            if reached_dirs(p).iter().any(|d| new_root.starts_with(d)) {
                return Err(CoreError::Invalid(format!(
                    "Already covered by watched folder {name}"
                )));
            }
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
            let mut disk = Vec::new();
            scan_dir(&root, &root, &mut disk);
            let name = folder_name_of(&root);
            for d in disk {
                if let Some(r) = d.real {
                    out.entry(r).or_insert_with(|| name.clone());
                }
            }
        }
        Ok(out)
    }

    /// Warning for a watch whose files are already tracked by an earlier watch.
    pub fn watch_overlap_warning(&self, id: WatchId) -> CoreResult<Option<String>> {
        let claimed = self.claimed_before(id)?;
        if claimed.is_empty() {
            return Ok(None);
        }
        let root = PathBuf::from(self.with_store(|s| self.own_watch(s, id))?.path);
        let mut disk = Vec::new();
        scan_dir(&root, &root, &mut disk);
        Ok(disk
            .iter()
            .find_map(|d| d.real.as_ref().and_then(|r| claimed.get(r)))
            .map(|name| {
                format!(
                    "This folder overlaps watched folder {name}; files tracked there are skipped here. Remove this watch."
                )
            }))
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
        self.emit(ServiceEvent::QueueChanged);
        Ok(())
    }

    /// Stops watching; local files, DriveYT folders and queued jobs are kept.
    pub fn remove_watched_folder(&self, id: WatchId) -> CoreResult<()> {
        self.with_store(|s| {
            self.own_watch(s, id)?;
            s.delete_watch(id)
        })?;
        self.emit(ServiceEvent::QueueChanged);
        Ok(())
    }

    /// Scans every active watched folder; returns the number of jobs enqueued.
    pub fn scan_watched_folders(&self) -> CoreResult<usize> {
        let mut added = 0;
        for w in self.watched_folders()? {
            if !w.paused {
                added += self.scan_watched_folder(w.id)?;
            }
        }
        Ok(added)
    }

    /// A file is enqueued once its size and mtime are unchanged between two scans.
    /// Files already seen with the same size and mtime are never enqueued again.
    pub fn scan_watched_folder(&self, id: WatchId) -> CoreResult<usize> {
        let root_path = PathBuf::from(self.with_store(|s| self.own_watch(s, id))?.path);
        let claimed = self.claimed_before(id)?;
        let mut disk = Vec::new();
        scan_dir(&root_path, &root_path, &mut disk);
        disk.retain(|d| d.real.as_ref().is_none_or(|r| !claimed.contains_key(r)));
        let (added, changed) = self.with_store(|s| {
            let mut w = self.own_watch(s, id)?;
            let jobs: HashMap<JobId, UploadJob> = s
                .list_jobs(self.profile, None)?
                .into_iter()
                .map(|j| (j.id, j))
                .collect();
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
            let mut active_paths: HashSet<&str> = jobs
                .values()
                .filter(|j| !j.is_finished())
                .map(|j| j.path.as_str())
                .collect();
            let mut added = 0;
            for d in &disk {
                let abs = d.abs.to_string_lossy().into_owned();
                let mut row = match rows.remove(&d.rel) {
                    Some(r) => r,
                    None => {
                        let existing = jobs.values().find(|j| {
                            j.path.eq_ignore_ascii_case(&abs)
                                && j.file_size.is_none_or(|sz| sz == d.size)
                        });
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
                    continue;
                }
                if !same {
                    row.size = d.size;
                    row.mtime = d.mtime;
                    s.save_watch_file(&row)?;
                    changed = true;
                    continue;
                }
                if active_paths.contains(abs.as_str()) {
                    continue;
                }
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
                active_paths.insert(d.abs.to_str().unwrap_or_default());
                added += 1;
                changed = true;
            }
            Ok((added, changed))
        })?;
        if added > 0 {
            self.emit(ServiceEvent::FoldersChanged);
        }
        if changed {
            self.emit(ServiceEvent::QueueChanged);
        }
        Ok(added)
    }

    /// Video files of a watched folder: on disk now, plus uploaded files no longer on disk.
    pub fn watched_files(&self, id: WatchId) -> CoreResult<Vec<WatchFileRow>> {
        let (w, rows, jobs, titles) = self.with_store(|s| {
            let w = self.own_watch(s, id)?;
            let rows = s.list_watch_files(id)?;
            let jobs: HashMap<JobId, UploadJob> = s
                .list_jobs(self.profile, None)?
                .into_iter()
                .map(|j| (j.id, j))
                .collect();
            let titles: HashMap<String, String> = rows
                .iter()
                .filter_map(|f| {
                    let vid = f
                        .job_id
                        .and_then(|j| jobs.get(&j))
                        .and_then(|j| j.video_id.clone())
                        .or(f.video_id.clone())?;
                    let t = s.get_video(self.profile, &vid).ok()?.title;
                    Some((vid, t))
                })
                .collect();
            Ok((w, rows, jobs, titles))
        })?;
        let root = PathBuf::from(&w.path);
        let mut disk = Vec::new();
        scan_dir(&root, &root, &mut disk);
        let on_disk: HashMap<String, u64> = disk.into_iter().map(|d| (d.rel, d.size)).collect();
        let mut out = Vec::new();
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
                .and_then(|v| titles.get(v).cloned())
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
        for (rel, size) in &on_disk {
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
        out.sort_by_key(|r| r.rel_path.to_lowercase());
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
}
