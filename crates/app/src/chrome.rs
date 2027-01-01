use std::time::Duration;

use slint::winit_030::winit::window::ResizeDirection;
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Timer};

use crate::MainWindow;

fn release_pointer(ui: &MainWindow) {
    let weak = ui.as_weak();
    Timer::single_shot(Duration::from_millis(0), move || {
        if let Some(ui) = weak.upgrade() {
            let w = ui.window();
            w.dispatch_event(slint::platform::WindowEvent::PointerReleased {
                position: slint::LogicalPosition::new(-1.0, -1.0),
                button: slint::platform::PointerEventButton::Left,
            });
            w.dispatch_event(slint::platform::WindowEvent::PointerExited);
        }
    });
}

pub fn wire(ui: &MainWindow) {
    let weak = ui.as_weak();
    ui.on_win_drag(move || {
        let Some(ui) = weak.upgrade() else { return };
        ui.window().with_winit_window(|w| {
            let _ = w.drag_window();
        });
        release_pointer(&ui);
    });

    let weak = ui.as_weak();
    ui.on_win_resize(move |dir| {
        let Some(ui) = weak.upgrade() else { return };
        let dir = match dir.as_str() {
            "n" => ResizeDirection::North,
            "s" => ResizeDirection::South,
            "e" => ResizeDirection::East,
            "w" => ResizeDirection::West,
            "se" => ResizeDirection::SouthEast,
            _ => return,
        };
        ui.window().with_winit_window(|w| {
            let _ = w.drag_resize_window(dir);
        });
        release_pointer(&ui);
    });

    let weak = ui.as_weak();
    ui.on_win_btn(move |b| {
        let Some(ui) = weak.upgrade() else { return };
        let w = ui.window();
        match b.as_str() {
            "min" => w.set_minimized(true),
            "max" => w.set_maximized(!w.is_maximized()),
            "close" => {
                let _ = slint::quit_event_loop();
            }
            _ => {}
        }
        ui.set_is_maximized(w.is_maximized());
    });
}
