//! Embedded-webview backend host: a hidden studio.youtube.com webview that runs the
//! bridge calls, and a visible sign-in window. Both share one DriveYT-owned profile.
//! Everything here runs on the UI (Slint event loop) thread.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use driveyt_core::log;
use driveyt_studio::webview::{FILE_SCHEME, SIGN_IN_URL, STUDIO_URL};
use driveyt_studio::{PageLink, WebviewPort};
use slint::Timer;
use wry::http::{Request, Response, header};
use wry::{PageLoadEvent, RequestAsyncResponder, WebContext, WebView, WebViewBuilder, WebViewId};

use crate::MainWindow;

const STUDIO_ORIGIN: &str = "https://studio.youtube.com";

/// Profile dir owned by DriveYT: %APPDATA%/DriveYT/webview-profile on Windows,
/// $XDG_DATA_HOME/DriveYT/webview-profile (or ~/.local/share) elsewhere.
pub fn profile_dir(app_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        return app_dir.join("webview-profile");
    }
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| app_dir.to_path_buf());
    base.join("DriveYT").join("webview-profile")
}

struct Host {
    link: Arc<PageLink>,
    ctx: RefCell<WebContext>,
    studio: RefCell<Option<WebView>>,
    loaded: Cell<bool>,
    login: RefCell<Option<platform::LoginWindow>>,
    on_ready: Box<dyn Fn()>,
    _keep: platform::Keep,
}

thread_local! {
    static HOST: RefCell<Option<Rc<Host>>> = const { RefCell::new(None) };
}

fn host() -> Option<Rc<Host>> {
    HOST.with(|h| h.borrow().clone())
}

/// Sends bridge scripts from the async driver to the UI thread.
pub struct UiPort;

impl WebviewPort for UiPort {
    fn eval(&self, id: u64, js: String, link: Arc<PageLink>) {
        let fallback = link.clone();
        let sent = slint::invoke_from_event_loop(move || {
            let Some(h) = host() else {
                return link.pending.fail(id, "Studio webview is not running");
            };
            if !h.loaded.get() {
                return link.pending.fail(id, "Studio page is still loading");
            }
            match h.studio.borrow().as_ref() {
                Some(wv) => {
                    if let Err(e) = wv.evaluate_script(&js) {
                        link.pending.fail(id, &e.to_string());
                    }
                }
                None => link.pending.fail(id, "Studio webview is not running"),
            }
        });
        if sent.is_err() {
            fallback.pending.fail(id, "DriveYT window closed");
        }
    }
}

fn serve_file(link: Arc<PageLink>, req: Request<Vec<u8>>, responder: RequestAsyncResponder) {
    let path = req.uri().path().to_string();
    std::thread::spawn(move || {
        let builder = Response::builder()
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, STUDIO_ORIGIN)
            .header(header::CACHE_CONTROL, "no-store");
        let resp = match link.tokens.serve(&path) {
            Ok(bytes) => builder
                .status(200)
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(Cow::Owned(bytes)),
            Err(e) => {
                log::write(
                    "webview",
                    &format!("file protocol {} {}", e.status, e.reason),
                );
                builder
                    .status(e.status)
                    .body(Cow::Borrowed(e.reason.as_bytes()))
            }
        };
        if let Ok(r) = resp {
            responder.respond(r);
        }
    });
}

fn host_of(url: &str) -> &str {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split(['/', '?', '#']).next())
        .unwrap_or_default()
}

fn on_studio_page(ev: PageLoadEvent, url: String) {
    let Some(h) = host() else { return };
    match ev {
        PageLoadEvent::Started => {
            h.loaded.set(false);
            h.link.on_navigation();
        }
        PageLoadEvent::Finished => {
            log::write(
                "webview",
                &format!("studio page loaded on {}", host_of(&url)),
            );
            h.loaded.set(true);
            Timer::single_shot(Duration::from_millis(0), || {
                if let Some(h) = host() {
                    (h.on_ready)();
                }
            });
        }
    }
}

fn studio_builder(ctx: &mut WebContext, link: Arc<PageLink>) -> WebViewBuilder<'_> {
    let ipc = link.clone();
    WebViewBuilder::new_with_web_context(ctx)
        .with_url(STUDIO_URL)
        .with_ipc_handler(move |req: Request<String>| {
            ipc.pending.handle_message(req.body());
        })
        .with_on_page_load_handler(on_studio_page)
        .with_asynchronous_custom_protocol(
            FILE_SCHEME.into(),
            move |_id: WebViewId, req, responder| serve_file(link.clone(), req, responder),
        )
}

