use std::sync::Arc;

use driveyt_core::{AppService, Store};
use driveyt_studio::CdpStudioDriver;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = Store::open("driveyt.db")?;
    let _service = AppService::new(Arc::new(CdpStudioDriver::new(driveyt_studio::cdp::DEFAULT_DEBUG_URL)), store)?;
    let window = MainWindow::new()?;
    window.run()?;
    Ok(())
}
