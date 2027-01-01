pub mod cdp;
pub mod payloads;

pub use cdp::CdpStudioDriver;

pub const BRIDGE_JS: &str = include_str!("bridge.js");
