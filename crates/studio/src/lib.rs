pub mod cdp;
pub mod payloads;
pub mod thumbs;

pub use cdp::CdpStudioDriver;
pub use thumbs::HttpThumbnailFetcher;

pub const BRIDGE_JS: &str = include_str!("bridge.js");
