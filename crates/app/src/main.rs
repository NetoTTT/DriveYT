mod glue;

use std::path::PathBuf;
use std::sync::Arc;

use driveyt_core::models::{Video, Visibility};
use driveyt_core::{AppService, MockDriver, Store, StudioDriver, ThumbnailCache};
use driveyt_studio::{CdpStudioDriver, HttpThumbnailFetcher};

slint::include_modules!();

enum Backend {
    Mock,
    Cdp(String),
}

fn parse_backend() -> Backend {
    let mut args = std::env::args().skip(1);
    let mut backend = match std::env::var("DRIVEYT_CDP") {
        Ok(url) if !url.is_empty() => Backend::Cdp(url),
        _ => Backend::Mock,
    };
    while let Some(a) = args.next() {
        match a.as_str() {
            "--mock" => backend = Backend::Mock,
            "--cdp" => {
                let url = args
                    .next()
                    .unwrap_or_else(|| driveyt_studio::cdp::DEFAULT_DEBUG_URL.to_string());
                backend = Backend::Cdp(url);
            }
            _ => {}
        }
    }
    backend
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
    let (driver, store, thumbs_dir, label): (Arc<dyn StudioDriver>, Store, PathBuf, String) =
        match parse_backend() {
            Backend::Mock => (
                Arc::new(mock_driver()),
                Store::open_in_memory()?,
                std::env::temp_dir().join("driveyt-mock-thumbnails"),
                "Mock driver (no YouTube access)".into(),
            ),
            Backend::Cdp(url) => (
                Arc::new(CdpStudioDriver::new(url.clone())),
                Store::open(data_dir().join("driveyt.db"))?,
                data_dir().join("thumbnails"),
                format!("Studio over CDP at {url}"),
            ),
        };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let cache = ThumbnailCache::new(thumbs_dir, Arc::new(HttpThumbnailFetcher::default()));
    let service = Arc::new(AppService::new(driver, store)?.with_thumbnail_cache(cache));
    let window = MainWindow::new()?;
    glue::wire(&window, service, runtime.handle().clone(), label);
    window.run()?;
    Ok(())
}
