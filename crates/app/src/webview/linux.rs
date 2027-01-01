use std::time::Duration;

use gtk::prelude::*;
use slint::{Timer, TimerMode};
use wry::{WebView, WebViewBuilder, WebViewBuilderExtUnix};

use crate::MainWindow;

/// Keeps the off-screen GTK window that hosts the hidden Studio webview.
pub struct Keep {
    win: gtk::Window,
}

/// Starts GTK and pumps it from the Slint event loop (Slint runs on winit).
pub fn init() -> Result<Keep, String> {
    gtk::init().map_err(|e| e.to_string())?;
    let t = Timer::default();
    t.start(TimerMode::Repeated, Duration::from_millis(16), || {
        let mut n = 0;
        while n < 64 && gtk::events_pending() {
            gtk::main_iteration_do(false);
            n += 1;
        }
    });
    std::mem::forget(t);
    let win = gtk::Window::new(gtk::WindowType::Popup);
    win.set_title("DriveYT Studio");
    win.set_accept_focus(false);
    win.set_default_size(64, 64);
    win.move_(-4000, -4000);
    Ok(Keep { win })
}

pub fn remember(_wv: &WebView) {}

/// Hidden webview in the off-screen GTK popup window.
pub fn build_studio(_window: &MainWindow, b: WebViewBuilder<'_>) -> Option<wry::Result<WebView>> {
    let keep = super::host()?;
    let win = &keep._keep.win;
    let r = b.build_gtk(win);
    win.show_all();
    win.move_(-4000, -4000);
    Some(r)
}

pub struct LoginWindow {
    win: gtk::Window,
    wv: Option<WebView>,
}

impl LoginWindow {
    pub fn open(on_close: impl Fn() + 'static) -> Result<LoginWindow, String> {
        let win = gtk::Window::new(gtk::WindowType::Toplevel);
        win.set_title("Sign in to YouTube - DriveYT");
        win.set_default_size(520, 720);
        win.set_position(gtk::WindowPosition::Center);
        win.connect_delete_event(move |_, _| {
            on_close();
            gtk::glib::Propagation::Stop
        });
        let wv = super::build_login(|b| b.build_gtk(&win))?;
        win.show_all();
        Ok(LoginWindow { win, wv: Some(wv) })
    }

    pub fn focus(&self) {
        self.win.present();
    }
}

impl Drop for LoginWindow {
    fn drop(&mut self) {
        self.wv.take();
        unsafe { self.win.destroy() };
    }
}
