//! Folder persistence on the channel: the tree in "DriveYT index" playlists, memberships in
//! each video's marker. Sync rule: the channel index adds folders the database does not know
//! unless the local tree has unsaved changes (then the local tree wins and overwrites the index).
//! Video memberships follow the channel marker unless the video has a pending local save.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering;

use super::{AppService, ServiceEvent, validate_title_description};
use crate::driver::VideoMetadata;
use crate::error::{CoreError, CoreResult};
use crate::folder_index::{self, IndexEntry};
use crate::folders::flatten_tree;
use crate::identity::{self, Marker};
use crate::models::{FolderId, Timestamp, Video, VideoId, Visibility};
use crate::rate_limit::ActionClass;
use crate::store::{IndexPlaylist, Store, VideoQuery};

pub const INDEX_DEBOUNCE_SECS: i64 = 10;
pub const PERSIST_RETRY_SECS: i64 = 60;

#[derive(Debug, Default)]
pub(super) struct PersistRt {
    generation: u64,
    retry_at: Option<Timestamp>,
    last_error: Option<String>,
    last_status: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersistStatus {
    pub pending_markers: u64,
    pub index_pending: bool,
    pub error: Option<String>,
}

impl PersistStatus {
    pub fn text(&self) -> Option<String> {
        if let Some(e) = &self.error {
            return Some(format!("Saving folders failed, will retry: {e}"));
        }
        match (self.pending_markers, self.index_pending) {
            (0, false) => None,
            (0, true) => Some("Saving folder tree...".into()),
            (n, _) => Some(format!("Saving folders: {n} video(s) left")),
        }
    }
}

fn is_rate_limited(e: &CoreError) -> bool {
    matches!(e, CoreError::Transient(m) if m.starts_with("rate limited"))
}

impl AppService {
    fn persist_rt(&self) -> std::sync::MutexGuard<'_, PersistRt> {
        self.persist.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a tree change; the index is rewritten after the debounce.
    pub(super) fn index_changed(&self) {
        self.persist_rt().generation += 1;
        let _ = self.with_store(|s| s.mark_index_dirty(self.profile, self.clock.now()));
    }

    /// Queues marker saves for videos whose memberships changed.
    pub(super) fn memberships_changed(&self, videos: &[VideoId]) {
        if !videos.is_empty() {
            let _ = self.with_store(|s| s.queue_markers(self.profile, videos));
        }
    }

    pub fn persist_status(&self) -> PersistStatus {
        let (pending_markers, index_pending) = self
            .with_store(|s| {
                Ok((
                    s.pending_marker_count(self.profile)?,
                    s.index_dirty_at(self.profile)?.is_some(),
                ))
            })
            .unwrap_or_default();
        PersistStatus {
            pending_markers,
            index_pending,
            error: self.persist_rt().last_error.clone(),
        }
    }

    fn emit_persist_status(&self) {
        let text = self.persist_status().text();
        let changed = {
            let mut rt = self.persist_rt();
            let changed = rt.last_status != text;
            rt.last_status = text.clone();
            changed
        };
        if changed {
            self.emit(ServiceEvent::PersistStatus(
                text.unwrap_or_else(|| "Folders saved".into()),
            ));
        }
    }

    fn persist_failed(&self, e: &CoreError) {
        {
            let mut rt = self.persist_rt();
            rt.retry_at = Some(self.clock.now() + PERSIST_RETRY_SECS);
            rt.last_error = Some(e.to_string());
        }
        self.emit_persist_status();
    }

    /// One step of background folder persistence: the debounced index write, then one marker save.
    pub async fn run_persist_tick(&self) -> CoreResult<usize> {
        let now = self.clock.now();
        if self.persist_rt().retry_at.is_some_and(|at| at > now) {
            return Ok(0);
        }
        let mut work = 0;
        let dirty = self.with_store(|s| s.index_dirty_at(self.profile))?;
        if let Some(at) = dirty
            && now - at >= INDEX_DEBOUNCE_SECS
            && self.index_synced.load(Ordering::SeqCst)
        {
            match self.save_folder_index().await {
                Ok(()) => work += 1,
                Err(e) if is_rate_limited(&e) => return Ok(work),
                Err(e) => {
                    self.persist_failed(&e);
                    return Err(e);
                }
            }
        }
        let next = self.with_store(|s| s.pending_markers(self.profile, 1))?;
        if let Some((video, seq)) = next.into_iter().next() {
            match self.save_marker(&video).await {
                Ok(()) | Err(CoreError::NotFound(_)) => {
                    self.with_store(|s| s.finish_marker(self.profile, &video, seq))?;
                    work += 1;
                }
                Err(e) if is_rate_limited(&e) => {}
                Err(e @ CoreError::Invalid(_)) => {
                    self.with_store(|s| s.finish_marker(self.profile, &video, seq))?;
                    self.emit(ServiceEvent::Error(format!(
                        "Could not save folders of video {video}: {e}"
                    )));
                    work += 1;
                }
                Err(e) => {
                    self.persist_failed(&e);
                    return Err(e);
                }
            }
        }
        if work > 0 {
            self.persist_rt().last_error = None;
            self.emit_persist_status();
        }
        Ok(work)
    }

