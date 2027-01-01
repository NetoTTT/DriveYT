use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::models::Visibility;
use crate::service::{BulkEdit, BulkReport};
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
