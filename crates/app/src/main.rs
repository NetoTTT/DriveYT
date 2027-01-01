use std::sync::Arc;

use driveyt_core::AppService;
use driveyt_studio::CdpStudioDriver;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let _service = AppService::new(Arc::new(CdpStudioDriver));
    let window = MainWindow::new()?;
    window.run()
}
