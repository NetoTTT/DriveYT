use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::folders::FolderNode;
use crate::models::{UploadState, Visibility};
use crate::service::{
    BulkEdit, BulkReport, JobRow, UploadLimit, WatchCounts, WatchFileRow, WatchFileStatus,
};
use crate::store::VideoSort;

pub const VISIBILITIES: [Visibility; 3] = [
    Visibility::Private,
    Visibility::Unlisted,
    Visibility::Public,
];

pub const SORTS: [VideoSort; 5] = [
    VideoSort::PublishedDesc,
    VideoSort::PublishedAsc,
    VideoSort::TitleAsc,
    VideoSort::TitleDesc,
    VideoSort::ViewsDesc,
];

pub fn visibility_at(i: i32) -> Visibility {
    usize::try_from(i)
        .ok()
        .and_then(|i| VISIBILITIES.get(i).copied())
        .unwrap_or_default()
}

pub fn visibility_index(v: Visibility) -> i32 {
    VISIBILITIES.iter().position(|x| *x == v).unwrap_or(0) as i32
}

pub fn sort_at(i: i32) -> VideoSort {
    usize::try_from(i)
        .ok()
        .and_then(|i| SORTS.get(i).copied())
        .unwrap_or_default()
}

/// Visibility filter combo: index 0 means "any", the rest map onto `VISIBILITIES`.
pub fn visibility_filter_at(i: i32) -> Option<Visibility> {
    (i > 0).then(|| visibility_at(i - 1))
}

pub fn clamp_page(requested: i32) -> u32 {
    requested.max(0) as u32
}

pub fn folder_at(folder_ids: &[i64], index: i32) -> Option<i64> {
    usize::try_from(index)
        .ok()
        .and_then(|i| folder_ids.get(i).copied())
}

/// Sidebar id for the "All videos" row.
pub const ALL_VIDEOS_ID: i32 = -1;
/// Sidebar id for the "Unfiled" virtual row.
pub const UNFILED_ID: i32 = -2;

/// Maps a sidebar selection id to `(folder_id, unfiled)` filter values.
pub fn folder_scope(id: i32) -> (Option<i64>, bool) {
    match id {
        UNFILED_ID => (None, true),
        i if i >= 0 => (Some(i as i64), false),
        _ => (None, false),
    }
}

/// New parent for a folder dropped on a sidebar row: a folder, "All videos" (root), or nothing.
pub fn folder_drop_parent(dragged: i64, target: i32) -> Option<Option<i64>> {
    match target {
        ALL_VIDEOS_ID => Some(None),
        t if t >= 0 && t as i64 != dragged => Some(Some(t as i64)),
        _ => None,
    }
}

/// Folder label with direct and recursive video counts.
pub fn folder_label(name: &str, direct: u64, total: u64) -> String {
    if direct == total {
        format!("{name} ({direct})")
    } else {
        format!("{name} ({direct}/{total})")
    }
}

/// Job folder combo: index 0 is "(no folder)", index n maps to `folder_ids[n - 1]`.
pub fn job_folder_at(folder_ids: &[i64], index: i32) -> Option<i64> {
    folder_at(folder_ids, index - 1)
}

pub fn job_folder_index(folder_ids: &[i64], folder_id: Option<i64>) -> i32 {
    folder_id
        .and_then(|f| folder_ids.iter().position(|x| *x == f))
        .map_or(0, |i| i as i32 + 1)
}

