use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use driveyt_core::driver::VideoMetadata;
use driveyt_core::models::{UploadState, Visibility, WatchOptions};
use driveyt_core::viewmodel::{self as vm, DropAction, date_text, visibility_at, visibility_index};
use driveyt_core::{
    AppService, BulkReport, CoreResult, EnqueueOptions, JobEdit, PlaylistLink, ServiceEvent,
    VideoListRequest,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use tokio::runtime::Handle;

use driveyt_core::{BackendMode, ConnectionStatus, Settings};
use driveyt_studio::{ChromeLaunch, find_chrome};

use crate::{
    ConnectionInfo, CrumbItem, FolderItem, JobItem, MainWindow, SettingsData, VideoDetails,
    VideoItem, WatchCrumb, WatchDirItem, WatchFileItem, WatchItem,
};

pub struct AppInfo {
    pub label: String,
    pub default_profile_dir: PathBuf,
    pub mode: BackendMode,
    pub log_path: PathBuf,
}

const MIB: u64 = 1024 * 1024;
const WATCH_SCAN_TICK: Duration = Duration::from_secs(5);
const WATCH_ROWS_PAGE: usize = 300;

fn settings_to_ui(s: &Settings, folder_ids: &[i64]) -> SettingsData {
    SettingsData {
        backend_index: s.backend.index(),
        debug_url: s.debug_url.clone().into(),
        max_concurrent: s.max_concurrent.to_string().into(),
        chunk_mib: format!("{}", s.chunk_size as f64 / MIB as f64).into(),
        delete_local_default: s.delete_local_default,
        grace_hours: format!("{}", s.grace_period_secs as f64 / 3600.0).into(),
        recycle_bin: s.use_recycle_bin,
        chrome_path: s.chrome_path.clone().into(),
        profile_dir: s.chrome_profile_dir.clone().into(),
        default_visibility_index: visibility_index(s.default_visibility),
        default_made_for_kids: s.default_made_for_kids,
        default_title_from_filename: s.default_title_from_filename,
        default_folder_index: vm::job_folder_index(folder_ids, s.default_folder_id),
        confirm_threshold: s.watch_confirm_threshold.to_string().into(),
        daily_allowance: s.daily_upload_allowance.to_string().into(),
    }
}

fn settings_from_ui(d: &SettingsData, folder_ids: &[i64]) -> Result<Settings, String> {
    let num = |v: &SharedString, what: &str| -> Result<f64, String> {
        v.trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or_else(|| format!("{what} must be a number"))
    };
    Ok(Settings {
        backend: BackendMode::from_index(d.backend_index),
        debug_url: d.debug_url.trim().to_string(),
        max_concurrent: d
            .max_concurrent
            .trim()
            .parse()
            .map_err(|_| "max concurrent must be a whole number".to_string())?,
        chunk_size: (num(&d.chunk_mib, "chunk size")? * MIB as f64).round() as u64,
        delete_local_default: d.delete_local_default,
        grace_period_secs: (num(&d.grace_hours, "grace period")? * 3600.0).round() as i64,
        use_recycle_bin: d.recycle_bin,
        chrome_path: d.chrome_path.trim().to_string(),
        chrome_profile_dir: d.profile_dir.trim().to_string(),
        default_visibility: visibility_at(d.default_visibility_index),
        default_made_for_kids: d.default_made_for_kids,
        default_title_from_filename: d.default_title_from_filename,
        default_folder_id: vm::job_folder_at(folder_ids, d.default_folder_index),
        watch_confirm_threshold: d
            .confirm_threshold
            .trim()
            .parse()
            .map_err(|_| "batch confirmation threshold must be a whole number".to_string())?,
        daily_upload_allowance: d
            .daily_allowance
            .trim()
            .parse()
            .map_err(|_| "uploads per day must be a whole number".to_string())?,
        live_guard_done: false,
    })
}

fn open_url(url: &str) -> std::io::Result<()> {
    use std::process::Command;
    #[cfg(windows)]
    Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn()?;
    #[cfg(target_os = "macos")]
    Command::new("open").arg(url).spawn()?;
    #[cfg(all(unix, not(target_os = "macos")))]
    Command::new("xdg-open").arg(url).spawn()?;
    Ok(())
}

fn connection_to_ui(c: &ConnectionStatus) -> ConnectionInfo {
    ConnectionInfo {
        state: match c {
            ConnectionStatus::Offline => 0,
            ConnectionStatus::Connected { .. } => 1,
            ConnectionStatus::NotSignedIn => 2,
            ConnectionStatus::ChromeUnreachable(_) => 3,
        },
        text: c.label().into(),
    }
}

fn chrome_launch(s: &Settings, default_profile: &Path) -> Result<ChromeLaunch, String> {
    let chrome = find_chrome(&s.chrome_path)
        .ok_or_else(|| "Chrome not found; set the executable path in settings".to_string())?;
    let profile = if s.chrome_profile_dir.is_empty() {
        default_profile.to_path_buf()
    } else {
        PathBuf::from(&s.chrome_profile_dir)
    };
    Ok(ChromeLaunch::new(chrome, &s.debug_url, profile))
}

#[derive(Default)]
struct UiState {
    request: VideoListRequest,
    selected: Option<String>,
    linked: Vec<i64>,
    checked: BTreeSet<String>,
    page_ids: Vec<String>,
    folder_ids: Vec<i64>,
    playlist_ids: Vec<String>,
    thumb_tried: HashSet<String>,
    drag_ids: Vec<String>,
    drag_folder: Option<i64>,
    dropped_files: Vec<PathBuf>,
    folder_names: Vec<String>,
    job_filter: i32,
    speed: vm::SpeedTracker,
    edit_ids: Vec<String>,
    edit_from_selection: bool,
    watch_ids: Vec<i64>,
    watch_filter: i32,
    watch_dir: String,
    watch_shown: usize,
    folder_tree: Vec<driveyt_core::FolderNode>,
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

thread_local! {
    static IMAGES: RefCell<std::collections::HashMap<(PathBuf, Option<std::time::SystemTime>), slint::Image>> =
        RefCell::new(std::collections::HashMap::new());
}

fn load_image(path: Option<&Path>) -> Option<slint::Image> {
    let p = path?;
    let mtime = std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let key = (p.to_path_buf(), mtime);
    if let Some(img) = IMAGES.with(|c| c.borrow().get(&key).cloned()) {
        return Some(img);
    }
    let img = slint::Image::load_from_path(p).ok()?;
    IMAGES.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() > 600 {
            c.clear();
        }
        c.insert(key, img.clone());
    });
    Some(img)
}

struct Ctx {
    window: Weak<MainWindow>,
    service: Arc<AppService>,
    rt: Handle,
    state: Rc<RefCell<UiState>>,
    default_profile_dir: PathBuf,
    started: std::time::Instant,
    mode: BackendMode,
}

impl Ctx {
    fn ui(&self) -> Option<MainWindow> {
        self.window.upgrade()
    }

