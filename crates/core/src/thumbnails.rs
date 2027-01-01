use std::path::{Path, PathBuf};

use async_trait::async_trait;

use crate::error::{CoreError, CoreResult};

pub const MAX_THUMBNAIL_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Jpeg,
    Png,
}

impl ImageFormat {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }

    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some(Self::Jpeg)
        } else if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
            Some(Self::Png)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbnailImage {
    pub format: ImageFormat,
    pub bytes: Vec<u8>,
}

/// Checks extension, size (<= 2 MB) and content signature of a custom thumbnail.
pub fn validate_thumbnail_bytes(name: &str, bytes: Vec<u8>) -> CoreResult<ThumbnailImage> {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let by_ext = match ext.as_str() {
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "png" => ImageFormat::Png,
        _ => {
            return Err(CoreError::Invalid(
                "thumbnail must be a .jpg or .png".into(),
            ));
        }
    };
    if bytes.is_empty() {
        return Err(CoreError::Invalid("thumbnail file is empty".into()));
    }
    if bytes.len() as u64 > MAX_THUMBNAIL_BYTES {
        return Err(CoreError::Invalid("thumbnail exceeds 2 MB".into()));
    }
    match ImageFormat::sniff(&bytes) {
        Some(f) if f == by_ext => Ok(ThumbnailImage { format: f, bytes }),
        _ => Err(CoreError::Invalid(
            "thumbnail content does not match its extension".into(),
        )),
    }
}

pub fn load_thumbnail(path: &Path) -> CoreResult<ThumbnailImage> {
    let meta =
        std::fs::metadata(path).map_err(|e| CoreError::Io(format!("{}: {e}", path.display())))?;
    if meta.len() > MAX_THUMBNAIL_BYTES {
        return Err(CoreError::Invalid("thumbnail exceeds 2 MB".into()));
    }
    let bytes =
        std::fs::read(path).map_err(|e| CoreError::Io(format!("{}: {e}", path.display())))?;
    validate_thumbnail_bytes(&path.to_string_lossy(), bytes)
}

#[async_trait]
pub trait ThumbnailFetcher: Send + Sync {
    async fn fetch(&self, url: &str) -> CoreResult<Vec<u8>>;
}

/// On-disk cache of thumbnail images, one file per video id.
pub struct ThumbnailCache {
    dir: PathBuf,
    fetcher: std::sync::Arc<dyn ThumbnailFetcher>,
}

fn safe_key(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl ThumbnailCache {
    pub fn new(dir: impl Into<PathBuf>, fetcher: std::sync::Arc<dyn ThumbnailFetcher>) -> Self {
        Self {
            dir: dir.into(),
            fetcher,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cached(&self, video_id: &str) -> Option<PathBuf> {
        let key = safe_key(video_id);
        [ImageFormat::Jpeg, ImageFormat::Png]
            .iter()
            .map(|f| self.dir.join(format!("{key}.{}", f.extension())))
            .find(|p| p.is_file())
    }

    pub fn invalidate(&self, video_id: &str) {
        while let Some(p) = self.cached(video_id) {
            if std::fs::remove_file(&p).is_err() {
                break;
            }
        }
    }

    pub fn store(&self, video_id: &str, bytes: &[u8]) -> CoreResult<PathBuf> {
        let format = ImageFormat::sniff(bytes)
            .ok_or_else(|| CoreError::Invalid("unsupported thumbnail image".into()))?;
        std::fs::create_dir_all(&self.dir).map_err(|e| CoreError::Io(e.to_string()))?;
        self.invalidate(video_id);
        let path = self
            .dir
            .join(format!("{}.{}", safe_key(video_id), format.extension()));
        let tmp = path.with_extension("part");
        std::fs::write(&tmp, bytes).map_err(|e| CoreError::Io(e.to_string()))?;
        std::fs::rename(&tmp, &path).map_err(|e| CoreError::Io(e.to_string()))?;
        Ok(path)
    }

    /// Returns the cached file, downloading it from `url` when missing.
    pub async fn get_or_fetch(&self, video_id: &str, url: &str) -> CoreResult<PathBuf> {
        if let Some(p) = self.cached(video_id) {
            return Ok(p);
        }
        let bytes = self.fetcher.fetch(url).await?;
        self.store(video_id, &bytes)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    pub const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F'];
    pub const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];

    #[derive(Default)]
    pub struct FakeFetcher {
        pub responses: Mutex<HashMap<String, Vec<u8>>>,
        pub calls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ThumbnailFetcher for FakeFetcher {
        async fn fetch(&self, url: &str) -> CoreResult<Vec<u8>> {
            self.calls.lock().unwrap().push(url.into());
            self.responses
                .lock()
                .unwrap()
                .get(url)
                .cloned()
                .ok_or_else(|| CoreError::NotFound(url.into()))
        }
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("driveyt-thumb-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn validation_rules() {
        assert!(validate_thumbnail_bytes("a.jpg", JPEG.to_vec()).is_ok());
        assert!(validate_thumbnail_bytes("a.JPEG", JPEG.to_vec()).is_ok());
        assert_eq!(
            validate_thumbnail_bytes("a.png", PNG.to_vec())
                .unwrap()
                .format,
            ImageFormat::Png
        );
        assert!(validate_thumbnail_bytes("a.gif", JPEG.to_vec()).is_err());
        assert!(validate_thumbnail_bytes("a.png", JPEG.to_vec()).is_err());
        assert!(validate_thumbnail_bytes("a.jpg", vec![]).is_err());
        let mut big = JPEG.to_vec();
        big.resize(MAX_THUMBNAIL_BYTES as usize + 1, 0);
        assert!(validate_thumbnail_bytes("a.jpg", big).is_err());
    }

    #[test]
    fn cache_fetches_once_and_invalidates() {
        let dir = tmp("cache");
        let fetcher = Arc::new(FakeFetcher::default());
        fetcher
            .responses
            .lock()
            .unwrap()
            .insert("u1".into(), PNG.to_vec());
        let cache = ThumbnailCache::new(&dir, fetcher.clone());
        assert!(cache.cached("v/1").is_none());
        let p = futures::executor::block_on(cache.get_or_fetch("v/1", "u1")).unwrap();
        assert!(p.starts_with(&dir) && p.extension().unwrap() == "png");
        let p2 = futures::executor::block_on(cache.get_or_fetch("v/1", "u1")).unwrap();
        assert_eq!(p, p2);
        assert_eq!(fetcher.calls.lock().unwrap().len(), 1);
        cache.store("v/1", JPEG).unwrap();
        assert_eq!(cache.cached("v/1").unwrap().extension().unwrap(), "jpg");
        cache.invalidate("v/1");
        assert!(cache.cached("v/1").is_none());
        assert!(futures::executor::block_on(cache.get_or_fetch("x", "missing")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