    fn desired_marker(&self, s: &Store, video: &Video) -> CoreResult<Option<Marker>> {
        let keys = s.folder_keys(self.profile)?;
        let mut folders: Vec<&String> = s
            .folders_of_video(self.profile, &video.id)?
            .iter()
            .filter_map(|f| keys.get(f))
            .collect();
        folders.sort_by_key(|k| folder_index::decode_key(k));
        folders.dedup();
        let folders: Vec<String> = folders.into_iter().cloned().collect();
        let cid = video.content_id.as_deref();
        Ok((cid.is_some() || !folders.is_empty()).then(|| Marker::new(cid, &folders)))
    }

    /// Re-appends the current marker (content id and folders) to a description being saved.
    pub(crate) fn keep_marker(&self, id: &str, meta: &mut VideoMetadata) {
        let Ok((cached, Some(marker))) = self.with_store(|s| {
            let v = s.get_video(self.profile, id)?;
            let m = self.desired_marker(s, &v)?;
            Ok((v, m))
        }) else {
            return;
        };
        meta.description = identity::with_marker_of(&meta.description, Some(&marker));
        if meta.tags.is_none()
            && !cached.tags.is_empty()
            && identity::marker_from_tags(&cached.tags).as_ref() != Some(&marker)
        {
            meta.tags = Some(identity::with_marker_tag_of(&cached.tags, Some(&marker)));
        }
    }

    /// Writes the video's current memberships into its description line and tag.
    pub async fn save_marker(&self, id: &str) -> CoreResult<()> {
        let (mut video, marker) = self.with_store(|s| {
            let v = s.get_video(self.profile, id)?;
            let m = self.desired_marker(s, &v)?;
            Ok((v, m))
        })?;
        if video.tags.is_empty() {
            self.acquire(ActionClass::Read)?;
            let full = self.driver.get_video(&video.id).await?;
            video.tags = full.tags;
            if !full.description.is_empty() {
                video.description = full.description;
            }
        }
        let description = identity::with_marker_of(&video.description, marker.as_ref());
        let tags = identity::with_marker_tag_of(&video.tags, marker.as_ref());
        if description == video.description && tags == video.tags {
            return Ok(());
        }
        validate_title_description(&video.title, &description)?;
        self.acquire(ActionClass::Write)?;
        let meta = VideoMetadata {
            title: video.title.clone(),
            description,
            visibility: video.visibility,
            made_for_kids: None,
            tags: Some(tags),
        };
        self.driver.set_metadata(&video.id, &meta).await?;
        self.with_store(|s| {
            let mut v = s.get_video(self.profile, id)?;
            v.description = meta.description.clone();
            v.tags = meta.tags.clone().unwrap_or_default();
            s.upsert_videos(self.profile, &[v])
        })
    }

    fn index_entries(&self, s: &Store) -> CoreResult<Vec<IndexEntry>> {
        let keys = s.folder_keys(self.profile)?;
        Ok(flatten_tree(&s.list_folders(self.profile)?)
            .into_iter()
            .filter_map(|n| {
                Some(IndexEntry {
                    depth: n.depth as usize,
                    key: keys.get(&n.id)?.clone(),
                    name: n.name,
                })
            })
            .collect())
    }

