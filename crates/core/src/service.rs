use std::sync::Arc;

use crate::driver::StudioDriver;

pub struct AppService {
    driver: Arc<dyn StudioDriver>,
}

impl AppService {
    pub fn new(driver: Arc<dyn StudioDriver>) -> Self {
        Self { driver }
    }

    pub fn driver(&self) -> &Arc<dyn StudioDriver> {
        &self.driver
    }
}
