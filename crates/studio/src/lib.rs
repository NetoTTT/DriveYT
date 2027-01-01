pub mod payloads;

use async_trait::async_trait;
use driveyt_core::driver::{
    ProcessingInfo, StudioDriver, UploadProgress, UploadRequest, VideoMetadata, VideoPage,
};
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

    async fn start_upload(&self, _req: &UploadRequest) -> CoreResult<String> {
        Err(CoreError::NotImplemented)
    }

    async fn query_upload(&self, _session: &str) -> CoreResult<UploadProgress> {
        Err(CoreError::NotImplemented)
    }

    async fn upload_chunk(
        &self,
        _session: &str,
        _path: &str,
        _offset: u64,
        _total: u64,
    ) -> CoreResult<UploadProgress> {
        Err(CoreError::NotImplemented)
    }

    async fn set_metadata(&self, _id: &VideoId, _meta: &VideoMetadata) -> CoreResult<()> {
        Err(CoreError::NotImplemented)
    }

    async fn processing_status(&self, _id: &VideoId) -> CoreResult<ProcessingInfo> {
        Err(CoreError::NotImplemented)
    }
}
