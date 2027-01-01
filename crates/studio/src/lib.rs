pub mod payloads;

use async_trait::async_trait;
use driveyt_core::driver::{StudioDriver, VideoPage};
use driveyt_core::models::{Video, VideoId};
use driveyt_core::{CoreError, CoreResult};

#[derive(Debug, Default)]
pub struct CdpStudioDriver;

#[async_trait]
impl StudioDriver for CdpStudioDriver {
    async fn list_videos(&self, _page_token: Option<String>) -> CoreResult<VideoPage> {
        Err(CoreError::NotImplemented)
    }

    async fn get_video(&self, _id: &VideoId) -> CoreResult<Video> {
        Err(CoreError::NotImplemented)
    }
}