    fn status(&self, msg: impl Into<SharedString>) {
        if let Some(w) = self.ui() {
            w.set_status_text(msg.into());
        }
    }

    fn report<T>(&self, r: driveyt_core::CoreResult<T>) -> Option<T> {
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                self.status(format!("Error: {e}"));
                None
            }
        }
    }

    fn load_settings(&self) {
        let Some(w) = self.ui() else { return };
        if let Some(s) = self.report(self.service.settings()) {
            w.set_launch_preview(
                match chrome_launch(&s, &self.default_profile_dir) {
                    Ok(l) => l.display(),
                    Err(e) => e,
                }
                .into(),
            );
            let folder_ids = self.state.borrow().folder_ids.clone();
            w.set_settings(settings_to_ui(&s, &folder_ids));
            w.set_upload_visibility(visibility_index(s.default_visibility));
            w.set_upload_made_for_kids(s.default_made_for_kids);
            w.set_upload_delete(s.delete_local_default);
            w.set_upload_title_from_filename(s.default_title_from_filename);
            self.update_upload_target();
        }
    }

    fn update_upload_target(&self) {
        let Some(w) = self.ui() else { return };
        let current = self.state.borrow().request.filter.folder_id;
        let target = self
            .service
            .settings()
            .ok()
            .and_then(|s| s.upload_folder(current));
        let s = self.state.borrow();
        let name = target
            .and_then(|f| s.folder_ids.iter().position(|x| *x == f))
            .and_then(|i| s.folder_names.get(i).cloned());
        w.set_upload_target_text(
            match name {
                Some(n) => format!("New uploads go to folder \"{n}\""),
                None => "New uploads stay unfiled".to_string(),
            }
            .into(),
        );
    }

    fn check_connection(&self) {
        let weak = self.window.clone();
        let svc = self.service.clone();
        if let Some(w) = self.ui() {
            w.set_connection(ConnectionInfo {
                state: 0,
                text: "Checking connection...".into(),
            });
        }
        self.rt.spawn(async move {
            let st = svc.connection_status().await;
            let _ = weak.upgrade_in_event_loop(move |w| w.set_connection(connection_to_ui(&st)));
        });
    }

    fn save_settings(&self, d: SettingsData) {
        let folder_ids = self.state.borrow().folder_ids.clone();
        let mut s = match settings_from_ui(&d, &folder_ids) {
            Ok(s) => s,
            Err(e) => return self.status(format!("Error: {e}")),
        };
        s.live_guard_done = self
            .service
            .settings()
            .map(|c| c.live_guard_done)
            .unwrap_or(false);
        if let Some(restart) = self.report(self.service.save_settings(&s)) {
            self.load_settings();
            self.status(if restart {
                "Settings saved; restart DriveYT to apply mode and connection changes"
            } else {
                "Settings saved and applied"
            });
        }
    }

    fn launch_chrome(&self, d: SettingsData) {
        let folder_ids = self.state.borrow().folder_ids.clone();
        let s = match settings_from_ui(&d, &folder_ids) {
            Ok(s) => s,
            Err(e) => return self.status(format!("Error: {e}")),
        };
        let launch = match chrome_launch(&s, &self.default_profile_dir) {
            Ok(l) => l,
            Err(e) => return self.status(format!("Error: {e}")),
        };
        let _ = std::fs::create_dir_all(&launch.profile_dir);
        match launch.command().spawn() {
            Ok(_) => self.status(format!(
                "Launched Chrome on port {}; sign in to YouTube Studio there, then check the connection",
                launch.port
            )),
            Err(e) => self.status(format!("Could not launch Chrome: {e}")),
        }
    }

    fn sign_in(&self) {
        if self.mode != BackendMode::Webview {
            return self.status("Sign-in is only used with the built-in browser backend");
        }
        match crate::webview::open_sign_in() {
            Ok(()) => self.status("Sign in to YouTube in the DriveYT window that opened"),
            Err(e) => self.status(format!("Could not open sign-in: {e}")),
        }
    }

    fn sign_out(&self, then_sign_in: bool) {
        if self.mode != BackendMode::Webview {
            return self.status("Sign-out is only used with the built-in browser backend");
        }
        if let Err(e) = crate::webview::sign_out() {
            return self.status(format!("Could not sign out: {e}"));
        }
        self.status("Signed out of YouTube in the built-in browser");
        if then_sign_in {
            self.sign_in();
        }
    }

    fn guard_live_backend(&self) {
        if !self.mode.is_live() {
            return;
        }
        if let Some(n) = self.report(self.service.pause_watches_for_live_backend())
            && n > 0
            && let Some(w) = self.ui()
        {
            w.set_notice_text(
                "Watched folders were paused. Resume them when you are ready.".into(),
            );
            self.load_watches();
        }
    }

    fn load_folders(&self) {
        let Some(w) = self.ui() else { return };
        if let Some(tree) = self.report(self.service.folder_tree()) {
            self.state.borrow_mut().linked = tree
                .iter()
                .filter(|n| n.playlist_id.is_some())
                .map(|n| n.id)
                .collect();
            {
                let mut s = self.state.borrow_mut();
                s.folder_ids = tree.iter().map(|n| n.id).collect();
                s.folder_names = tree.iter().map(|n| n.name.clone()).collect();
                s.folder_tree = tree.clone();
            }
            let names: Vec<SharedString> = tree
                .iter()
                .map(|n| format!("{}{}", "  ".repeat(n.depth as usize), n.name).into())
                .collect();
            let mut job_names: Vec<SharedString> = vec!["(no folder)".into()];
            job_names.extend(names.iter().cloned());
            let mut default_names: Vec<SharedString> = vec!["Current folder".into()];
            default_names.extend(names.iter().cloned());
            w.set_folder_names(model(names));
            w.set_job_folder_names(model(job_names));
            w.set_default_folder_names(model(default_names));
            let items = tree
                .into_iter()
                .map(|n| FolderItem {
                    label: vm::folder_label(&n.name, n.video_count, n.total_count).into(),
                    id: n.id as i32,
                    name: n.name.into(),
                    depth: n.depth as i32,
                    linked: n.playlist_id.is_some(),
                })
                .collect();
            w.set_folders(model(items));
        }
        self.sync_linked();
        self.load_nav();
        self.update_upload_target();
    }

    fn load_nav(&self) {
        let Some(w) = self.ui() else { return };
        if let Some(n) = self.report(self.service.unfiled_count()) {
            w.set_unfiled_count(n as i32);
        }
        let current = self.state.borrow().request.filter.folder_id;
        let crumbs = match current {
            Some(f) => self.service.folder_breadcrumb(f).unwrap_or_default(),
            None => Vec::new(),
        };
        w.set_breadcrumb(model(
            crumbs
                .into_iter()
                .map(|(id, name)| CrumbItem {
                    id: id as i32,
                    name: name.into(),
                })
                .collect(),
        ));
    }

    fn sync_linked(&self) {
        let Some(w) = self.ui() else { return };
        let s = self.state.borrow();
        let linked = s
            .request
            .filter
            .folder_id
            .is_some_and(|f| s.linked.contains(&f));
        w.set_selected_folder_linked(linked);
    }

    fn spawn<T, F>(&self, fut: F, ok: impl FnOnce(T) -> String + Send + 'static)
    where
        T: Send + 'static,
        F: std::future::Future<Output = CoreResult<T>> + Send + 'static,
    {
        let weak = self.window.clone();
        self.rt.spawn(async move {
            let r = fut.await;
            let _ = weak.upgrade_in_event_loop(move |w| {
                w.set_status_text(match r {
                    Ok(v) => ok(v).into(),
                    Err(e) => format!("Error: {e}").into(),
                });
            });
        });
    }

    fn load_videos(&self) {
        let Some(w) = self.ui() else { return };
        let req = self.state.borrow().request.clone();
        let Some(page) = self.report(self.service.cached_videos(&req)) else {
            return;
        };
        let checked = self.state.borrow().checked.clone();
        self.state.borrow_mut().page_ids = page.rows.iter().map(|r| r.id.clone()).collect();
        let missing: Vec<String> = {
            let mut s = self.state.borrow_mut();
            page.rows
                .iter()
                .filter(|r| r.thumbnail_path.is_none() && r.thumbnail_url.is_some())
                .filter(|r| s.thumb_tried.insert(r.id.clone()))
                .map(|r| r.id.clone())
                .collect()
        };
        self.fetch_thumbnails(missing);
        let items = page
            .rows
            .into_iter()
            .map(|r| {
                let thumb = load_image(r.thumbnail_path.as_deref());
                VideoItem {
                    has_thumb: thumb.is_some(),
                    thumb: thumb.unwrap_or_default(),
                    checked: checked.contains(&r.id),
                    id: r.id.into(),
                    title: r.title.into(),
                    visibility: r.visibility.as_str().into(),
                    duration: r.duration_text.into(),
                    status: r.status.unwrap_or_default().into(),
                    views: r
                        .view_count
                        .map(|v| v.to_string())
                        .unwrap_or_default()
                        .into(),
                    published: date_text(r.published_at).into(),
                }
            })
            .collect();
        w.set_videos(model(items));
        w.set_page(page.page as i32);
        w.set_page_count(page.page_count as i32);
        w.set_total_text(format!("{} videos", page.total).into());
        self.sync_selection();
        self.load_details();
    }

    fn fetch_thumbnails(&self, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let svc = self.service.clone();
        let weak = self.window.clone();
        self.rt.spawn(async move {
            let pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            svc.fetch_thumbnails_with(&ids, |_| {
                if !pending.swap(true, std::sync::atomic::Ordering::AcqRel) {
                    let pending = pending.clone();
                    let _ = weak.upgrade_in_event_loop(move |_| {
                        pending.store(false, std::sync::atomic::Ordering::Release);
                        with_ctx(|c| c.load_videos());
                    });
                }
            })
            .await;
        });
    }

    fn sync_selection(&self) {
        let Some(w) = self.ui() else { return };
        let s = self.state.borrow();
        w.set_selection_count(s.checked.len() as i32);
        w.set_page_all_checked(vm::page_all_checked(&s.page_ids, &s.checked));
    }

    fn set_checked(&self, ids: &[String], on: bool) {
        vm::apply_checked(&mut self.state.borrow_mut().checked, ids, on);
        if let Some(w) = self.ui() {
            let videos = w.get_videos();
            for i in 0..slint::Model::row_count(&videos) {
                if let Some(mut v) = slint::Model::row_data(&videos, i)
                    && ids.iter().any(|id| v.id == id.as_str())
                    && v.checked != on
                {
                    v.checked = on;
                    slint::Model::set_row_data(&videos, i, v);
                }
            }
        }
        self.sync_selection();
    }

    fn checked_ids(&self) -> Vec<String> {
        self.state.borrow().checked.iter().cloned().collect()
    }

    /// Runs a bulk call; on completion unchecks the videos that succeeded.
    fn spawn_bulk<F>(&self, verb: &'static str, fut: F)
    where
        F: std::future::Future<Output = CoreResult<BulkReport>> + Send + 'static,
    {
        let weak = self.window.clone();
        self.status(format!("{verb}..."));
        self.rt.spawn(async move {
            let r = fut.await;
            let _ = weak.upgrade_in_event_loop(move |_| {
                with_ctx(|c| match r {
                    Ok(rep) => {
                        let done: Vec<String> = rep
                            .items
                            .iter()
                            .filter(|i| i.error.is_none())
                            .map(|i| i.video_id.clone())
                            .collect();
                        c.set_checked(&done, false);
                        c.status(rep.summary(verb));
                    }
                    Err(e) => c.status(format!("{verb} failed: {e}")),
                })
            });
        });
    }

    fn load_details(&self) {
        let Some(w) = self.ui() else { return };
        let selected = self.state.borrow().selected.clone();
        let video = selected.and_then(|id| self.service.video(&id).ok());
        w.set_has_selection(video.is_some());
        w.set_selected_video(
            video
                .as_ref()
                .map(|v| v.id.clone())
                .unwrap_or_default()
                .into(),
        );
        if let Some(v) = video {
            let thumb = load_image(self.service.thumbnail_path(&v.id).as_deref());
            w.set_details(VideoDetails {
                has_thumb: thumb.is_some(),
                thumb: thumb.unwrap_or_default(),
                id: v.id.into(),
                title: v.title.into(),
                description: v.description.into(),
                visibility_index: visibility_index(v.visibility),
                thumbnail_url: v.thumbnail_url.unwrap_or_default().into(),
                status: v.status.unwrap_or_default().into(),
            });
        }
    }

    fn load_queue(&self) {
        let Some(w) = self.ui() else { return };
        let Some(snap) = self.report(self.service.queue_snapshot()) else {
            return;
        };
        w.set_count_active(snap.active as i32);
        w.set_count_done(snap.finished as i32);
        w.set_count_failed(snap.failed as i32);
        w.set_count_blocked(snap.blocked as i32);
        w.set_queue_paused(snap.paused);
        w.set_queue_pause_reason(snap.pause_reason.clone().unwrap_or_default().into());
        let offset = i64::from(chrono::Local::now().offset().local_minus_utc());
        let clock_now = chrono::Utc::now().timestamp();
        w.set_upload_limit_text(
            snap.upload_limit
                .map(|l| vm::upload_limit_message(&l, clock_now, offset))
                .unwrap_or_default()
                .into(),
        );
        self.load_watches();
        let now = self.started.elapsed().as_secs_f64();
        let mut st = self.state.borrow_mut();
        let st = &mut *st;
        st.speed.retain(|id| {
            snap.jobs
                .iter()
                .any(|j| j.id == id && j.state == UploadState::Uploading)
        });
        let items = snap
            .jobs
            .into_iter()
            .filter(|j| vm::job_matches_filter(j, st.job_filter))
            .map(|j| {
                let (status, tone) = if j.linked {
                    ("Duplicate, linked", 2)
                } else {
                    vm::job_status(j.state)
                };
                let uploading = j.state == UploadState::Uploading;
                let speed = uploading
                    .then(|| st.speed.sample(j.id, j.uploaded_bytes, now))
                    .flatten();
                let remaining = j.file_size.unwrap_or(0).saturating_sub(j.uploaded_bytes);
                let folder_name = j
                    .folder_id
                    .and_then(|f| st.folder_ids.iter().position(|x| *x == f))
                    .and_then(|i| st.folder_names.get(i).cloned())
                    .unwrap_or_else(|| "Unfiled".into());
                JobItem {
                    file_name: Path::new(&j.path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| j.path.clone())
                        .into(),
                    folder_name: folder_name.into(),
                    visibility_text: match j.visibility {
                        Visibility::Private => "Private",
                        Visibility::Unlisted => "Unlisted",
                        Visibility::Public => "Public",
                    }
                    .into(),
                    audience_text: if j.made_for_kids {
                        "Made for kids"
                    } else {
                        "Not for kids"
                    }
                    .into(),
                    size_text: vm::size_text(j.file_size).into(),
                    percent_text: format!("{:.0}%", j.progress * 100.0).into(),
                    speed_text: vm::speed_eta_text(speed, remaining).into(),
                    status_text: status.into(),
                    status_tone: tone,
                    show_progress: uploading || (j.progress > 0.0 && j.progress < 1.0),
                    can_edit: j.can_edit,
                    description: j.description.into(),
                    visibility_index: visibility_index(j.visibility),
                    folder_index: vm::job_folder_index(&st.folder_ids, j.folder_id),
                    id: j.id as i32,
                    title: j.title.into(),
                    state: j.state.as_str().into(),
                    progress: j.progress,
                    error: j.error.unwrap_or_default().into(),
                    can_retry: j.can_retry,
                    can_cancel: j.can_cancel,
                }
            })
            .collect();
        w.set_jobs(model(items));
    }

    fn load_watches(&self) {
        let Some(w) = self.ui() else { return };
        let Some(watches) = self.report(self.service.watched_folders()) else {
            return;
        };
        let tree = self.state.borrow().folder_tree.clone();
        let mut items = Vec::new();
        let mut view = None;
        if w.get_uploads_tab() as usize > watches.len() {
            w.set_uploads_tab(0);
        }
        let tab = w.get_uploads_tab();
        let filter = self.state.borrow().watch_filter;
        for (i, wf) in watches.iter().enumerate() {
            let current = i as i32 + 1 == tab;
            let files = if current {
                self.service.watched_files(wf.id).unwrap_or_default()
            } else {
                Vec::new()
            };
            let waiting = files
                .iter()
                .filter(|f| f.status == driveyt_core::WatchFileStatus::Waiting)
                .count();
            let count_text = if current && !self.service.watch_scanned(wf.id) {
                "Scanning...".to_string()
            } else {
                format!("{} files, {waiting} waiting", files.len())
            };
            let name = Path::new(&wf.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| wf.path.clone());
            let choices = vm::watch_parent_choices(&tree, wf.folder_id);
            let parent_index = choices
                .iter()
                .position(|c| c.0 == wf.options.parent_folder_id)
                .unwrap_or(0) as i32;
            let warning = if current {
                self.service
                    .watch_overlap_warning(wf.id)
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            } else {
                String::new()
            };
            items.push(WatchItem {
                id: wf.id as i32,
                name: name.clone().into(),
                path: wf.path.clone().into(),
                paused: wf.paused,
                visibility_index: visibility_index(wf.options.visibility),
                made_for_kids: wf.options.made_for_kids,
                title_from_filename: wf.options.title_from_filename,
                delete_local: wf.options.delete_local_after,
                parent_index,
                parent_names: model(choices.into_iter().map(|c| c.1.into()).collect()),
                count_text: count_text.into(),
                warning: warning.into(),
                confirm_text: self
                    .service
                    .watch_batch_notice(wf)
                    .unwrap_or_default()
                    .into(),
            });
            if current {
                let dir = self.state.borrow().watch_dir.clone();
                view = Some(driveyt_core::watch_dir_view(&name, &files, &dir));
            }
        }
        let shown = self.state.borrow().watch_shown.max(WATCH_ROWS_PAGE);
        let mut more = 0;
        let (crumbs, dirs, files) = match view {
            Some(v) => {
                self.state.borrow_mut().watch_dir =
                    v.crumbs.last().map(|c| c.1.clone()).unwrap_or_default();
                let crumbs = v
                    .crumbs
                    .into_iter()
                    .map(|(name, rel)| WatchCrumb {
                        name: name.into(),
                        rel: rel.into(),
                    })
                    .collect();
                let dirs = v
                    .dirs
                    .into_iter()
                    .map(|d| WatchDirItem {
                        counts_text: vm::watch_counts_text(&d.counts).into(),
                        name: d.name.into(),
                        rel: d.rel_path.into(),
                    })
                    .collect();
                let matching: Vec<_> = v
                    .files
                    .into_iter()
                    .filter(|f| vm::watch_file_matches(f, filter))
                    .collect();
                more = matching.len().saturating_sub(shown).min(WATCH_ROWS_PAGE);
                let files = matching
                    .into_iter()
                    .take(shown)
                    .map(|f| {
                        let (text, tone) = vm::watch_file_status(&f);
                        WatchFileItem {
                            name: f.file_name.into(),
                            subfolder: f.subfolder.into(),
                            size_text: vm::size_text(Some(f.size)).into(),
                            status_text: text.into(),
                            status_tone: tone,
                            title: f.title.into(),
                            video_id: f.video_id.unwrap_or_default().into(),
                        }
                    })
                    .collect();
                (crumbs, dirs, files)
            }
            None => (Vec::new(), Vec::new(), Vec::new()),
        };
        self.state.borrow_mut().watch_ids = watches.iter().map(|w| w.id).collect();
        w.set_watches(model(items));
        w.set_watch_crumbs(model(crumbs));
        w.set_watch_dirs(model(dirs));
        w.set_watch_files(model(files));
        w.set_watch_files_more(more as i32);
    }

    fn scan_watches_in_background(&self) {
        let svc = self.service.clone();
        std::thread::spawn(move || {
            let _ = svc.scan_due_watched_folders();
        });
    }

    fn add_watches(&self, dirs: Vec<PathBuf>) {
        let Some(opts) = self.report(self.service.default_watch_options()) else {
            return;
        };
        let mut added = 0;
        for d in dirs {
            if self
                .report(self.service.add_watched_folder(&d, opts.clone()))
                .is_some()
            {
                added += 1;
            }
        }
        if added > 0 {
            let n = self.state.borrow().watch_ids.len();
            self.load_watches();
            let total = self.state.borrow().watch_ids.len();
            if let Some(w) = self.ui()
                && total > n
            {
                w.set_uploads_tab(total as i32);
            }
            self.load_watches();
            self.scan_watches_in_background();
            self.status(format!("Watching {added} folder(s)"));
        }
    }

    fn watch_id(&self, id: i32) -> i64 {
        id as i64
    }

    fn prune_selection(&self) {
        let (checked, selected) = {
            let s = self.state.borrow();
            (s.checked.clone(), s.selected.clone())
        };
        let Ok(kept) = self
            .service
            .retain_cached_ids(checked.iter().cloned().chain(selected.clone()))
        else {
            return;
        };
        let kept: BTreeSet<String> = kept.into_iter().collect();
        let s = &mut *self.state.borrow_mut();
        vm::prune_selection(&kept, &mut s.checked, &mut s.selected, &mut s.drag_ids);
    }

    fn handle(self: &Rc<Self>, ev: ServiceEvent) {
        match ev {
            ServiceEvent::VideosChanged => {
                self.prune_selection();
                self.load_nav();
                self.load_videos();
            }
            ServiceEvent::FoldersChanged => {
                self.load_folders();
                self.load_videos();
            }
            ServiceEvent::QueueChanged => self.load_queue(),
            ServiceEvent::ConnectionChanged(st) => {
                let connected = matches!(st, ConnectionStatus::Connected { .. });
                if let Some(w) = self.ui() {
                    w.set_connection(connection_to_ui(&st));
                }
                if connected && self.mode == BackendMode::Webview {
                    self.refresh_remote();
                }
            }
            ServiceEvent::BulkProgress { done, total } => {
                if let Some(w) = self.ui() {
                    w.set_bulk_done(done as i32);
                    w.set_bulk_total(total as i32);
                }
            }
            ServiceEvent::Error(e) => self.status(format!("Error: {e}")),
            ServiceEvent::WatchScanned(_) => self.load_watches(),
            ServiceEvent::PersistStatus(text) => self.status(text),
        }
    }

    fn refresh_remote(self: &Rc<Self>) {
        let Some(w) = self.ui() else { return };
        w.set_busy(true);
        let svc = self.service.clone();
        let weak = self.window.clone();
        self.rt.spawn(async move {
            let r = svc.refresh_videos().await;
            let _ = weak.upgrade_in_event_loop(move |w| {
                w.set_busy(false);
                w.set_status_text(match r {
                    Ok(n) => format!("Synced {n} videos").into(),
                    Err(e) => format!("Sync failed: {e}").into(),
                });
            });
        });
    }

    fn flush_dropped_files(&self) {
        let files = std::mem::take(&mut self.state.borrow_mut().dropped_files);
        let Some(w) = self.ui() else { return };
        w.set_file_hover(false);
        let (dirs, files): (Vec<_>, Vec<_>) = files.into_iter().partition(|p| p.is_dir());
        self.enqueue(
            files,
            w.get_upload_visibility(),
            w.get_upload_delete(),
            false,
        );
        self.add_watches(dirs);
    }

    fn enqueue(&self, paths: Vec<PathBuf>, vis: i32, delete_local: bool, recursive: bool) {
        if paths.is_empty() {
            return;
        }
        let current = self.state.borrow().request.filter.folder_id;
        let folder_id = match self.service.settings() {
            Ok(s) => s.upload_folder(current),
            Err(_) => current,
        };
        let opts = EnqueueOptions {
            folder_id,
            visibility: visibility_at(vis),
            delete_local_after: delete_local,
            recursive,
            title_from_filename: self
                .ui()
                .is_some_and(|w| w.get_upload_title_from_filename()),
            made_for_kids: self.ui().is_some_and(|w| w.get_upload_made_for_kids()),
            ..Default::default()
        };
        if let Some(rep) = self.report(self.service.enqueue(&paths, &opts)) {
            let mut msg = format!("Queued {}, skipped {}", rep.added.len(), rep.skipped.len());
            if let Some((path, video)) = rep.possible_duplicates.first() {
                msg.push_str(&format!(
                    "; possible duplicate: {path} looks like video {video} ({} total)",
                    rep.possible_duplicates.len()
                ));
            }
            self.status(msg);
        }
    }
}

fn video_drag_data() -> slint::DataTransfer {
    let mut d = slint::DataTransfer::default();
    d.set_plain_text("driveyt-videos".into());
    d
}

fn install_file_drop(window: &MainWindow) {
    use slint::winit_030::winit::event::WindowEvent;
    use slint::winit_030::{EventResult, WinitWindowAccessor};
    window.window().on_winit_window_event(|_, ev| {
        match ev {
            WindowEvent::HoveredFile(_) => with_ctx(|c| {
                if let Some(w) = c.ui() {
                    w.set_file_hover(true);
                }
            }),
            WindowEvent::HoveredFileCancelled => with_ctx(|c| {
                if let Some(w) = c.ui() {
                    w.set_file_hover(false);
                }
            }),
            WindowEvent::DroppedFile(path) => with_ctx(|c| {
                let first = vm::push_dropped(&mut c.state.borrow_mut().dropped_files, path.clone());
                if first {
                    slint::Timer::single_shot(Duration::from_millis(50), || {
                        with_ctx(|c| c.flush_dropped_files())
                    });
                }
            }),
            _ => return EventResult::Propagate,
        }
        EventResult::Propagate
    });
}

thread_local! {
    static CTX: RefCell<Option<Rc<Ctx>>> = const { RefCell::new(None) };
}

/// Called by the webview host whenever the hidden Studio page finished loading.
pub fn on_studio_ready() {
    with_ctx(|c| c.check_connection());
}

fn with_ctx(f: impl FnOnce(&Rc<Ctx>)) {
    CTX.with(|c| {
        if let Some(ctx) = c.borrow().as_ref() {
            f(ctx);
        }
    });
}

pub fn wire(window: &MainWindow, service: Arc<AppService>, rt: Handle, info: AppInfo) {
    let label = info.label;
    let ctx = Rc::new(Ctx {
        window: window.as_weak(),
        service: service.clone(),
        rt: rt.clone(),
        state: Rc::default(),
        default_profile_dir: info.default_profile_dir,
        started: std::time::Instant::now(),
        mode: info.mode,
    });

    window.set_active_mode(label.clone().into());
    window.set_backend_mode(info.mode.index());
    window.set_log_path(info.log_path.display().to_string().into());
    window.on_sign_in(|| with_ctx(|c| c.sign_in()));
    window.on_sign_out(|| with_ctx(|c| c.sign_out(false)));
    window.on_switch_account(|| with_ctx(|c| c.sign_out(true)));
    window.on_dismiss_notice(|| {
        with_ctx(|c| {
            if let Some(w) = c.ui() {
                w.set_notice_text("".into());
            }
        })
    });
    window.on_settings_opened(|| with_ctx(|c| c.load_settings()));
    window.on_save_settings(|d| with_ctx(|c| c.save_settings(d)));
    window.on_check_connection(|| with_ctx(|c| c.check_connection()));
    window.on_launch_chrome(|d| with_ctx(|c| c.launch_chrome(d)));
    CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));

    window.on_select_folder(|id| {
        with_ctx(|c| {
            {
                let mut s = c.state.borrow_mut();
                let (folder, unfiled) = vm::folder_scope(id);
                s.request.filter.folder_id = folder;
                s.request.filter.unfiled = unfiled;
                s.request.page = 0;
                s.checked.clear();
                s.selected = None;
            }
            if let Some(w) = c.ui() {
                w.set_selected_folder(id);
            }
            c.sync_selection();
            c.load_details();
            c.sync_linked();
            c.load_nav();
            c.load_videos();
            c.update_upload_target();
        })
    });
    window.on_create_folder(|name| {
        with_ctx(|c| {
            let parent = c.state.borrow().request.filter.folder_id;
            c.report(c.service.create_folder(parent, name.trim()));
        })
    });
    window.on_rename_folder(|id, name| {
        with_ctx(|c| {
            c.report(c.service.rename_folder(id as i64, name.trim()));
        })
    });
    window.on_delete_folder(|id, delete_playlist| {
        with_ctx(|c| {
            let svc = c.service.clone();
            let weak = c.window.clone();
            c.rt.spawn(async move {
                let r = svc
                    .delete_folder_with_playlists(id as i64, delete_playlist)
                    .await;
                let _ = weak.upgrade_in_event_loop(move |w| match r {
                    Ok(n) => {
                        w.set_status_text(format!("Deleted {n} folder(s)").into());
                        with_ctx(|c| {
                            c.state.borrow_mut().request.filter.folder_id = None;
                            w.set_selected_folder(-1);
                            c.sync_linked();
                            c.load_nav();
                            c.load_videos();
                        });
                    }
                    Err(e) => w.set_status_text(format!("Error: {e}").into()),
                });
            });
        })
    });
    window.on_load_playlists(|| {
        with_ctx(|c| {
            let svc = c.service.clone();
            let weak = c.window.clone();
            c.rt.spawn(async move {
                let r = svc.list_playlists().await;
                let _ = weak.upgrade_in_event_loop(move |w| match r {
                    Ok(list) => {
                        w.set_status_text(format!("Loaded {} playlist(s)", list.len()).into());
                        let names: Vec<SharedString> = list
                            .iter()
                            .map(|p| match p.video_count {
                                Some(n) => format!("{} ({n})", p.title).into(),
                                None => p.title.clone().into(),
                            })
                            .collect();
                        w.set_playlist_names(model(names));
                        with_ctx(|c| {
                            c.state.borrow_mut().playlist_ids =
                                list.into_iter().map(|p| p.id).collect();
                        });
                    }
                    Err(e) => w.set_status_text(format!("Error: {e}").into()),
                });
            });
        })
    });
    window.on_link_existing_playlist(|folder, index| {
        with_ctx(|c| {
            let Some(id) = c.state.borrow().playlist_ids.get(index as usize).cloned() else {
                c.status("Pick a playlist first");
                return;
            };
            let svc = c.service.clone();
            c.spawn(
                async move {
                    svc.link_folder_playlist(folder as i64, PlaylistLink::Existing(id))
                        .await
                },
                |pl| format!("Linked to existing playlist {pl}"),
            );
        })
    });
    window.on_add_selected_to_folder(|id| {
        with_ctx(|c| {
            let sel = c.state.borrow().selected.clone();
            if let Some(v) = sel {
                let svc = c.service.clone();
                c.spawn(
                    async move { svc.add_videos_to_folder(id as i64, &[v]).await },
                    |_| "Added to folder".into(),
                );
            }
        })
    });
    window.on_remove_from_folder(|vid| {
        with_ctx(|c| {
            let folder = c.state.borrow().request.filter.folder_id;
            match folder {
                Some(f) => {
                    let svc = c.service.clone();
                    let vid = vid.to_string();
                    c.spawn(
                        async move { svc.remove_videos_from_folder(f, &[vid]).await },
                        |_| "Removed from folder".into(),
                    );
                }
                None => c.status("Select a folder first"),
            }
        })
    });
    window.on_toggle_playlist(|id| {
        with_ctx(|c| {
            let folder = id as i64;
            if c.state.borrow().linked.contains(&folder) {
                c.report(c.service.unlink_folder_playlist(folder));
                return;
            }
            let Some(name) = c
                .service
                .folder_tree()
                .ok()
                .and_then(|t| t.into_iter().find(|n| n.id == folder))
                .map(|n| n.name)
            else {
                return;
            };
            let svc = c.service.clone();
            let link = PlaylistLink::New {
                title: name,
                visibility: Visibility::Private,
            };
            c.spawn(
                async move { svc.link_folder_playlist(folder, link).await },
                |pl| format!("Linked to playlist {pl}"),
            );
        })
    });
    window.on_resync_playlists(|| {
        with_ctx(|c| {
            let svc = c.service.clone();
            c.spawn(async move { svc.resync_all_playlists().await }, |r| {
                format!("Playlists synced: +{} -{}", r.added, r.removed)
            });
        })
    });
    window.on_delete_video(|id| {
        with_ctx(|c| {
            let svc = c.service.clone();
            let id = id.to_string();
            c.state.borrow_mut().selected = None;
            c.spawn(async move { svc.delete_videos(&[id], true).await }, |n| {
                format!("Deleted {n} video(s) from channel")
            });
        })
    });
    window.on_toggle_check(|id, on| with_ctx(|c| c.set_checked(&[id.to_string()], on)));
    window.on_check_page(|on| {
        with_ctx(|c| {
            let ids = c.state.borrow().page_ids.clone();
            c.set_checked(&ids, on);
        })
    });
    window.on_remove_one_from_folder(|vid| {
        with_ctx(|c| {
            let Some(f) = c.state.borrow().request.filter.folder_id else {
                return c.status("Select a folder first");
            };
            let svc = c.service.clone();
            let vid = vid.to_string();
            c.spawn(
                async move { svc.remove_videos_from_folder(f, &[vid]).await },
                |_| "Removed from folder".into(),
            );
        })
    });
    window.on_bulk_remove_from_folder(|| {
        with_ctx(|c| {
            let Some(f) = c.state.borrow().request.filter.folder_id else {
                return c.status("Select a folder first");
            };
            let ids = c.checked_ids();
            c.set_checked(&ids, false);
            let n = ids.len();
            let svc = c.service.clone();
            c.spawn(
                async move { svc.remove_videos_from_folder(f, &ids).await },
                move |_| format!("Removed {n} video(s) from folder"),
            );
        })
    });
    window.on_clear_selection(|| {
        with_ctx(|c| {
            let ids = c.checked_ids();
            c.set_checked(&ids, false);
        })
    });
    window.on_bulk_edit_opened(|| {
        with_ctx(|c| {
            let Some(w) = c.ui() else { return };
            w.set_bulk_running(false);
            w.set_bulk_finished(false);
            w.set_bulk_done(0);
            let ids = c.checked_ids();
            w.set_bulk_total(ids.len() as i32);
            w.set_bulk_result_lines(model(Vec::new()));
            let mut s = c.state.borrow_mut();
            s.edit_ids = ids;
            s.edit_from_selection = true;
        })
    });
    window.on_edit_video_opened(|id| {
        with_ctx(|c| {
            let Some(w) = c.ui() else { return };
            w.set_bulk_running(false);
            w.set_bulk_finished(false);
            w.set_bulk_done(0);
            w.set_bulk_total(1);
            w.set_bulk_result_lines(model(Vec::new()));
            let mut s = c.state.borrow_mut();
            s.edit_ids = vec![id.to_string()];
            s.edit_from_selection = false;
        })
    });
    window.on_open_video(|id, kind| {
        with_ctx(|c| {
            if !vm::is_video_id(&id) {
                return;
            }
            let url = if kind == "studio" {
                vm::studio_edit_url(&id)
            } else {
                vm::watch_url(&id)
            };
            match open_url(&url) {
                Ok(()) => c.status(format!("Opened {url}")),
                Err(e) => c.status(format!("Could not open browser: {e}")),
            }
        })
    });
    window.on_delete_one(|id| {
        with_ctx(|c| {
            let svc = c.service.clone();
            let id = id.to_string();
            {
                let mut s = c.state.borrow_mut();
                if s.selected.as_deref() == Some(id.as_str()) {
                    s.selected = None;
                }
            }
            c.spawn_bulk("Delete", async move { svc.bulk_delete(&[id], true).await });
        })
    });
    window.on_job_filter_changed(|f| {
        with_ctx(|c| {
            c.state.borrow_mut().job_filter = f;
            c.load_queue();
        })
    });
    window.on_bulk_edit_apply(|vis, aud, folder| {
        with_ctx(|c| {
            let edit = vm::bulk_edit_from(&c.state.borrow().folder_ids, vis, aud, folder);
            let (svc, ids, from_selection) = {
                let s = c.state.borrow();
                (c.service.clone(), s.edit_ids.clone(), s.edit_from_selection)
            };
            if let Some(w) = c.ui() {
                w.set_bulk_running(true);
                w.set_bulk_total(ids.len() as i32);
            }
            let weak = c.window.clone();
            c.rt.spawn(async move {
                let r = svc.bulk_edit(&ids, &edit).await;
                let lines = match &r {
                    Ok(rep) => vm::bulk_result_lines(rep, |id| {
                        svc.video(id)
                            .map(|v| v.title)
                            .unwrap_or_else(|_| id.to_string())
                    }),
                    Err(e) => vec![format!("Edit failed: {e}")],
                };
                let _ = weak.upgrade_in_event_loop(move |w| {
                    w.set_bulk_running(false);
                    w.set_bulk_finished(true);
                    w.set_bulk_result_lines(model(lines.iter().map(|l| l.into()).collect()));
                    with_ctx(|c| {
                        if let Ok(rep) = &r {
                            let done: Vec<String> = rep
                                .items
                                .iter()
                                .filter(|i| i.error.is_none())
                                .map(|i| i.video_id.clone())
                                .collect();
                            if from_selection {
                                c.set_checked(&done, false);
                            }
                            c.status(rep.summary("Edit"));
                        }
                    });
                });
            });
        })
    });
    window.on_bulk_delete(|| {
        with_ctx(|c| {
            let (svc, ids) = (c.service.clone(), c.checked_ids());
            {
                let mut s = c.state.borrow_mut();
                if s.selected.as_ref().is_some_and(|v| ids.contains(v)) {
                    s.selected = None;
                }
            }
            c.spawn_bulk("Delete", async move { svc.bulk_delete(&ids, true).await });
        })
    });
    window.on_select_video(|id| {
        with_ctx(|c| {
            c.state.borrow_mut().selected = Some(id.to_string());
            c.load_details();
        })
    });
    window.on_query_changed(|text, vis, sort| {
        with_ctx(|c| {
            {
                let mut s = c.state.borrow_mut();
                let text = text.trim();
                s.request.filter.search = (!text.is_empty()).then(|| text.to_string());
                s.request.filter.visibility = vm::visibility_filter_at(vis);
                s.request.sort = vm::sort_at(sort);
                s.request.page = 0;
            }
            c.load_videos();
        })
    });
    window.on_page_requested(|p| {
        with_ctx(|c| {
            c.state.borrow_mut().request.page = vm::clamp_page(p);
            c.load_videos();
        })
    });
    window.on_refresh(|| with_ctx(|c| c.refresh_remote()));
    window.on_drag_video(|id| {
        with_ctx(|c| {
            let mut s = c.state.borrow_mut();
            s.drag_ids = vm::drag_ids_for(&s.checked, id.as_str());
            s.drag_folder = None;
        })
    });
    window.on_drag_folder(|id| {
        with_ctx(|c| {
            let mut s = c.state.borrow_mut();
            s.drag_folder = Some(id as i64);
            s.drag_ids.clear();
        })
    });
    window.on_drop_on_folder(|folder, copy| {
        with_ctx(|c| {
            let dragged = c.state.borrow_mut().drag_folder.take();
            if let Some(dragged) = dragged {
                if let Some(parent) = vm::folder_drop_parent(dragged, folder) {
                    c.report(c.service.move_folder(dragged, parent));
                }
                return;
            }
            let (ids, from) = {
                let mut s = c.state.borrow_mut();
                (std::mem::take(&mut s.drag_ids), s.request.filter.folder_id)
            };
            let Some(action) = vm::drop_action(!ids.is_empty(), folder, from, copy) else {
                return;
            };
            let svc = c.service.clone();
            match action {
                DropAction::Add { to } => c.spawn_bulk("Add to folder", async move {
                    svc.bulk_add_to_folder(to, &ids).await
                }),
                DropAction::Move { from, to } => c.spawn_bulk("Move to folder", async move {
                    svc.bulk_move_to_folder(&ids, Some(from), to).await
                }),
            }
        })
    });
    install_file_drop(window);
    window.set_drag_data(video_drag_data());
    window.on_pick_files(|vis, del| {
        let files = rfd::FileDialog::new()
            .add_filter("Videos", driveyt_core::service::VIDEO_EXTENSIONS)
            .pick_files()
            .unwrap_or_default();
        with_ctx(|c| c.enqueue(files, vis, del, false));
    });
    window.on_add_watch(|| {
        let dirs = rfd::FileDialog::new().pick_folders().unwrap_or_default();
        with_ctx(|c| c.add_watches(dirs));
    });
    window.on_uploads_tab_changed(|_| {
        with_ctx(|c| {
            c.state.borrow_mut().watch_dir.clear();
            c.state.borrow_mut().watch_shown = 0;
            c.load_watches();
        })
    });
    window.on_watch_open_dir(|rel| {
        with_ctx(|c| {
            c.state.borrow_mut().watch_dir = rel.to_string();
            c.state.borrow_mut().watch_shown = 0;
            c.load_watches();
        })
    });
    window.on_watch_filter_changed(|i| {
        with_ctx(|c| {
            c.state.borrow_mut().watch_filter = i;
            c.load_watches();
        })
    });
    window.on_save_watch(|id, vis, kids, tff, del, parent| {
        with_ctx(|c| {
            let own = c
                .service
                .watched_folders()
                .ok()
                .and_then(|ws| ws.into_iter().find(|w| w.id == c.watch_id(id)))
                .and_then(|w| w.folder_id);
            let parent_folder_id = vm::watch_parent_choices(&c.state.borrow().folder_tree, own)
                .get(parent.max(0) as usize)
                .and_then(|c| c.0);
            let opts = WatchOptions {
                visibility: visibility_at(vis),
                made_for_kids: kids,
                title_from_filename: tff,
                delete_local_after: del,
                parent_folder_id,
            };
            if c.report(c.service.update_watched_folder(c.watch_id(id), opts))
                .is_some()
            {
                c.status("Watch options saved");
            }
        })
    });
    window.on_set_watch_paused(|id, paused| {
        with_ctx(|c| {
            let _ = c.report(c.service.set_watch_paused(c.watch_id(id), paused));
            c.scan_watches_in_background();
        })
    });
    window.on_confirm_watch(|id, upload_all| {
        with_ctx(|c| {
            if c.report(c.service.confirm_watch_batch(c.watch_id(id), upload_all))
                .is_some()
            {
                c.status(if upload_all {
                    "Queuing the whole folder; the daily limit spreads uploads over days"
                } else {
                    "Watch kept paused; nothing was queued"
                });
                c.scan_watches_in_background();
            }
        })
    });
    window.on_watch_show_more(|| {
        with_ctx(|c| {
            let shown = c.state.borrow().watch_shown.max(WATCH_ROWS_PAGE);
            c.state.borrow_mut().watch_shown = shown + WATCH_ROWS_PAGE;
            c.load_watches();
        })
    });
    window.on_remove_watch(|id| {
        with_ctx(|c| {
            if let Some(w) = c.ui() {
                w.set_uploads_tab(0);
            }
            if c.report(c.service.remove_watched_folder(c.watch_id(id)))
                .is_some()
            {
                c.status("Stopped watching; files were kept");
            }
        })
    });
    window.on_retry_job(|id| {
        with_ctx(|c| {
            let _ = c.report(c.service.retry_job(id as i64));
        })
    });
    window.on_cancel_job(|id| {
        with_ctx(|c| {
            let _ = c.report(c.service.cancel_job(id as i64));
        })
    });
    window.on_save_job(|id, title, description, vis, folder| {
        with_ctx(|c| {
            let folder_id = vm::job_folder_at(&c.state.borrow().folder_ids, folder);
            let edit = JobEdit {
                title: Some(title.into()),
                description: Some(description.into()),
                visibility: Some(visibility_at(vis)),
                made_for_kids: None,
                folder_id: Some(folder_id),
            };
            let _ = c.report(c.service.edit_job(id as i64, edit));
        })
    });
    window.on_clear_finished(|| {
        with_ctx(|c| {
            let _ = c.report(c.service.clear_finished());
        })
    });
    window.on_unblock(|| {
        with_ctx(|c| {
            for s in [UploadState::BlockedAuth, UploadState::BlockedLimit] {
                c.report(c.service.unblock(s));
            }
        })
    });
    window.on_pause_queue(|| {
        with_ctx(|c| {
            let _ = c.report(c.service.pause_queue());
        })
    });
    window.on_resume_queue(|| {
        with_ctx(|c| {
            let _ = c.report(c.service.resume_queue());
        })
    });
    window.on_change_thumbnail(|id| {
        let Some(file) = rfd::FileDialog::new()
            .add_filter("Images", &["jpg", "jpeg", "png"])
            .pick_file()
        else {
            return;
        };
        with_ctx(|c| {
            let svc = c.service.clone();
            let weak = c.window.clone();
            let id = id.to_string();
            c.status("Uploading thumbnail...");
            c.rt.spawn(async move {
                let r = svc.set_thumbnail(&id, &file).await;
                let _ = weak.upgrade_in_event_loop(move |w| {
                    w.set_status_text(match r {
                        Ok(()) => "Thumbnail updated".into(),
                        Err(e) => format!("Thumbnail failed: {e}").into(),
                    });
                });
            });
        })
    });
    window.on_save_details(|id, title, desc, vis| {
        with_ctx(|c| {
            let svc = c.service.clone();
            let weak = c.window.clone();
            let id = id.to_string();
            let meta = VideoMetadata {
                title: title.to_string(),
                description: desc.to_string(),
                visibility: visibility_at(vis),
                made_for_kids: None,
                tags: None,
            };
            c.rt.spawn(async move {
                let r = svc.edit_metadata(&id, meta).await;
                let _ = weak.upgrade_in_event_loop(move |w| {
                    w.set_status_text(match r {
                        Ok(()) => "Saved".into(),
                        Err(e) => format!("Save failed: {e}").into(),
                    });
                });
            });
        })
    });

    let events = service.subscribe();
    std::thread::spawn(move || {
        while let Ok(ev) = events.recv() {
            if slint::invoke_from_event_loop(move || with_ctx(|c| c.handle(ev))).is_err() {
                break;
            }
        }
    });

    let svc = service.clone();
    rt.spawn(async move {
        let mut last_scan = std::time::Instant::now() - WATCH_SCAN_TICK;
        loop {
            if last_scan.elapsed() >= WATCH_SCAN_TICK {
                last_scan = std::time::Instant::now();
                let s = svc.clone();
                tokio::task::spawn_blocking(move || s.scan_due_watched_folders());
            }
            let worked = svc.run_queue_tick().await.unwrap_or(0);
            let worked = worked + svc.run_persist_tick().await.unwrap_or(0);
            svc.poll_connection().await;
            let delay = if worked > 0 { 100 } else { 1000 };
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    });

    window.set_status_text(label.into());
    ctx.load_folders();
    ctx.load_settings();
    ctx.guard_live_backend();
    if info.mode == BackendMode::Webview {
        window.set_connection(ConnectionInfo {
            state: 0,
            text: "Loading YouTube Studio...".into(),
        });
    } else {
        ctx.check_connection();
    }
    ctx.load_queue();
    ctx.load_videos();
    ctx.refresh_remote();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_ui_roundtrip() {
        let s = Settings {
            backend: BackendMode::Cdp,
            chunk_size: 8 * MIB,
            grace_period_secs: 5400,
            ..Default::default()
        };
        let back = settings_from_ui(&settings_to_ui(&s, &[]), &[]).unwrap();
        assert_eq!(back, s);
        let mut d = settings_to_ui(&s, &[]);
        d.max_concurrent = "two".into();
        assert!(settings_from_ui(&d, &[]).is_err());
    }
}
