use async_trait::async_trait;
use driveyt_core::thumbnails::{MAX_THUMBNAIL_BYTES, ThumbnailFetcher};
use driveyt_core::{CoreError, CoreResult};

/// Downloads public thumbnail images (i.ytimg.com) over plain HTTPS.
pub struct HttpThumbnailFetcher {
    client: reqwest::Client,
}

impl Default for HttpThumbnailFetcher {
    fn default() -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .unwrap_or_default(),
        }
    }
}

pub fn allowed_thumbnail_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?']).next().unwrap_or("");
    host == "i.ytimg.com" || host.ends_with(".ytimg.com") || host.ends_with(".ggpht.com")
}

#[async_trait]
impl ThumbnailFetcher for HttpThumbnailFetcher {
    async fn fetch(&self, url: &str) -> CoreResult<Vec<u8>> {
        if !allowed_thumbnail_url(url) {
            return Err(CoreError::Invalid(format!(
                "thumbnail host not allowed: {url}"
            )));
        }
        let res = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| CoreError::Transient(e.to_string()))?;
        if !res.status().is_success() {
            return Err(CoreError::Driver(format!(
                "thumbnail HTTP {}",
                res.status()
            )));
        }
        let bytes = res
            .bytes()
            .await
            .map_err(|e| CoreError::Transient(e.to_string()))?;
        if bytes.len() as u64 > MAX_THUMBNAIL_BYTES * 4 {
            return Err(CoreError::Invalid("thumbnail too large".into()));
        }
        Ok(bytes.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_allowlist() {
        assert!(allowed_thumbnail_url("https://i.ytimg.com/vi/x/hq.jpg"));
        assert!(allowed_thumbnail_url(
            "https://i9.ytimg.com/vi/x/mq.jpg?sqp=1"
        ));
        assert!(!allowed_thumbnail_url("http://i.ytimg.com/vi/x.jpg"));
        assert!(!allowed_thumbnail_url("https://evil.com/i.ytimg.com"));
        assert!(!allowed_thumbnail_url("https://i.ytimg.com.evil.com/x"));
    }
}
