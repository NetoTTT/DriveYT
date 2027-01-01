mod glue;
mod webview;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use driveyt_core::models::{Video, Visibility};
use driveyt_core::{AppService, BackendMode, MockDriver, Store, StudioDriver, ThumbnailCache};
use driveyt_studio::webview::file_base_url;
use driveyt_studio::{CdpStudioDriver, HttpThumbnailFetcher, PageLink, WebviewStudioDriver};

slint::include_modules!();

mod chrome;

/// CLI flags and DRIVEYT_CDP override the mode saved in settings for this run only.
fn backend_override() -> Option<(BackendMode, Option<String>)> {
    let mut args = std::env::args().skip(1);
    let mut out = match std::env::var("DRIVEYT_CDP") {
        Ok(url) if !url.is_empty() => Some((BackendMode::Cdp, Some(url))),
        _ => None,
    };
    while let Some(a) = args.next() {
        match a.as_str() {
            "--mock" => out = Some((BackendMode::Mock, None)),
            "--cdp" => out = Some((BackendMode::Cdp, args.next())),
            "--webview" => out = Some((BackendMode::Webview, None)),
            _ => {}
        }
    }
    out
}

fn mock_driver() -> MockDriver {
    let videos = (1..=137)
        .map(|i| Video {
            id: format!("mock{i:05}"),
            title: format!("Sample video {i}"),
            description: format!("Mock description {i}"),
            visibility: match i % 3 {
                0 => Visibility::Public,
                1 => Visibility::Private,
                _ => Visibility::Unlisted,
            },
            duration_secs: Some(30 + i * 17),
            status: Some("VIDEO_STATUS_PROCESSED".into()),
            published_at: Some(1_700_000_000 + i as i64 * 86_400),
            view_count: Some(i * 31 % 997),
            ..Default::default()
        })
        .collect();
    let mut driver = MockDriver::default();
    driver.videos = videos;
    driver.with_chunk_size(2 * 1024 * 1024).with_polls(3)
}

fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("DriveYT");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = data_dir();
    let log_path = dir.join("logs").join("driveyt.log");
    driveyt_core::log::init(&log_path);
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        driveyt_core::log::write("panic", &info.to_string());
        default_hook(info);
    }));
    let disk = Store::open(dir.join("driveyt.db"))?;
    let settings = disk.load_settings()?;
    let (mode, url) = match backend_override() {
        Some((m, u)) => (m, u.unwrap_or_else(|| settings.debug_url.clone())),
        None => (settings.backend, settings.debug_url.clone()),
    };
    driveyt_core::log::write(
        "app",
        &format!(
            "start v{} backend={}",
            env!("CARGO_PKG_VERSION"),
            mode.as_str()
        ),
    );
    let config = settings.queue_config();
    let link = Arc::new(PageLink::default());
    let (service, label) = match mode {
        BackendMode::Mock => {
            let svc =
                AppService::with_config(Arc::new(mock_driver()), Store::open_in_memory()?, config)?
                    .with_settings_store(Arc::new(Mutex::new(disk)));
            (svc, "Mock driver (no YouTube access)".to_string())
        }
        BackendMode::Webview => {
            let driver: Arc<dyn StudioDriver> = Arc::new(
                WebviewStudioDriver::webview(
                    Arc::new(webview::UiPort),
                    link.clone(),
                    file_base_url(),
                )
                .with_chunk_size(settings.chunk_size),
            );
            let svc = AppService::with_config(driver, disk, config)?;
            (svc, "YouTube Studio in the built-in browser".to_string())
        }
        BackendMode::Cdp => {
            let driver: Arc<dyn StudioDriver> =
                Arc::new(CdpStudioDriver::new(url.clone()).with_chunk_size(settings.chunk_size));
            let svc = AppService::with_config(driver, disk, config)?;
            (svc, format!("Studio over CDP at {url}"))
        }
    };
    let thumbs_dir = match mode {
        BackendMode::Mock => std::env::temp_dir().join("driveyt-mock-thumbnails"),
        _ => dir.join("thumbnails-320"),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let cache = ThumbnailCache::new(thumbs_dir, Arc::new(HttpThumbnailFetcher::default()));
    let service = Arc::new(service.with_thumbnail_cache(cache));
    let window = MainWindow::new()?;
    let info = glue::AppInfo {
        label,
        default_profile_dir: dir.join("chrome-profile"),
        mode,
        log_path,
    };
    glue::wire(&window, service, runtime.handle().clone(), info);
    chrome::wire(&window);
    if mode == BackendMode::Webview {
        webview::start(
            &window,
            link,
            webview::profile_dir(&dir),
            Box::new(glue::on_studio_ready),
        );
    }
    window.run()?;
    Ok(())
}
