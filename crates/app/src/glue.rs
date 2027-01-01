use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use driveyt_core::driver::VideoMetadata;
use driveyt_core::models::{UploadState, Visibility};
use driveyt_core::{
    AppService, BulkReport, CoreResult, EnqueueOptions, JobEdit, PlaylistLink, ServiceEvent,
    VideoListRequest, VideoSort,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use tokio::runtime::Handle;

use driveyt_core::{BackendMode, ConnectionStatus, Settings};
use driveyt_studio::{ChromeLaunch, find_chrome};

use crate::{
    ConnectionInfo, FolderItem, JobItem, MainWindow, SettingsData, VideoDetails, VideoItem,
};

pub struct AppInfo {
    pub label: String,
    pub default_profile_dir: PathBuf,
}

const MIB: u64 = 1024 * 1024;

fn settings_to_ui(s: &Settings) -> SettingsData {
    SettingsData {
        backend_index: match s.backend {
            BackendMode::Mock => 0,
            BackendMode::Studio => 1,
        },
        debug_url: s.debug_url.clone().into(),
        max_concurrent: s.max_concurrent.to_string().into(),
        chunk_mib: format!("{}", s.chunk_size as f64 / MIB as f64).into(),
        delete_local_default: s.delete_local_default,
        grace_hours: format!("{}", s.grace_period_secs as f64 / 3600.0).into(),
        recycle_bin: s.use_recycle_bin,
        chrome_path: s.chrome_path.clone().into(),
        profile_dir: s.chrome_profile_dir.clone().into(),
    }
}

fn settings_from_ui(d: &SettingsData) -> Result<Settings, String> {
    let num = |v: &SharedString, what: &str| -> Result<f64, String> {
        v.trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or_else(|| format!("{what} must be a number"))
    };
    Ok(Settings {
        backend: if d.backend_index == 1 {
            BackendMode::Studio
        } else {
            BackendMode::Mock
        },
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
    })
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

const VISIBILITIES: [Visibility; 3] = [
    Visibility::Private,
    Visibility::Unlisted,
    Visibility::Public,
];
const SORTS: [VideoSort; 5] = [
    VideoSort::PublishedDesc,
    VideoSort::PublishedAsc,
    VideoSort::TitleAsc,
    VideoSort::TitleDesc,
    VideoSort::ViewsDesc,
];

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
    dropped_files: Vec<PathBuf>,
}

fn visibility_at(i: i32) -> Visibility {
    VISIBILITIES.get(i as usize).copied().unwrap_or_default()
}

fn visibility_index(v: Visibility) -> i32 {
    VISIBILITIES.iter().position(|x| *x == v).unwrap_or(0) as i32
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn load_image(path: Option<&Path>) -> Option<slint::Image> {
    path.and_then(|p| slint::Image::load_from_path(p).ok())
}

fn date_text(ts: Option<i64>) -> String {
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

struct Ctx {
    window: Weak<MainWindow>,
    service: Arc<AppService>,
    rt: Handle,
    state: Rc<RefCell<UiState>>,
    default_profile_dir: PathBuf,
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
            w.set_settings(settings_to_ui(&s));
        }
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
        let s = match settings_from_ui(&d) {
            Ok(s) => s,
            Err(e) => return self.status(format!("Error: {e}")),
        };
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
        let s = match settings_from_ui(&d) {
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
            }
            let names: Vec<SharedString> = tree
                .iter()
                .map(|n| format!("{}{}", "  ".repeat(n.depth as usize), n.name).into())
                .collect();
            let mut job_names: Vec<SharedString> = vec!["(no folder)".into()];
            job_names.extend(names.iter().cloned());
            w.set_folder_names(model(names));
            w.set_job_folder_names(model(job_names));
            let items = tree
                .into_iter()
                .map(|n| FolderItem {
                    id: n.id as i32,
                    name: n.name.into(),
                    depth: n.depth as i32,
                    linked: n.playlist_id.is_some(),
                })
                .collect();
            w.set_folders(model(items));
        }
        self.sync_linked();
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
            if svc.fetch_thumbnails(&ids).await > 0 {
                let _ = weak.upgrade_in_event_loop(|_| with_ctx(|c| c.load_videos()));
            }
        });
    }

    fn sync_selection(&self) {
        let Some(w) = self.ui() else { return };
        let s = self.state.borrow();
        w.set_selection_count(s.checked.len() as i32);
        w.set_page_all_checked(
            !s.page_ids.is_empty() && s.page_ids.iter().all(|id| s.checked.contains(id)),
        );
    }

    fn set_checked(&self, ids: &[String], on: bool) {
        {
            let mut s = self.state.borrow_mut();
            for id in ids {
                if on {
                    s.checked.insert(id.clone());
                } else {
                    s.checked.remove(id);
                }
            }
        }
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

    fn folder_at(&self, index: i32) -> Option<i64> {
        self.state.borrow().folder_ids.get(index as usize).copied()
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
        w.set_queue_summary(
            format!(
                "{} active, {} done, {} failed, {} blocked",
                snap.active, snap.finished, snap.failed, snap.blocked
            )
            .into(),
        );
        w.set_queue_paused(snap.paused);
        w.set_queue_pause_reason(snap.pause_reason.clone().unwrap_or_default().into());
        let folder_ids = self.state.borrow().folder_ids.clone();
        let items = snap
            .jobs
            .into_iter()
            .map(|j| JobItem {
                can_edit: j.can_edit,
                description: j.description.into(),
                visibility_index: visibility_index(j.visibility),
                folder_index: j
                    .folder_id
                    .and_then(|f| folder_ids.iter().position(|x| *x == f))
                    .map_or(0, |i| i as i32 + 1),
                id: j.id as i32,
                title: j.title.into(),
                state: j.state.as_str().into(),
                progress: j.progress,
                error: j.error.unwrap_or_default().into(),
                can_retry: j.can_retry,
                can_cancel: j.can_cancel,
            })
            .collect();
        w.set_jobs(model(items));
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
        let mut s = self.state.borrow_mut();
        s.checked.retain(|id| kept.contains(id));
        if s.selected.as_ref().is_some_and(|id| !kept.contains(id)) {
            s.selected = None;
        }
        s.drag_ids.retain(|id| kept.contains(id));
    }

    fn handle(&self, ev: ServiceEvent) {
        match ev {
            ServiceEvent::VideosChanged => {
                self.prune_selection();
                self.load_videos();
            }
            ServiceEvent::FoldersChanged => {
                self.load_folders();
                self.load_videos();
            }
            ServiceEvent::QueueChanged => self.load_queue(),
            ServiceEvent::ConnectionChanged(st) => {
                if let Some(w) = self.ui() {
                    w.set_connection(connection_to_ui(&st));
                }
            }
            ServiceEvent::Error(e) => self.status(format!("Error: {e}")),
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
        let recursive = files.iter().any(|p| p.is_dir());
        self.enqueue(
            files,
            w.get_upload_visibility(),
            w.get_upload_delete(),
            recursive,
        );
    }

    fn enqueue(&self, paths: Vec<PathBuf>, vis: i32, delete_local: bool, recursive: bool) {
        if paths.is_empty() {
            return;
        }
        let folder_id = self.state.borrow().request.filter.folder_id;
        let opts = EnqueueOptions {
            folder_id,
            visibility: visibility_at(vis),
            delete_local_after: delete_local,
            recursive,
            title_from_filename: self
                .ui()
                .is_some_and(|w| w.get_upload_title_from_filename()),
            ..Default::default()
        };
        if let Some(rep) = self.report(self.service.enqueue(&paths, &opts)) {
            self.status(format!(
                "Queued {}, skipped {}",
                rep.added.len(),
                rep.skipped.len()
            ));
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
                let first = {
                    let mut s = c.state.borrow_mut();
                    s.dropped_files.push(path.clone());
                    s.dropped_files.len() == 1
                };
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
    });

    window.set_active_mode(label.clone().into());
    window.on_settings_opened(|| with_ctx(|c| c.load_settings()));
    window.on_save_settings(|d| with_ctx(|c| c.save_settings(d)));
    window.on_check_connection(|| with_ctx(|c| c.check_connection()));
    window.on_launch_chrome(|d| with_ctx(|c| c.launch_chrome(d)));
    CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));

    window.on_select_folder(|id| {
        with_ctx(|c| {
            {
                let mut s = c.state.borrow_mut();
                s.request.filter.folder_id = (id >= 0).then_some(id as i64);
                s.request.page = 0;
            }
            if let Some(w) = c.ui() {
                w.set_selected_folder(id);
            }
            c.sync_linked();
            c.load_videos();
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
    window.on_clear_selection(|| {
        with_ctx(|c| {
            let ids = c.checked_ids();
            c.set_checked(&ids, false);
        })
    });
    window.on_bulk_add(|idx| {
        with_ctx(|c| {
            let Some(folder) = c.folder_at(idx) else {
                return;
            };
            let (svc, ids) = (c.service.clone(), c.checked_ids());
            c.spawn_bulk("Add to folder", async move {
                svc.bulk_add_to_folder(folder, &ids).await
            });
        })
    });
    window.on_bulk_move(|idx| {
        with_ctx(|c| {
            let Some(to) = c.folder_at(idx) else { return };
            let from = c.state.borrow().request.filter.folder_id;
            let (svc, ids) = (c.service.clone(), c.checked_ids());
            c.spawn_bulk("Move to folder", async move {
                svc.bulk_move_to_folder(&ids, from, to).await
            });
        })
    });
    window.on_bulk_remove(|| {
        with_ctx(|c| {
            let Some(folder) = c.state.borrow().request.filter.folder_id else {
                c.status("Select a folder first");
                return;
            };
            let (svc, ids) = (c.service.clone(), c.checked_ids());
            c.spawn_bulk("Remove from folder", async move {
                svc.bulk_remove_from_folder(folder, &ids).await
            });
        })
    });
    window.on_bulk_visibility(|vis| {
        with_ctx(|c| {
            let (svc, ids) = (c.service.clone(), c.checked_ids());
            let vis = visibility_at(vis);
            c.spawn_bulk("Set visibility", async move {
                svc.bulk_set_visibility(&ids, vis).await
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
                s.request.filter.visibility = (vis > 0).then(|| visibility_at(vis - 1));
                s.request.sort = SORTS.get(sort as usize).copied().unwrap_or_default();
                s.request.page = 0;
            }
            c.load_videos();
        })
    });
    window.on_page_requested(|p| {
        with_ctx(|c| {
            c.state.borrow_mut().request.page = p.max(0) as u32;
            c.load_videos();
        })
    });
    window.on_refresh(|| with_ctx(|c| c.refresh_remote()));
    window.on_drag_video(|id| {
        with_ctx(|c| {
            let mut s = c.state.borrow_mut();
            s.drag_ids = if s.checked.contains(id.as_str()) {
                s.checked.iter().cloned().collect()
            } else {
                vec![id.to_string()]
            };
        })
    });
    window.on_drop_on_folder(|folder, copy| {
        with_ctx(|c| {
            let (ids, from) = {
                let mut s = c.state.borrow_mut();
                (std::mem::take(&mut s.drag_ids), s.request.filter.folder_id)
            };
            if ids.is_empty() || folder < 0 {
                return;
            }
            let to = folder as i64;
            if from == Some(to) {
                return;
            }
            let svc = c.service.clone();
            if copy || from.is_none() {
                c.spawn_bulk("Add to folder", async move {
                    svc.bulk_add_to_folder(to, &ids).await
                });
            } else {
                c.spawn_bulk("Move to folder", async move {
                    svc.bulk_move_to_folder(&ids, from, to).await
                });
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
    window.on_pick_folder(|vis, del| {
        let dirs = rfd::FileDialog::new().pick_folders().unwrap_or_default();
        with_ctx(|c| c.enqueue(dirs, vis, del, true));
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
            let folder_id = usize::try_from(folder - 1)
                .ok()
                .and_then(|i| c.state.borrow().folder_ids.get(i).copied());
            let edit = JobEdit {
                title: Some(title.into()),
                description: Some(description.into()),
                visibility: Some(visibility_at(vis)),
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
        loop {
            let worked = svc.run_queue_tick().await.unwrap_or(0);
            svc.poll_connection().await;
            let delay = if worked > 0 { 100 } else { 1000 };
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    });

    window.set_status_text(label.into());
    ctx.load_settings();
    ctx.check_connection();
    ctx.load_folders();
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
            backend: BackendMode::Studio,
            chunk_size: 8 * MIB,
            grace_period_secs: 5400,
            ..Default::default()
        };
        let back = settings_from_ui(&settings_to_ui(&s)).unwrap();
        assert_eq!(back, s);
        let mut d = settings_to_ui(&s);
        d.max_concurrent = "two".into();
        assert!(settings_from_ui(&d).is_err());
    }
}
