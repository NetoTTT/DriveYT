use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Timer, TimerMode};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::{Rect, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

use crate::{LoginHost, MainWindow};

pub struct Keep;

pub fn init() -> Result<Keep, String> {
    Ok(Keep)
}

thread_local! {
    static ENV: RefCell<Option<ICoreWebView2Environment>> = const { RefCell::new(None) };
}

/// Every WebView2 on the profile must share ONE environment: with several, closing one
/// controller (the sign-in window) crashes the shared browser process and the other webviews.
fn with_shared_env(b: WebViewBuilder<'_>) -> WebViewBuilder<'_> {
    match ENV.with(|e| e.borrow().clone()) {
        Some(env) => b.with_environment(env),
        None => b,
    }
}

pub fn remember(wv: &WebView) {
    ENV.with(|e| {
        if e.borrow().is_none() {
            *e.borrow_mut() = Some(wv.environment());
        }
    });
}

/// Hidden 1x1 child of the main window. `None` until the native window exists.
pub fn build_studio(window: &MainWindow, b: WebViewBuilder<'_>) -> Option<wry::Result<WebView>> {
    let b = with_shared_env(b)
        .with_https_scheme(true)
        .with_visible(false)
        .with_bounds(Rect {
            position: LogicalPosition::new(0, 0).into(),
            size: LogicalSize::new(1, 1).into(),
        });
    window.window().with_winit_window(|w| b.build_as_child(w))
}

pub struct LoginWindow {
    host: LoginHost,
    wv: Rc<RefCell<Option<WebView>>>,
}

impl LoginWindow {
    pub fn open(on_close: impl Fn() + 'static) -> Result<LoginWindow, String> {
        let host = LoginHost::new().map_err(|e| e.to_string())?;
        host.window()
            .set_size(slint::LogicalSize::new(520.0, 720.0));
        host.show().map_err(|e| e.to_string())?;
        host.window().on_close_requested(move || {
            on_close();
            slint::CloseRequestResponse::HideWindow
        });
        let wv: Rc<RefCell<Option<WebView>>> = Rc::default();
        let slot = Rc::downgrade(&wv);
        let weak = host.as_weak();
        let tries = Cell::new(0u32);
        let timer = Rc::new(Timer::default());
        let t2 = timer.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(50), move || {
            tries.set(tries.get() + 1);
            let (Some(h), Some(slot)) = (weak.upgrade(), slot.upgrade()) else {
                return t2.stop();
            };
            let built = h
                .window()
                .with_winit_window(|w| super::build_login(|b| with_shared_env(b).build(w)));
            match built {
                None if tries.get() < 200 => {}
                None => t2.stop(),
                Some(r) => {
                    t2.stop();
                    match r {
                        Ok(v) => {
                            remember(&v);
                            *slot.borrow_mut() = Some(v);
                        }
                        Err(e) => driveyt_core::log::write(
                            "webview",
                            &format!("sign-in webview failed: {e}"),
                        ),
                    }
                }
            }
        });
        std::mem::forget(timer);
        Ok(LoginWindow { host, wv })
    }

    pub fn focus(&self) {
        let _ = self.host.show();
        self.host.window().with_winit_window(|w| w.focus_window());
    }
}

impl Drop for LoginWindow {
    fn drop(&mut self) {
        self.wv.borrow_mut().take();
        let _ = self.host.hide();
    }
}
