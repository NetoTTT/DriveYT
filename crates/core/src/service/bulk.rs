use super::{AppService, ServiceEvent};
use crate::driver::VideoMetadata;
use crate::error::{CoreError, CoreResult};
use crate::models::{FolderId, VideoId, Visibility};
use crate::rate_limit::ActionClass;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkItemResult {
    pub video_id: VideoId,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkReport {
    pub items: Vec<BulkItemResult>,
    /// Non-fatal problem affecting the whole batch (e.g. playlist mirroring failed).
    pub warning: Option<String>,
}

impl BulkReport {
    fn push(&mut self, id: &VideoId, r: CoreResult<()>) {
        self.items.push(BulkItemResult {
            video_id: id.clone(),
            error: r.err().map(|e| e.to_string()),
        });
    }

    pub fn succeeded(&self) -> usize {
        self.items.iter().filter(|i| i.error.is_none()).count()
    }

    pub fn failed(&self) -> usize {
        self.items.len() - self.succeeded()
    }

    pub fn failed_ids(&self) -> Vec<VideoId> {
        self.items
            .iter()
            .filter(|i| i.error.is_some())
            .map(|i| i.video_id.clone())
            .collect()
    }

    pub fn summary(&self, verb: &str) -> String {
        let mut s = format!("{verb}: {} ok, {} failed", self.succeeded(), self.failed());
        if let Some(first) = self.items.iter().find_map(|i| i.error.as_deref()) {
            s.push_str(&format!(" (first error: {first})"));
        }
        if let Some(w) = &self.warning {
            s.push_str(&format!("; {w}"));
        }
        s
    }
}

/// Changes applied video by video through the per-video metadata update. `None` means no change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkEdit {
    pub visibility: Option<Visibility>,
    pub made_for_kids: Option<bool>,
    pub add_to_folder: Option<FolderId>,
}

impl BulkEdit {
    pub fn is_empty(&self) -> bool {
        self.visibility.is_none() && self.made_for_kids.is_none() && self.add_to_folder.is_none()
    }
}

fn halt_reason(e: &CoreError) -> Option<String> {
    match e {
        CoreError::AuthRequired | CoreError::UploadLimit(_) => Some(format!("skipped after: {e}")),
        CoreError::Transient(m) if m.starts_with("rate limited") => {
            Some(format!("skipped after: {m}"))
        }
        _ => None,
    }
}

fn dedup(ids: &[VideoId]) -> Vec<VideoId> {
    let mut seen = std::collections::HashSet::new();
    ids.iter().filter(|v| seen.insert(*v)).cloned().collect()
}

impl AppService {
    async fn finish_folder_bulk(&self, mut report: BulkReport, touched: &[FolderId]) -> BulkReport {
        if report.succeeded() > 0 {
            self.emit(ServiceEvent::FoldersChanged);
            if let Err(e) = self.mirror_folders(touched).await {
                report.warning = Some(e.to_string());
            }
        }
        report
    }

    pub async fn bulk_add_to_folder(
        &self,
        folder: FolderId,
        videos: &[VideoId],
    ) -> CoreResult<BulkReport> {
        self.with_store(|s| self.own_folder(s, folder))?;
        let mut report = BulkReport::default();
        for v in dedup(videos) {
            let r = self.with_store(|s| s.add_to_folder(folder, &v));
            if r.is_ok() {
                self.memberships_changed(std::slice::from_ref(&v));
            }
            report.push(&v, r);
        }
        Ok(self.finish_folder_bulk(report, &[folder]).await)
    }

    pub async fn bulk_remove_from_folder(
        &self,
        folder: FolderId,
        videos: &[VideoId],
    ) -> CoreResult<BulkReport> {
        self.with_store(|s| self.own_folder(s, folder))?;
        let mut report = BulkReport::default();
        for v in dedup(videos) {
            let r = self.with_store(|s| s.remove_from_folder(folder, &v));
            if r.is_ok() {
                self.memberships_changed(std::slice::from_ref(&v));
            }
            report.push(&v, r);
        }
        Ok(self.finish_folder_bulk(report, &[folder]).await)
    }

