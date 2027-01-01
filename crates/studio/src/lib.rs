pub mod bridge_driver;
pub mod cdp;
pub mod launch;
pub mod payloads;
pub mod session;
pub mod thumbs;
pub mod webview;

pub use bridge_driver::{BridgeDriver, PageEval};
pub use cdp::CdpStudioDriver;
pub use launch::{ChromeLaunch, find_chrome};
pub use thumbs::HttpThumbnailFetcher;
pub use webview::{PageLink, WebviewPort, WebviewStudioDriver};

pub const BRIDGE_JS: &str = include_str!("bridge.js");
