use std::time::Duration;

use async_trait::async_trait;
use chromiumoxide::{Browser, Page};
use driveyt_core::{CoreError, CoreResult};
use futures::StreamExt;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::bridge_driver::{BridgeDriver, PageEval, driver_err};
use crate::session::SessionInfo;

pub use crate::bridge_driver::{CHUNK_SIZE, UploadSession};

pub const DEFAULT_DEBUG_URL: &str = driveyt_core::settings::DEFAULT_DEBUG_URL;
pub const STUDIO_URL: &str = "https://studio.youtube.com/";

struct Connection {
    _browser: Browser,
    page: Page,
    channel_id: String,
}

/// Studio tab of an already-running Chrome with remote debugging enabled.
pub struct CdpPage {
    debug_url: String,
    conn: Mutex<Option<Connection>>,
}

/// StudioDriver over CDP (advanced mode: the user's own Chrome).
pub type CdpStudioDriver = BridgeDriver<CdpPage>;

impl BridgeDriver<CdpPage> {
    pub fn new(debug_url: impl Into<String>) -> Self {
        BridgeDriver::from_page(CdpPage {
            debug_url: debug_url.into(),
            conn: Mutex::new(None),
        })
    }
}

impl CdpPage {
    async fn connect(&self) -> CoreResult<Connection> {
        let (browser, mut handler) = Browser::connect(&self.debug_url)
            .await
            .map_err(driver_err)?;
        tokio::spawn(async move { while handler.next().await.is_some() {} });
        let mut page = None;
        for p in browser.pages().await.map_err(driver_err)? {
            if let Ok(Some(url)) = p.url().await
                && url.starts_with(STUDIO_URL)
            {
                page = Some(p);
                break;
            }
        }
        let page = match page {
            Some(p) => p,
            None => browser.new_page(STUDIO_URL).await.map_err(driver_err)?,
        };
        page.evaluate(crate::BRIDGE_JS).await.map_err(driver_err)?;
        let info: SessionInfo = page
            .evaluate("window.__driveyt.session()")
            .await
            .map_err(driver_err)?
            .into_value()
            .map_err(driver_err)?;
        let channel_id = info.channel()?;
        Ok(Connection {
            _browser: browser,
            page,
            channel_id,
        })
    }
}

#[async_trait]
impl PageEval for CdpPage {
    async fn eval(&self, expr: String, timeout: Duration) -> CoreResult<Value> {
        let mut guard = self.conn.lock().await;
        if guard.is_none() {
            *guard = Some(self.connect().await?);
        }
        let conn = guard.as_ref().unwrap();
        let full = format!(
            "(async () => {{ {} return await {expr}; }})()",
            crate::BRIDGE_JS
        );
        match tokio::time::timeout(timeout, conn.page.evaluate(full)).await {
            Ok(Ok(r)) => r.into_value().map_err(driver_err),
            Ok(Err(e)) => {
                *guard = None;
                Err(CoreError::Transient(e.to_string()))
            }
            Err(_) => {
                *guard = None;
                Err(CoreError::Transient("page call timed out".into()))
            }
        }
    }

    async fn channel_id(&self, fresh: bool) -> CoreResult<String> {
        let mut guard = self.conn.lock().await;
        if fresh && let Some(conn) = guard.as_mut() {
            let expr = format!(
                "(() => {{ {} return window.__driveyt.session(); }})()",
                crate::BRIDGE_JS
            );
            let info = match conn.page.evaluate(expr).await {
                Ok(r) => r.into_value::<SessionInfo>().map_err(driver_err),
                Err(e) => Err(CoreError::Transient(e.to_string())),
            };
            match info.and_then(|i| i.channel()) {
                Ok(c) => conn.channel_id = c,
                Err(e) => {
                    *guard = None;
                    return Err(e);
                }
            }
        }
        if guard.is_none() {
            *guard = Some(self.connect().await?);
        }
        Ok(guard.as_ref().unwrap().channel_id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_size_rounds_to_granularity() {
        let d = CdpStudioDriver::new(DEFAULT_DEBUG_URL).with_chunk_size(1_000_000);
        assert_eq!(d.chunk(), 3 * 256 * 1024);
        let d = CdpStudioDriver::new(DEFAULT_DEBUG_URL).with_chunk_size(1);
        assert_eq!(d.chunk(), 256 * 1024);
        assert_eq!(CdpStudioDriver::new(DEFAULT_DEBUG_URL).chunk(), CHUNK_SIZE);
    }

    #[test]
    fn frontend_ids_are_unique() {
        let d = CdpStudioDriver::new(DEFAULT_DEBUG_URL);
        assert_ne!(d.frontend_id(), d.frontend_id());
    }
}