/// Builds the sign-in webview with the shared context; `build` attaches it to a window.
fn build_login(
    build: impl FnOnce(WebViewBuilder<'_>) -> wry::Result<WebView>,
) -> Result<WebView, String> {
    let h = host().ok_or("the built-in browser is not running")?;
    let mut ctx = h.ctx.borrow_mut();
    build(login_builder(&mut ctx)).map_err(|e| e.to_string())
}

fn login_builder(ctx: &mut WebContext) -> WebViewBuilder<'_> {
    WebViewBuilder::new_with_web_context(ctx)
        .with_url(SIGN_IN_URL)
        .with_on_page_load_handler(|ev, url| {
            if matches!(ev, PageLoadEvent::Finished) && host_of(&url) == "studio.youtube.com" {
                Timer::single_shot(Duration::from_millis(0), finish_sign_in);
            }
        })
}

/// Starts the hidden Studio webview once the main window has a native handle.
/// `on_ready` runs on every finished Studio page load.
pub fn start(window: &MainWindow, link: Arc<PageLink>, profile: PathBuf, on_ready: Box<dyn Fn()>) {
    let _ = std::fs::create_dir_all(&profile);
    let keep = match platform::init() {
        Ok(k) => k,
        Err(e) => return log::write("webview", &format!("init failed: {e}")),
    };
    let h = Rc::new(Host {
        link,
        ctx: RefCell::new(WebContext::new(Some(profile))),
        studio: RefCell::new(None),
        loaded: Cell::new(false),
        login: RefCell::new(None),
        on_ready,
        _keep: keep,
    });
    HOST.with(|c| *c.borrow_mut() = Some(h));
    let weak = slint::ComponentHandle::as_weak(window);
    let tries = Rc::new(Cell::new(0u32));
    let timer = Rc::new(Timer::default());
    let t2 = timer.clone();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(50),
        move || {
            tries.set(tries.get() + 1);
            let (Some(w), Some(h)) = (weak.upgrade(), host()) else {
                return t2.stop();
            };
            let built = {
                let mut ctx = h.ctx.borrow_mut();
                platform::build_studio(&w, studio_builder(&mut ctx, h.link.clone()))
            };
            match built {
                None if tries.get() < 200 => {}
                None => {
                    log::write("webview", "main window never got a native handle");
                    t2.stop();
                }
                Some(Ok(wv)) => {
                    platform::remember(&wv);
                    *h.studio.borrow_mut() = Some(wv);
                    log::write("webview", "studio webview created");
                    t2.stop();
                }
                Some(Err(e)) => {
                    log::write("webview", &format!("studio webview failed: {e}"));
                    t2.stop();
                }
            }
        },
    );
    std::mem::forget(timer);
}

/// Opens (or focuses) the sign-in window on the shared profile. The user signs in there;
/// nothing is typed or submitted by DriveYT.
pub fn open_sign_in() -> Result<(), String> {
    let h = host().ok_or("the built-in browser is not running")?;
    if let Some(l) = h.login.borrow().as_ref() {
        l.focus();
        return Ok(());
    }
    let login = platform::LoginWindow::open(|| {
        Timer::single_shot(Duration::from_millis(0), close_sign_in);
    })?;
    *h.login.borrow_mut() = Some(login);
    log::write("webview", "sign-in window opened");
    Ok(())
}

pub fn close_sign_in() {
    if let Some(h) = host() {
        let l = h.login.borrow_mut().take();
        drop(l);
    }
}

fn finish_sign_in() {
    log::write("webview", "sign-in reached Studio");
    close_sign_in();
    reload_studio();
}

pub fn reload_studio() {
    if let Some(h) = host()
        && let Some(wv) = h.studio.borrow().as_ref()
    {
        h.loaded.set(false);
        h.link.on_navigation();
        if let Err(e) = wv.load_url(STUDIO_URL) {
            log::write("webview", &format!("reload failed: {e}"));
        }
    }
}

/// Clears the profile's cookies and site data (Google/YouTube session) and reloads Studio.
pub fn sign_out() -> Result<(), String> {
    let h = host().ok_or("the built-in browser is not running")?;
    close_sign_in();
    if let Some(wv) = h.studio.borrow().as_ref() {
        wv.clear_all_browsing_data().map_err(|e| e.to_string())?;
    }
    h.link.forget_session();
    log::write("webview", "signed out (profile browsing data cleared)");
    Timer::single_shot(Duration::from_millis(500), reload_studio);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_parsed() {
        assert_eq!(
            host_of("https://studio.youtube.com/channel/UC1"),
            "studio.youtube.com"
        );
        assert_eq!(
            host_of("https://accounts.google.com?x"),
            "accounts.google.com"
        );
        assert_eq!(host_of("about:blank"), "");
        assert!(profile_dir(Path::new("X")).ends_with("webview-profile"));
    }
}