    /// Rewrites the index playlists: creates missing parts, updates changed ones, deletes extras.
    pub async fn save_folder_index(&self) -> CoreResult<()> {
        let generation = self.persist_rt().generation;
        let (entries, known) =
            self.with_store(|s| Ok((self.index_entries(s)?, s.index_playlists(self.profile)?)))?;
        let parts = folder_index::encode(&entries);
        let mut state: BTreeMap<usize, IndexPlaylist> =
            known.into_iter().map(|p| (p.part, p)).collect();
        let save = |state: &BTreeMap<usize, IndexPlaylist>| {
            let list: Vec<IndexPlaylist> = state.values().cloned().collect();
            self.with_store(|s| s.set_index_playlists(self.profile, &list))
        };
        for (i, text) in parts.iter().enumerate() {
            let part = i + 1;
            if let Some(p) = state.get(&part) {
                if p.description.as_deref() == Some(text.as_str()) {
                    continue;
                }
                self.acquire(ActionClass::Write)?;
                match self
                    .driver
                    .set_playlist_description(&p.playlist_id, text)
                    .await
                {
                    Ok(()) => {
                        state.insert(
                            part,
                            IndexPlaylist {
                                description: Some(text.clone()),
                                ..p.clone()
                            },
                        );
                        save(&state)?;
                        continue;
                    }
                    Err(CoreError::NotFound(_)) => {
                        state.remove(&part);
                        save(&state)?;
                    }
                    Err(e) => return Err(e),
                }
            }
            self.acquire(ActionClass::Write)?;
            let id = self
                .driver
                .create_playlist(&folder_index::part_title(part), Visibility::Private, &[])
                .await?;
            state.insert(
                part,
                IndexPlaylist {
                    part,
                    playlist_id: id.clone(),
                    description: None,
                },
            );
            save(&state)?;
            self.acquire(ActionClass::Write)?;
            self.driver.set_playlist_description(&id, text).await?;
            state.insert(
                part,
                IndexPlaylist {
                    part,
                    playlist_id: id,
                    description: Some(text.clone()),
                },
            );
            save(&state)?;
        }
        let extras: Vec<IndexPlaylist> = state
            .values()
            .filter(|p| p.part > parts.len())
            .cloned()
            .collect();
        for p in extras {
            self.acquire(ActionClass::Delete)?;
            match self.driver.delete_playlist(&p.playlist_id).await {
                Ok(()) | Err(CoreError::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
            state.remove(&p.part);
            save(&state)?;
        }
        if self.persist_rt().generation == generation {
            self.with_store(|s| s.clear_index_dirty(self.profile))?;
        }
        Ok(())
    }

    /// Reads the index playlists and video markers after a refresh and merges them locally.
    pub async fn sync_folders_from_channel(&self) -> CoreResult<()> {
        let lists = self.list_playlists().await?;
        let mut index: Vec<_> = lists
            .into_iter()
            .filter(|p| folder_index::is_index_title(&p.title))
            .collect();
        index.sort_by(|a, b| a.id.cmp(&b.id));
        let entries = folder_index::decode(
            &index
                .iter()
                .filter_map(|p| p.description.clone())
                .collect::<Vec<_>>(),
        );
        let mut by_part: BTreeMap<usize, IndexPlaylist> = BTreeMap::new();
        let mut extra = Vec::new();
        for p in &index {
            let part = p
                .title
                .strip_prefix(folder_index::TITLE)
                .and_then(|r| r.trim().parse().ok())
                .unwrap_or(1);
            let ip = IndexPlaylist {
                part,
                playlist_id: p.id.clone(),
                description: p.description.clone(),
            };
            match by_part.entry(part) {
                std::collections::btree_map::Entry::Occupied(_) => extra.push(ip),
                std::collections::btree_map::Entry::Vacant(e) => {
                    e.insert(ip);
                }
            }
        }
        let first_extra = by_part.keys().max().copied().unwrap_or(0) + 1;
        for (part, mut ip) in (first_extra..).zip(extra) {
            ip.part = part;
            by_part.insert(part, ip);
        }
        let no_index = index.is_empty();
        let changed = self.with_store(|s| {
            let list: Vec<IndexPlaylist> = by_part.into_values().collect();
            s.set_index_playlists(self.profile, &list)?;
            let local = s.list_folders(self.profile)?;
            let dirty = s.index_dirty_at(self.profile)?.is_some();
            let mut by_key: HashMap<String, FolderId> = s
                .folder_keys(self.profile)?
                .into_iter()
                .map(|(id, k)| (k, id))
                .collect();
            let mut changed = false;
            if let Some(entries) = &entries
                && (local.is_empty() || !dirty)
            {
                for (key, parent, name) in folder_index::with_parents(entries) {
                    if by_key.contains_key(&key) {
                        continue;
                    }
                    let parent_id = parent.and_then(|p| by_key.get(&p).copied());
                    let f = s.create_folder_with_key(self.profile, parent_id, &name, &key)?;
                    by_key.insert(key, f.id);
                    changed = true;
                }
            }
            let mut unsaved = Vec::new();
            for v in s.list_videos(self.profile, &VideoQuery::default())? {
                if s.is_marker_pending(self.profile, &v.id)? {
                    continue;
                }
                let marker = identity::parse_full_marker(&v.tags, &v.description);
                let Some(keys) = marker.and_then(|m| m.folders) else {
                    if no_index && !s.folders_of_video(self.profile, &v.id)?.is_empty() {
                        unsaved.push(v.id);
                    }
                    continue;
                };
                let mut ids: Vec<FolderId> =
                    keys.iter().filter_map(|k| by_key.get(k).copied()).collect();
                ids.sort();
                ids.dedup();
                let mut current = s.folders_of_video(self.profile, &v.id)?;
                current.sort();
                if current != ids {
                    s.set_video_folders(self.profile, &v.id, &ids)?;
                    changed = true;
                }
            }
            if no_index && !local.is_empty() {
                s.mark_index_dirty(self.profile, 0)?;
                s.queue_markers(self.profile, &unsaved)?;
            }
            Ok(changed)
        })?;
        self.index_synced.store(true, Ordering::SeqCst);
        if changed {
            self.emit(ServiceEvent::FoldersChanged);
            self.emit(ServiceEvent::VideosChanged);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{TestClock, block};
    use super::*;
    use crate::driver::{MockDriver, MockOp};
    use crate::queue::{QueueConfig, RealFs};
    use std::sync::atomic::AtomicI64;
    use std::sync::{Arc, Mutex};

    fn video(id: &str) -> Video {
        Video {
            id: id.into(),
            title: format!("Video {id}"),
            description: format!("About {id}"),
            tags: vec!["keep".into()],
            ..Default::default()
        }
    }

    struct World {
        driver: Arc<MockDriver>,
        clock: Arc<TestClock>,
    }

    impl World {
        fn new(ids: &[&str]) -> Self {
            let mut d = MockDriver::default();
            d.videos = ids.iter().map(|i| video(i)).collect();
            Self {
                driver: Arc::new(d),
                clock: Arc::new(TestClock(AtomicI64::new(1_000_000))),
            }
        }

        fn service(&self) -> AppService {
            let store = Store::open_in_memory().unwrap();
            let profile = store.create_profile("p", None).unwrap().id;
            let svc = AppService::with_parts(
                profile,
                Arc::new(Mutex::new(store)),
                self.driver.clone(),
                Arc::new(RealFs),
                self.clock.clone(),
                QueueConfig::default(),
            );
            block(svc.refresh_videos()).unwrap();
            svc
        }

        /// Runs persistence ticks, advancing the clock, until nothing is pending.
        fn settle(&self, svc: &AppService) {
            for _ in 0..500 {
                self.clock.0.fetch_add(30, Ordering::SeqCst);
                let _ = block(svc.run_persist_tick());
                let st = svc.persist_status();
                if st.pending_markers == 0 && !st.index_pending {
                    return;
                }
            }
            panic!("persistence did not settle: {:?}", svc.persist_status());
        }

        fn index_playlists(&self) -> Vec<crate::driver::PlaylistInfo> {
            self.driver
                .playlists()
                .into_iter()
                .filter(|p| folder_index::is_index_title(&p.title))
                .collect()
        }
    }

    type Snapshot = (Vec<(String, u32)>, Vec<(String, String)>);

    fn snapshot(svc: &AppService) -> Snapshot {
        let tree = svc.folder_tree().unwrap();
        let paths: HashMap<FolderId, String> =
            tree.iter().map(|n| (n.id, n.path.clone())).collect();
        let mut members: Vec<(String, String)> = svc
            .with_store(|s| s.folder_memberships(svc.profile))
            .unwrap()
            .into_iter()
            .map(|(f, v)| (paths[&f].clone(), v))
            .collect();
        members.sort();
        (
            tree.into_iter().map(|n| (n.path, n.depth)).collect(),
            members,
        )
    }

    fn ids(v: &[&str]) -> Vec<VideoId> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn fresh_store_rebuild_equals_original_tree_and_memberships() {
        let w = World::new(&["a", "b", "c", "d"]);
        let svc = w.service();
        let games = svc.create_folder(None, "Games").unwrap();
        let clips = svc.create_folder(Some(games), "Clips\nnew").unwrap();
        let best = svc.create_folder(Some(clips), "Best \\ of <all>").unwrap();
        let music = svc.create_folder(None, "Música").unwrap();
        block(svc.bulk_add_to_folder(clips, &ids(&["a", "b"]))).unwrap();
        block(svc.bulk_add_to_folder(best, &ids(&["b"]))).unwrap();
        block(svc.bulk_move_to_folder(&ids(&["c"]), None, music)).unwrap();
        w.settle(&svc);
        let meta = w.driver.metadata_of("b").unwrap();
        assert!(meta.description.starts_with("About b\n\ndyt:-."));
        assert_eq!(identity::strip_marker(&meta.description), "About b");
        let tags = meta.tags.unwrap();
        assert_eq!(tags[0], "keep");
        assert!(tags[1].starts_with("dyt-."));
        assert!(w.driver.metadata_of("d").is_none());
        assert_eq!(w.index_playlists().len(), 1);
        let original = snapshot(&svc);

        let fresh = w.service();
        assert_eq!(snapshot(&fresh), original);
        let keys = |s: &AppService| {
            let mut k: Vec<String> = s
                .with_store(|st| st.folder_keys(s.profile))
                .unwrap()
                .into_values()
                .collect();
            k.sort();
            k
        };
        assert_eq!(keys(&fresh), keys(&svc));
        let e = fresh.create_folder(None, "After").unwrap();
        let k = fresh.with_store(|s| s.folder_keys(fresh.profile)).unwrap();
        assert_eq!(k[&e], "4");
        assert_eq!(fresh.persist_status().pending_markers, 0);
    }

    #[test]
    fn rename_and_folder_move_touch_only_the_index() {
        let w = World::new(&["a", "b"]);
        let svc = w.service();
        let a = svc.create_folder(None, "A").unwrap();
        let b = svc.create_folder(None, "B").unwrap();
        block(svc.bulk_add_to_folder(a, &ids(&["a", "b"]))).unwrap();
        w.settle(&svc);
        let writes = w.driver.calls(MockOp::Metadata);
        let edits = w.driver.calls(MockOp::SetPlaylistDescription);
        svc.rename_folder(a, "Renamed").unwrap();
        svc.move_folder(b, Some(a)).unwrap();
        assert_eq!(block(svc.run_persist_tick()).unwrap(), 0, "debounced");
        w.settle(&svc);
        assert_eq!(w.driver.calls(MockOp::Metadata), writes);
        assert_eq!(w.driver.calls(MockOp::SetPlaylistDescription), edits + 1);
        let fresh = w.service();
        assert_eq!(snapshot(&fresh), snapshot(&svc));
    }

    #[test]
    fn moving_videos_edits_only_moved_videos_and_coalesces() {
        let w = World::new(&["a", "b", "c"]);
        let svc = w.service();
        let a = svc.create_folder(None, "A").unwrap();
        let b = svc.create_folder(None, "B").unwrap();
        block(svc.bulk_add_to_folder(a, &ids(&["a", "b", "c"]))).unwrap();
        w.settle(&svc);
        let before = w.driver.calls(MockOp::Metadata);
        block(svc.bulk_move_to_folder(&ids(&["b"]), Some(a), b)).unwrap();
        block(svc.bulk_move_to_folder(&ids(&["b"]), Some(b), a)).unwrap();
        block(svc.bulk_move_to_folder(&ids(&["b"]), Some(a), b)).unwrap();
        assert_eq!(svc.persist_status().pending_markers, 1);
        w.settle(&svc);
        assert_eq!(w.driver.calls(MockOp::Metadata), before + 1);
        let keys = svc.with_store(|s| s.folder_keys(svc.profile)).unwrap();
        let m = identity::marker_from_description(&w.driver.metadata_of("b").unwrap().description)
            .unwrap();
        assert_eq!(m.folders, Some(vec![keys[&b].clone()]));

        block(svc.bulk_add_to_folder(a, &ids(&["b"]))).unwrap();
        w.settle(&svc);
        let m =
            identity::marker_from_tags(&w.driver.metadata_of("b").unwrap().tags.unwrap()).unwrap();
        assert_eq!(m.folders, Some(vec![keys[&a].clone(), keys[&b].clone()]));
        let fresh = w.service();
        assert_eq!(snapshot(&fresh), snapshot(&svc));
    }

    #[test]
    fn deleting_a_folder_clears_it_from_video_markers() {
        let w = World::new(&["a", "b"]);
        let svc = w.service();
        let a = svc.create_folder(None, "A").unwrap();
        let sub = svc.create_folder(Some(a), "Sub").unwrap();
        block(svc.bulk_add_to_folder(sub, &ids(&["a"]))).unwrap();
        w.settle(&svc);
        svc.delete_folder(a).unwrap();
        assert_eq!(svc.persist_status().pending_markers, 1);
        w.settle(&svc);
        let m = identity::marker_from_description(&w.driver.metadata_of("a").unwrap().description);
        assert_eq!(m, None, "marker without content id or folders is removed");
        assert_eq!(
            w.driver.metadata_of("a").unwrap().tags,
            Some(vec!["keep".into()])
        );
        let fresh = w.service();
        assert!(fresh.folder_tree().unwrap().is_empty());
        assert_eq!(snapshot(&fresh), snapshot(&svc));
    }

    #[test]
    fn spill_creates_second_index_playlist_and_shrink_deletes_it() {
        let w = World::new(&[]);
        let svc = w.service();
        let mut created = Vec::new();
        for i in 0..400u32 {
            let name = format!("F{i} {}", &blake3::hash(&i.to_le_bytes()).to_hex()[..24]);
            created.push(svc.create_folder(None, &name).unwrap());
        }
        w.settle(&svc);
        let idx = w.index_playlists();
        assert!(idx.len() >= 2, "{}", idx.len());
        assert!(idx.iter().any(|p| p.title == "DriveYT index 2"));
        assert!(idx.iter().all(|p| p.visibility == Visibility::Private));
        let fresh = w.service();
        assert_eq!(snapshot(&fresh), snapshot(&svc));

        for f in &created[10..] {
            svc.delete_folder(*f).unwrap();
        }
        w.settle(&svc);
        let idx = w.index_playlists();
        assert_eq!(idx.len(), 1);
        assert_eq!(idx[0].title, "DriveYT index");
        let fresh = w.service();
        assert_eq!(fresh.folder_tree().unwrap().len(), 10);
    }

    #[test]
    fn channel_index_adds_unknown_folders_unless_local_changes_are_pending() {
        let w = World::new(&["a"]);
        let svc = w.service();
        let a = svc.create_folder(None, "A").unwrap();
        block(svc.bulk_add_to_folder(a, &ids(&["a"]))).unwrap();
        w.settle(&svc);
        let other = w.service();
        other.create_folder(None, "From other machine").unwrap();
        w.settle(&other);

        svc.create_folder(None, "Local only").unwrap();
        block(svc.refresh_videos()).unwrap();
        assert_eq!(
            svc.folder_tree().unwrap().len(),
            2,
            "pending local tree wins"
        );
        w.settle(&svc);
        block(svc.refresh_videos()).unwrap();
        let names: Vec<String> = svc
            .folder_tree()
            .unwrap()
            .into_iter()
            .map(|n| n.name)
            .collect();
        assert_eq!(names, vec!["A", "Local only"]);
    }

    #[test]
    fn existing_install_without_index_uploads_tree_and_markers() {
        let w = World::new(&["a", "b"]);
        let svc = w.service();
        let f = svc
            .with_store(|s| s.create_folder(svc.profile, None, "Old"))
            .unwrap();
        svc.with_store(|s| s.add_to_folder(f.id, "a")).unwrap();
        block(svc.refresh_videos()).unwrap();
        let st = svc.persist_status();
        assert!(st.index_pending);
        assert_eq!(st.pending_markers, 1);
        w.settle(&svc);
        assert_eq!(w.index_playlists().len(), 1);
        let fresh = w.service();
        assert_eq!(snapshot(&fresh), snapshot(&svc));
    }

    #[test]
    fn failures_are_retried_later_and_reported() {
        let w = World::new(&["a"]);
        let svc = w.service();
        let rx = svc.subscribe();
        let a = svc.create_folder(None, "A").unwrap();
        block(svc.bulk_add_to_folder(a, &ids(&["a"]))).unwrap();
        w.driver
            .fail_next(MockOp::Metadata, crate::driver::MockFailure::Transient);
        w.clock.0.fetch_add(1, Ordering::SeqCst);
        assert!(block(svc.run_persist_tick()).is_err());
        assert!(svc.persist_status().error.is_some());
        assert_eq!(block(svc.run_persist_tick()).unwrap(), 0, "backing off");
        w.settle(&svc);
        assert!(svc.persist_status().error.is_none());
        let texts: Vec<String> = rx
            .try_iter()
            .filter_map(|e| match e {
                ServiceEvent::PersistStatus(t) => Some(t),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t.contains("will retry")), "{texts:?}");
        assert_eq!(texts.last().map(String::as_str), Some("Folders saved"));
    }
}