    /// Moves each video into `to`, removing it from `from` (or from every other folder when `None`).
    pub async fn bulk_move_to_folder(
        &self,
        videos: &[VideoId],
        from: Option<FolderId>,
        to: FolderId,
    ) -> CoreResult<BulkReport> {
        self.with_store(|s| {
            self.own_folder(s, to)?;
            from.map_or(Ok(()), |f| self.own_folder(s, f))
        })?;
        let mut report = BulkReport::default();
        let mut touched = vec![to];
        for v in dedup(videos) {
            let r = self.with_store(|s| {
                let sources = match from {
                    Some(f) => vec![f],
                    None => s.folders_of_video(self.profile, &v)?,
                };
                let mut moved = Vec::new();
                for f in sources.into_iter().filter(|f| *f != to) {
                    s.remove_from_folder(f, &v)?;
                    moved.push(f);
                }
                s.add_to_folder(to, &v)?;
                Ok(moved)
            });
            if r.is_ok() {
                self.memberships_changed(std::slice::from_ref(&v));
            }
            report.push(&v, r.map(|moved| touched.extend(moved)));
        }
        Ok(self.finish_folder_bulk(report, &touched).await)
    }

    /// Changes visibility through `set_metadata`, keeping each video's cached title/description.
    pub async fn bulk_set_visibility(
        &self,
        videos: &[VideoId],
        visibility: Visibility,
    ) -> CoreResult<BulkReport> {
        self.bulk_edit(
            videos,
            &BulkEdit {
                visibility: Some(visibility),
                ..Default::default()
            },
        )
        .await
    }

    /// Applies `edit` one video at a time, like opening and saving each video in Studio.
    /// Stops calling YouTube after auth, upload-limit or rate-limit errors; emits `BulkProgress`.
    pub async fn bulk_edit(&self, videos: &[VideoId], edit: &BulkEdit) -> CoreResult<BulkReport> {
        if edit.is_empty() {
            return Err(CoreError::Invalid("nothing to change".into()));
        }
        if let Some(f) = edit.add_to_folder {
            self.with_store(|s| self.own_folder(s, f))?;
        }
        let ids = dedup(videos);
        let total = ids.len();
        let mut report = BulkReport::default();
        let mut halted: Option<String> = None;
        let mut meta_changed = false;
        let mut folder_changed = false;
        self.emit(ServiceEvent::BulkProgress { done: 0, total });
        for (i, id) in ids.iter().enumerate() {
            let r = match &halted {
                Some(msg) => Err(CoreError::Transient(msg.clone())),
                None => self.edit_one(id, edit).await,
            };
            match &r {
                Ok((m, f)) => {
                    meta_changed |= m;
                    folder_changed |= f;
                }
                Err(e) if halted.is_none() => halted = halt_reason(e),
                Err(_) => {}
            }
            report.push(id, r.map(|_| ()));
            self.emit(ServiceEvent::BulkProgress { done: i + 1, total });
        }
        if meta_changed || folder_changed {
            self.emit(ServiceEvent::VideosChanged);
        }
        if let (true, Some(f)) = (folder_changed, edit.add_to_folder) {
            report = self.finish_folder_bulk(report, &[f]).await;
        }
        Ok(report)
    }

    async fn edit_one(&self, id: &VideoId, edit: &BulkEdit) -> CoreResult<(bool, bool)> {
        let mut video = self.with_store(|s| s.get_video(self.profile, id))?;
        let visibility = edit.visibility.filter(|v| *v != video.visibility);
        let made_for_kids = edit
            .made_for_kids
            .filter(|k| video.made_for_kids != Some(*k));
        let meta_changed = visibility.is_some() || made_for_kids.is_some();
        if meta_changed {
            self.acquire(ActionClass::Write)?;
            let mut meta = VideoMetadata {
                title: video.title.clone(),
                description: video.description.clone(),
                visibility: visibility.unwrap_or(video.visibility),
                made_for_kids,
                tags: None,
            };
            self.keep_marker(id, &mut meta);
            self.driver.set_metadata(id, &meta).await?;
            video.visibility = meta.visibility;
            video.description = meta.description.clone();
            if let Some(t) = meta.tags.clone() {
                video.tags = t;
            }
            if made_for_kids.is_some() {
                video.made_for_kids = made_for_kids;
            }
            self.with_store(|s| s.upsert_videos(self.profile, &[video]))?;
        }
        let mut folder_changed = false;
        if let Some(f) = edit.add_to_folder {
            folder_changed = self.with_store(|s| {
                if s.folders_of_video(self.profile, id)?.contains(&f) {
                    return Ok(false);
                }
                s.add_to_folder(f, id)?;
                Ok(true)
            })?;
            if folder_changed {
                self.memberships_changed(std::slice::from_ref(id));
            }
        }
        Ok((meta_changed, folder_changed))
    }