/// Audience combo in the bulk edit dialog: 0 no change, 1 not made for kids, 2 made for kids.
pub fn audience_change_at(i: i32) -> Option<bool> {
    match i {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// Builds the bulk edit from the dialog combos; visibility and folder index 0 mean no change.
pub fn bulk_edit_from(folder_ids: &[i64], visibility: i32, audience: i32, folder: i32) -> BulkEdit {
    BulkEdit {
        visibility: visibility_filter_at(visibility),
        made_for_kids: audience_change_at(audience),
        add_to_folder: job_folder_at(folder_ids, folder),
    }
}

pub fn bulk_progress_text(done: usize, total: usize) -> String {
    format!("{done} / {total}")
}

/// Result lines for the bulk edit dialog: a summary, then one line per failed video.
pub fn bulk_result_lines(report: &BulkReport, title_of: impl Fn(&str) -> String) -> Vec<String> {
    let mut lines = vec![format!(
        "{} updated, {} failed",
        report.succeeded(),
        report.failed()
    )];
    lines.extend(report.items.iter().filter_map(|i| {
        i.error
            .as_ref()
            .map(|e| format!("{}: {e}", title_of(&i.video_id)))
    }));
    if let Some(w) = &report.warning {
        lines.push(w.clone());
    }
    lines
}

pub fn page_all_checked(page_ids: &[String], checked: &BTreeSet<String>) -> bool {
    !page_ids.is_empty() && page_ids.iter().all(|id| checked.contains(id))
}

pub fn apply_checked(checked: &mut BTreeSet<String>, ids: &[String], on: bool) {
    for id in ids {
        if on {
            checked.insert(id.clone());
        } else {
            checked.remove(id);
        }
    }
}

/// Drops every id that no longer exists in `kept` from the selection state.
pub fn prune_selection(
    kept: &BTreeSet<String>,
    checked: &mut BTreeSet<String>,
    selected: &mut Option<String>,
    drag_ids: &mut Vec<String>,
) {
    checked.retain(|id| kept.contains(id));
    if selected.as_ref().is_some_and(|id| !kept.contains(id)) {
        *selected = None;
    }
    drag_ids.retain(|id| kept.contains(id));
}

/// Dragging a checked video drags the whole selection; otherwise just that video.
pub fn drag_ids_for(checked: &BTreeSet<String>, id: &str) -> Vec<String> {
    if checked.contains(id) {
        checked.iter().cloned().collect()
    } else {
        vec![id.to_string()]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropAction {
    Add { to: i64 },
    Move { from: i64, to: i64 },
}

/// Dropping videos on a folder moves them out of the current folder, or adds them
/// when viewing all videos or when Ctrl (copy) is held. Dropping on the current folder is a no-op.
pub fn drop_action(
    has_ids: bool,
    target: i32,
    current: Option<i64>,
    copy: bool,
) -> Option<DropAction> {
    if !has_ids || target < 0 {
        return None;
    }
    let to = target as i64;
    match current {
        Some(from) if from == to => None,
        Some(from) if !copy => Some(DropAction::Move { from, to }),
        _ => Some(DropAction::Add { to }),
    }
}

/// Records a dropped path; returns true when it starts a new batch (schedule a flush).
pub fn push_dropped(batch: &mut Vec<PathBuf>, path: PathBuf) -> bool {
    batch.push(path);
    batch.len() == 1
}

/// Whether a dropped batch should be enqueued recursively (any directory present).
pub fn batch_is_recursive(files: &[PathBuf], is_dir: impl Fn(&Path) -> bool) -> bool {
    files.iter().any(|p| is_dir(p))
}

pub fn date_text(ts: Option<i64>) -> String {
    let Some(ts) = ts else { return String::new() };
    let days = ts.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn watch_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}")
}

pub fn studio_edit_url(video_id: &str) -> String {
    format!("https://studio.youtube.com/video/{video_id}/edit")
}

/// Accepts only plain YouTube video ids, so a URL built from one is safe to hand to the OS.
pub fn is_video_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobGroup {
    Active,
    Done,
    Failed,
}

pub fn job_group(j: &JobRow) -> JobGroup {
    match j.state {
        UploadState::Failed | UploadState::BlockedAuth | UploadState::BlockedLimit => {
            JobGroup::Failed
        }
        UploadState::LocalDeleted | UploadState::Cancelled => JobGroup::Done,
        UploadState::Verified if !j.delete_local_after => JobGroup::Done,
        _ => JobGroup::Active,
    }
}

/// Queue filter tabs: 0 all, 1 active, 2 done, 3 failed or blocked.
pub fn job_matches_filter(j: &JobRow, filter: i32) -> bool {
    match filter {
        1 => job_group(j) == JobGroup::Active,
        2 => job_group(j) == JobGroup::Done,
        3 => job_group(j) == JobGroup::Failed,
        _ => true,
    }
}

/// Status chip label and tone (0 neutral, 1 working, 2 good, 3 bad, 4 attention).
pub fn job_status(state: UploadState) -> (&'static str, i32) {
    match state {
        UploadState::Queued => ("Queued", 0),
        UploadState::Uploading => ("Uploading", 1),
        UploadState::Created | UploadState::MetadataSet | UploadState::Processing => {
            ("Processing", 1)
        }
        UploadState::Verified => ("Verified", 2),
        UploadState::LocalDeleted => ("Local deleted", 2),
        UploadState::Failed => ("Failed", 3),
        UploadState::BlockedAuth | UploadState::BlockedLimit => ("Blocked", 4),
        UploadState::Cancelled => ("Cancelled", 0),
    }
}

/// `utc_offset_secs` is the local offset used to show the resume time as a clock time.
pub fn upload_limit_message(limit: &UploadLimit, now: i64, utc_offset_secs: i64) -> String {
    let local = (limit.resume_at + utc_offset_secs).rem_euclid(86_400);
    let left = (limit.resume_at - now).max(0);
    let wait = if left >= 3600 {
        format!("{}h {:02}m", left / 3600, (left / 60) % 60)
    } else {
        format!("{}m", (left + 59) / 60)
    };
    let who = if limit.reported_by_youtube {
        "YouTube's daily upload limit reached"
    } else {
        "Daily upload limit reached"
    };
    format!(
        "{who}. Uploads resume around {:02}:{:02} (in {wait}).",
        local / 3600,
        (local / 60) % 60
    )
}

/// Watched file tab label and chip tone; filter 0 all, 1..=4 follow `WatchFileStatus` order.
pub fn watch_file_status(row: &WatchFileRow) -> (&'static str, i32) {
    match row.status {
        WatchFileStatus::Waiting => ("Waiting", 0),
        WatchFileStatus::Uploading => match row.job_state {
            Some(s) => job_status(s),
            None => ("Queued", 0),
        },
        WatchFileStatus::UploadedOnDisk => ("Uploaded · on disk", 2),
        WatchFileStatus::UploadedRemoved => ("Uploaded · removed", 2),
    }
}

pub fn watch_counts_text(c: &WatchCounts) -> String {
    let mut parts = vec![format!(
        "{} video{}",
        c.total,
        if c.total == 1 { "" } else { "s" }
    )];
    if c.uploaded > 0 {
        parts.push(format!("{} uploaded", c.uploaded));
    }
    if c.uploading > 0 {
        parts.push(format!("{} uploading", c.uploading));
    }
    if c.waiting > 0 {
        parts.push(format!("{} waiting", c.waiting));
    }
    parts.join(" · ")
}

/// Parent choices for a watch's DriveYT folder: "Top level" first, then every folder
/// except the watch's own folder and its descendants, labelled with the full path.
pub fn watch_parent_choices(tree: &[FolderNode], own: Option<i64>) -> Vec<(Option<i64>, String)> {
    let mut excluded = std::collections::HashSet::new();
    if let Some(o) = own {
        excluded.insert(o);
    }
    let mut out = vec![(None, "Top level".to_string())];
    for n in tree {
        if n.parent.is_some_and(|p| excluded.contains(&p)) {
            excluded.insert(n.id);
        }
        if !excluded.contains(&n.id) {
            out.push((Some(n.id), n.path.replace('/', " / ")));
        }
    }
    out
}

pub fn watch_file_matches(row: &WatchFileRow, filter: i32) -> bool {
    match filter {
        1 => row.status == WatchFileStatus::Waiting,
        2 => row.status == WatchFileStatus::Uploading,
        3 => row.status == WatchFileStatus::UploadedOnDisk,
        4 => row.status == WatchFileStatus::UploadedRemoved,
        _ => true,
    }
}

pub fn size_text(bytes: Option<u64>) -> String {
    let Some(b) = bytes else { return String::new() };
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Smoothed per-job upload speed from successive byte offsets.
#[derive(Debug, Default)]
pub struct SpeedTracker {
    jobs: HashMap<i64, (u64, f64, f64)>,
}

impl SpeedTracker {
    /// Records `bytes` uploaded at `now` (seconds) and returns bytes per second once known.
    pub fn sample(&mut self, id: i64, bytes: u64, now: f64) -> Option<f64> {
        let e = self.jobs.entry(id).or_insert((bytes, now, 0.0));
        let dt = now - e.1;
        if bytes < e.0 {
            *e = (bytes, now, 0.0);
        } else if dt >= 0.5 {
            let inst = (bytes - e.0) as f64 / dt;
            e.2 = if e.2 > 0.0 {
                e.2 * 0.7 + inst * 0.3
            } else {
                inst
            };
            e.0 = bytes;
            e.1 = now;
        }
        (e.2 > 0.0).then_some(e.2)
    }

    pub fn retain(&mut self, live: impl Fn(i64) -> bool) {
        self.jobs.retain(|id, _| live(*id));
    }
}

/// "12.3 MB/s, 1:05 left" style text; empty when the speed is unknown.
pub fn speed_eta_text(speed: Option<f64>, remaining: u64) -> String {
    let Some(sp) = speed.filter(|s| *s > 0.0) else {
        return String::new();
    };
    let eta = (remaining as f64 / sp).round() as u64;
    format!(
        "{}/s, {} left",
        size_text(Some(sp as u64)),
        crate::service::format_duration(Some(eta))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ids() {
        assert_eq!(
            watch_url("abc_-1"),
            "https://www.youtube.com/watch?v=abc_-1"
        );
        assert_eq!(
            studio_edit_url("abc"),
            "https://studio.youtube.com/video/abc/edit"
        );
        assert!(is_video_id("dQw4w9WgXcQ"));
        assert!(!is_video_id(""));
        assert!(!is_video_id("a&b"));
        assert!(!is_video_id("a b"));
    }

    fn job(state: UploadState, delete: bool) -> JobRow {
        JobRow {
            id: 1,
            path: String::new(),
            title: String::new(),
            state,
            progress: 0.0,
            video_id: None,
            error: None,
            attempts: 0,
            delete_local_after: delete,
            local_deleted: false,
            can_retry: false,
            can_cancel: false,
            can_edit: false,
            description: String::new(),
            visibility: Visibility::Private,
            made_for_kids: false,
            folder_id: None,
            file_size: None,
            uploaded_bytes: 0,
            linked: false,
        }
    }

    #[test]
    fn job_groups_and_filters() {
        assert_eq!(
            job_group(&job(UploadState::Queued, false)),
            JobGroup::Active
        );
        assert_eq!(
            job_group(&job(UploadState::Verified, false)),
            JobGroup::Done
        );
        assert_eq!(
            job_group(&job(UploadState::Verified, true)),
            JobGroup::Active
        );
        assert_eq!(
            job_group(&job(UploadState::BlockedLimit, false)),
            JobGroup::Failed
        );
        assert!(job_matches_filter(&job(UploadState::Failed, false), 0));
        assert!(job_matches_filter(&job(UploadState::Failed, false), 3));
        assert!(!job_matches_filter(&job(UploadState::Failed, false), 1));
        assert_eq!(job_status(UploadState::MetadataSet), ("Processing", 1));
        assert_eq!(job_status(UploadState::BlockedAuth).0, "Blocked");
    }

    #[test]
    fn upload_limit_text() {
        let lim = UploadLimit {
            resume_at: 86_400 * 10,
            reported_by_youtube: false,
        };
        assert_eq!(
            upload_limit_message(&lim, 86_400 * 10 - 5 * 3600 - 20 * 60, -3 * 3600),
            "Daily upload limit reached. Uploads resume around 21:00 (in 5h 20m)."
        );
        let yt = UploadLimit {
            reported_by_youtube: true,
            ..lim
        };
        assert!(upload_limit_message(&yt, 86_400 * 10 - 90, 0).ends_with("00:00 (in 2m)."));
    }

    #[test]
    fn sizes_and_speed() {
        assert_eq!(size_text(None), "");
        assert_eq!(size_text(Some(512)), "512 B");
        assert_eq!(size_text(Some(3 * 1024 * 1024)), "3.0 MB");
        let mut t = SpeedTracker::default();
        assert_eq!(t.sample(1, 0, 0.0), None);
        assert_eq!(t.sample(1, 1000, 1.0), Some(1000.0));
        assert_eq!(speed_eta_text(Some(1000.0), 65_000), "1000 B/s, 1:05 left");
        assert_eq!(speed_eta_text(None, 10), "");
        t.retain(|_| false);
        assert_eq!(t.sample(1, 5, 2.0), None);
    }

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn v(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn bulk_edit_from_dialog_indices() {
        let e = bulk_edit_from(&[7, 9], 0, 0, 0);
        assert!(e.is_empty());
        let e = bulk_edit_from(&[7, 9], 2, 1, 2);
        assert_eq!(e.visibility, Some(Visibility::Unlisted));
        assert_eq!(e.made_for_kids, Some(false));
        assert_eq!(e.add_to_folder, Some(9));
        assert_eq!(audience_change_at(2), Some(true));
        assert_eq!(bulk_progress_text(3, 10), "3 / 10");
    }

    #[test]
    fn bulk_result_lines_list_failures() {
        use crate::service::BulkItemResult;
        let report = BulkReport {
            items: vec![
                BulkItemResult {
                    video_id: "a".into(),
                    error: None,
                },
                BulkItemResult {
                    video_id: "b".into(),
                    error: Some("boom".into()),
                },
            ],
            warning: None,
        };
        let lines = bulk_result_lines(&report, |id| format!("T{id}"));
        assert_eq!(lines, ["1 updated, 1 failed", "Tb: boom"]);
    }

    #[test]
    fn prune_drops_missing_ids() {
        let kept = set(&["a", "c"]);
        let mut checked = set(&["a", "b", "c"]);
        let mut selected = Some("b".to_string());
        let mut drag = v(&["b", "c"]);
        prune_selection(&kept, &mut checked, &mut selected, &mut drag);
        assert_eq!(checked, set(&["a", "c"]));
        assert_eq!(selected, None);
        assert_eq!(drag, v(&["c"]));

        let mut selected = Some("a".to_string());
        prune_selection(&kept, &mut checked, &mut selected, &mut drag);
        assert_eq!(selected.as_deref(), Some("a"));
    }

    #[test]
    fn drag_uses_selection_only_when_checked() {
        let checked = set(&["a", "b"]);
        assert_eq!(drag_ids_for(&checked, "a"), v(&["a", "b"]));
        assert_eq!(drag_ids_for(&checked, "z"), v(&["z"]));
    }

    #[test]
    fn drop_rules() {
        assert_eq!(drop_action(false, 1, None, false), None);
        assert_eq!(drop_action(true, -1, None, false), None);
        assert_eq!(drop_action(true, 2, Some(2), false), None);
        assert_eq!(drop_action(true, 2, Some(2), true), None);
        assert_eq!(
            drop_action(true, 2, None, false),
            Some(DropAction::Add { to: 2 })
        );
        assert_eq!(
            drop_action(true, 2, Some(1), false),
            Some(DropAction::Move { from: 1, to: 2 })
        );
        assert_eq!(
            drop_action(true, 2, Some(1), true),
            Some(DropAction::Add { to: 2 })
        );
    }

    #[test]
    fn dropped_batching() {
        let mut b = Vec::new();
        assert!(push_dropped(&mut b, "a.mp4".into()));
        assert!(!push_dropped(&mut b, "dir".into()));
        assert!(batch_is_recursive(&b, |p| p == Path::new("dir")));
        assert!(!batch_is_recursive(&b[..1], |p| p == Path::new("dir")));
        std::mem::take(&mut b);
        assert!(push_dropped(&mut b, "b.mp4".into()));
    }

    #[test]
    fn page_and_index_clamping() {
        assert_eq!(clamp_page(-3), 0);
        assert_eq!(clamp_page(4), 4);
        let ids = [10, 20];
        assert_eq!(folder_at(&ids, 1), Some(20));
        assert_eq!(folder_at(&ids, -1), None);
        assert_eq!(folder_at(&ids, 2), None);
        assert_eq!(job_folder_at(&ids, 0), None);
        assert_eq!(job_folder_at(&ids, 2), Some(20));
        assert_eq!(job_folder_index(&ids, Some(20)), 2);
        assert_eq!(job_folder_index(&ids, Some(99)), 0);
        assert_eq!(job_folder_index(&ids, None), 0);
        assert_eq!(visibility_at(-1), Visibility::default());
        assert_eq!(visibility_at(2), Visibility::Public);
        assert_eq!(visibility_index(Visibility::Unlisted), 1);
        assert_eq!(visibility_filter_at(0), None);
        assert_eq!(visibility_filter_at(1), Some(Visibility::Private));
        assert_eq!(sort_at(99), VideoSort::default());
    }

    #[test]
    fn checked_helpers() {
        let mut c = BTreeSet::new();
        apply_checked(&mut c, &v(&["a", "b"]), true);
        assert!(page_all_checked(&v(&["a", "b"]), &c));
        apply_checked(&mut c, &v(&["a"]), false);
        assert!(!page_all_checked(&v(&["a", "b"]), &c));
        assert!(!page_all_checked(&[], &c));
    }

    #[test]
    fn dates() {
        assert_eq!(date_text(None), "");
        assert_eq!(date_text(Some(0)), "1970-01-01");
        assert_eq!(date_text(Some(951_782_400)), "2000-02-29");
    }

    #[test]
    fn sidebar_scope_and_folder_drop_rules() {
        assert_eq!(folder_scope(-1), (None, false));
        assert_eq!(folder_scope(-2), (None, true));
        assert_eq!(folder_scope(7), (Some(7), false));
        assert_eq!(folder_drop_parent(3, -1), Some(None));
        assert_eq!(folder_drop_parent(3, 5), Some(Some(5)));
        assert_eq!(folder_drop_parent(3, 3), None);
        assert_eq!(folder_drop_parent(3, -2), None);
        assert_eq!(folder_label("A", 2, 2), "A (2)");
        assert_eq!(folder_label("A", 0, 3), "A (0/3)");
    }

    #[test]
    fn watch_parent_choices_exclude_own_subtree() {
        let node = |id: i64, parent: Option<i64>, path: &str| FolderNode {
            id,
            parent,
            name: path.rsplit('/').next().unwrap().into(),
            depth: path.matches('/').count() as u32,
            path: path.into(),
            has_children: false,
            playlist_id: None,
            video_count: 0,
            total_count: 0,
        };
        let tree = vec![
            node(1, None, "Overwolf"),
            node(2, Some(1), "Overwolf/Deadlock Labs"),
            node(3, Some(2), "Overwolf/Deadlock Labs/x"),
            node(4, None, "Deadlock Labs"),
        ];
        let c = watch_parent_choices(&tree, Some(2));
        let labels: Vec<_> = c.iter().map(|x| x.1.as_str()).collect();
        assert_eq!(labels, ["Top level", "Overwolf", "Deadlock Labs"]);
        assert_eq!(
            watch_parent_choices(&tree, None)[2].1,
            "Overwolf / Deadlock Labs"
        );
        assert_eq!(
            watch_counts_text(&WatchCounts {
                total: 6,
                waiting: 4,
                uploading: 0,
                uploaded: 2
            }),
            "6 videos · 2 uploaded · 4 waiting"
        );
    }
}
