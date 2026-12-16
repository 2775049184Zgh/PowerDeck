pub mod bluetooth_pnp;
pub mod corsair_hid;
pub mod custom_hid;
pub mod gamepad;
pub mod logitech_hid;
pub mod rapoo_hid;
pub mod razer_hid;
pub mod standard_hid;
pub mod steelseries_hid;

use crossbeam_channel::Sender;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use thiserror::Error;

use crate::core::events::ProviderEvent;

#[derive(Debug, Error)]
#[allow(dead_code)]
pub enum ProviderError {
    #[error("Win32 API error: {0}")]
    Win32(String),
    #[error("HID error: {0}")]
    Hid(#[from] crate::win32::hid::HidError),
    #[error("provider error: {0}")]
    Other(String),
}

pub trait BatteryProvider: Send + 'static {
    fn name(&self) -> &'static str;

    fn start(
        &mut self,
        tx: Sender<ProviderEvent>,
        shutdown: Arc<AtomicBool>,
    ) -> Result<(), ProviderError>;

    fn poll(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError>;

    fn on_device_change(&mut self, tx: &Sender<ProviderEvent>) -> Result<(), ProviderError> {
        self.poll(tx)
    }

    fn shutdown(&mut self);
}