    /// Permanently deletes videos from the channel, one result per video. Requires `confirmed`.
    pub async fn bulk_delete(&self, videos: &[VideoId], confirmed: bool) -> CoreResult<BulkReport> {
        if !confirmed {
            return Err(CoreError::Invalid(
                "channel deletion requires confirmation".into(),
            ));
        }
        let mut report = BulkReport::default();
        let mut halted: Option<String> = None;
        for id in dedup(videos) {
            if let Some(msg) = &halted {
                report.push(&id, Err(CoreError::Transient(msg.clone())));
                continue;
            }
            let r = self.delete_one(&id).await;
            match &r {
                Err(CoreError::NotImplemented) => {
                    halted = Some("deletion not available in this driver".into())
                }
                Err(e @ CoreError::AuthRequired) => halted = Some(format!("skipped after: {e}")),
                Err(CoreError::Transient(m)) if m.starts_with("rate limited") => {
                    halted = Some(format!("skipped after: {m}"))
                }
                _ => {}
            }
            report.push(&id, r);
        }
        if report.succeeded() > 0 {
            self.emit(ServiceEvent::VideosChanged);
            self.emit(ServiceEvent::FoldersChanged);
        }
        Ok(report)
    }

    async fn delete_one(&self, id: &VideoId) -> CoreResult<()> {
        self.acquire(ActionClass::Delete)?;
        match self.driver.delete_video(id).await {
            Ok(()) | Err(CoreError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        self.with_store(|s| match s.delete_video(self.profile, id) {
            Ok(()) | Err(CoreError::NotFound(_)) => Ok(()),
            Err(e) => Err(e),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{block, env_with, sample};
    use super::*;
    use crate::driver::{MockFailure, MockOp};

    fn ids(v: &[&str]) -> Vec<VideoId> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn bulk_folder_ops_report_per_item() {
        let env = env_with(sample(), "bulk-folder");
        block(env.svc.refresh_videos()).unwrap();
        let a = env.svc.create_folder(None, "A").unwrap();
        let b = env.svc.create_folder(None, "B").unwrap();

        let r = block(env.svc.bulk_add_to_folder(a, &ids(&["a", "b", "c", "a"]))).unwrap();
        assert_eq!((r.succeeded(), r.failed()), (3, 0));
        assert_eq!(
            env.svc.with_store(|s| s.folder_video_ids(a)).unwrap().len(),
            3
        );

        let r = block(env.svc.bulk_move_to_folder(&ids(&["a", "b"]), Some(a), b)).unwrap();
        assert_eq!(r.succeeded(), 2);
        assert_eq!(
            env.svc.with_store(|s| s.folder_video_ids(a)).unwrap(),
            ["c"]
        );
        let mut in_b = env.svc.with_store(|s| s.folder_video_ids(b)).unwrap();
        in_b.sort();
        assert_eq!(in_b, ["a", "b"]);

        let r = block(env.svc.bulk_move_to_folder(&ids(&["c"]), None, b)).unwrap();
        assert_eq!(r.succeeded(), 1);
        assert!(
            env.svc
                .with_store(|s| s.folder_video_ids(a))
                .unwrap()
                .is_empty()
        );

        let r = block(env.svc.bulk_remove_from_folder(b, &ids(&["a", "c"]))).unwrap();
        assert_eq!(r.succeeded(), 2);
        assert_eq!(
            env.svc.with_store(|s| s.folder_video_ids(b)).unwrap(),
            ["b"]
        );

        assert!(block(env.svc.bulk_add_to_folder(9999, &ids(&["a"]))).is_err());
    }

    #[test]
    fn bulk_move_mirrors_linked_playlist_and_warns_on_failure() {
        let env = env_with(sample(), "bulk-mirror");
        block(env.svc.refresh_videos()).unwrap();
        let f = env.svc.create_folder(None, "F").unwrap();
        env.driver.seed_playlist("PL1", "F", &[]);
        block(
            env.svc
                .link_folder_playlist(f, super::super::PlaylistLink::Existing("PL1".into())),
        )
        .unwrap();

        let r = block(env.svc.bulk_add_to_folder(f, &ids(&["a", "b"]))).unwrap();
        assert!(r.warning.is_none());
        let mut pl = env.driver.playlist_videos("PL1").unwrap();
        pl.sort();
        assert_eq!(pl, ["a", "b"]);

        env.driver
            .fail_next(MockOp::AddToPlaylist, MockFailure::Transient);
        let r = block(env.svc.bulk_add_to_folder(f, &ids(&["c"]))).unwrap();
        assert_eq!(r.succeeded(), 1);
        assert!(r.warning.is_some());
    }

    #[test]
    fn bulk_visibility_uses_edit_metadata_per_item() {
        let env = env_with(sample(), "bulk-vis");
        block(env.svc.refresh_videos()).unwrap();
        let r = block(
            env.svc
                .bulk_set_visibility(&ids(&["a", "b", "missing", "c"]), Visibility::Private),
        )
        .unwrap();
        assert_eq!(r.failed_ids(), ["missing"]);
        assert_eq!(r.succeeded(), 3);
        // "b" was already private: no driver call.
        assert_eq!(env.driver.calls(MockOp::Metadata), 2);
        let meta = env.driver.metadata_of("a").unwrap();
        assert_eq!(meta.title, "Alpha trip");
        assert_eq!(meta.visibility, Visibility::Private);
        assert_eq!(env.svc.video("c").unwrap().visibility, Visibility::Private);

        env.driver.fail_next(MockOp::Metadata, MockFailure::Auth);
        let r = block(
            env.svc
                .bulk_set_visibility(&ids(&["a", "c"]), Visibility::Public),
        )
        .unwrap();
        assert_eq!(r.failed(), 2);
        assert_eq!(env.svc.video("a").unwrap().visibility, Visibility::Private);
    }

    #[test]
    fn bulk_edit_applies_per_video_skips_noops_and_reports_progress() {
        let env = env_with(sample(), "bulk-edit");
        block(env.svc.refresh_videos()).unwrap();
        let f = env.svc.create_folder(None, "F").unwrap();
        block(env.svc.bulk_add_to_folder(f, &ids(&["b"]))).unwrap();
        let rx = env.svc.subscribe();
        let edit = BulkEdit {
            visibility: Some(Visibility::Private),
            made_for_kids: Some(false),
            add_to_folder: Some(f),
        };
        let r = block(env.svc.bulk_edit(&ids(&["a", "b", "missing"]), &edit)).unwrap();
        assert_eq!(r.failed_ids(), ["missing"]);
        assert_eq!(env.driver.calls(MockOp::Metadata), 2);
        let meta = env.driver.metadata_of("b").unwrap();
        assert_eq!(meta.visibility, Visibility::Private);
        assert_eq!(meta.made_for_kids, Some(false));
        assert_eq!(env.svc.video("a").unwrap().made_for_kids, Some(false));
        let mut in_f = env.svc.with_store(|s| s.folder_video_ids(f)).unwrap();
        in_f.sort();
        assert_eq!(in_f, ["a", "b"]);
        let progress: Vec<_> = rx
            .try_iter()
            .filter_map(|e| match e {
                ServiceEvent::BulkProgress { done, total } => Some((done, total)),
                _ => None,
            })
            .collect();
        assert_eq!(progress, [(0, 3), (1, 3), (2, 3), (3, 3)]);

        let r = block(env.svc.bulk_edit(&ids(&["a", "b"]), &edit)).unwrap();
        assert_eq!(r.succeeded(), 2);
        assert_eq!(env.driver.calls(MockOp::Metadata), 2);

        let kids = BulkEdit {
            made_for_kids: Some(true),
            ..Default::default()
        };
        env.driver.fail_next(MockOp::Metadata, MockFailure::Auth);
        let r = block(env.svc.bulk_edit(&ids(&["a", "b", "c"]), &kids)).unwrap();
        assert_eq!(r.failed(), 3);
        assert_eq!(env.driver.calls(MockOp::Metadata), 3);
        assert_eq!(env.svc.video("b").unwrap().made_for_kids, Some(false));

        assert!(block(env.svc.bulk_edit(&ids(&["a"]), &BulkEdit::default())).is_err());
    }

    #[test]
    fn bulk_delete_confirms_and_reports_each() {
        let env = env_with(sample(), "bulk-del");
        block(env.svc.refresh_videos()).unwrap();
        let f = env.svc.create_folder(None, "F").unwrap();
        block(env.svc.bulk_add_to_folder(f, &ids(&["a", "b", "c"]))).unwrap();
        assert!(block(env.svc.bulk_delete(&ids(&["a"]), false)).is_err());

        env.driver.fail_next(MockOp::Delete, MockFailure::Transient);
        let r = block(env.svc.bulk_delete(&ids(&["a", "b", "zz"]), true)).unwrap();
        assert_eq!(r.failed_ids(), ["a"]);
        assert_eq!(r.succeeded(), 2);
        assert!(env.svc.video("a").is_ok());
        assert!(env.svc.video("b").is_err());
        let mut left = env.svc.with_store(|s| s.folder_video_ids(f)).unwrap();
        left.sort();
        assert_eq!(left, ["a", "c"]);
    }
}
