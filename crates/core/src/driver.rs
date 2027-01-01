use async_trait::async_trait;

use crate::error::{CoreError, CoreResult};
use crate::models::{Video, VideoId};

#[derive(Debug, Clone, Default)]
pub struct VideoPage {
    pub videos: Vec<Video>,
    pub next_token: Option<String>,
}

#[async_trait]
pub trait StudioDriver: Send + Sync {
    async fn list_videos(&self, page_token: Option<String>) -> CoreResult<VideoPage>;
    async fn get_video(&self, id: &VideoId) -> CoreResult<Video>;
}

#[derive(Debug, Default)]
pub struct MockDriver {
    pub videos: Vec<Video>,
}

#[async_trait]
impl StudioDriver for MockDriver {
    async fn list_videos(&self, _page_token: Option<String>) -> CoreResult<VideoPage> {
        Ok(VideoPage { videos: self.videos.clone(), next_token: None })
    }

    async fn get_video(&self, id: &VideoId) -> CoreResult<Video> {
        self.videos
            .iter()
            .find(|v| &v.id == id)
            .cloned()
            .ok_or_else(|| CoreError::NotFound(id.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_driver_missing_video_is_not_found() {
        let driver = MockDriver::default();
        let result = futures_lite_block_on(driver.get_video(&"x".to_string()));
        assert!(matches!(result, Err(CoreError::NotFound(_))));
    }

    fn futures_lite_block_on<F: std::future::Future>(f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        loop {
            if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }
}
