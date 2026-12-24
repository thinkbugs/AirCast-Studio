//! Extended-screen setup on macOS.
//!
//! The Windows build installs an IddCx virtual display driver because WDDM has
//! no built-in way to create a second output. macOS does not need this module
//! for its own displays, and installing a kext-style driver is out of scope, so
//! the card reports "not installed" and every write refuses with a plain reason
//! instead of pretending to work.

use anyhow::{anyhow, Result};
use serde::Serialize;
use std::path::PathBuf;

use crate::capture::monitors::{CaptureSource, DisplayMode};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualDisplayStatus {
    pub installed: bool,
    pub enabled: bool,
    pub attached: bool,
    /// Raw status string; `unsupported` on platforms without the driver.
    pub device_status: String,
    pub problem_code: Option<u32>,
    pub needs_restart: bool,
    /// The VDD output among the attached displays, when it is on the desktop.
    pub display: Option<CaptureSource>,
    pub install_dir: String,
    pub driver_version: String,
    pub busy: bool,
}

fn unsupported() -> VirtualDisplayStatus {
    VirtualDisplayStatus {
        installed: false,
        enabled: false,
        attached: false,
        device_status: "unsupported".to_string(),
        problem_code: None,
        needs_restart: false,
        display: None,
        install_dir: String::new(),
        driver_version: String::new(),
        busy: false,
    }
}

pub async fn status() -> Result<VirtualDisplayStatus> {
    Ok(unsupported())
}

pub fn modes() -> Result<Vec<DisplayMode>> {
    Ok(Vec::new())
}

pub fn set_resolution(_width: u32, _height: u32) -> Result<DisplayMode> {
    Err(anyhow!("虚拟扩展屏仅支持 Windows（WDDM 虚拟显示驱动）"))
}

pub async fn install(_package: Option<PathBuf>) -> Result<VirtualDisplayStatus> {
    Err(anyhow!("虚拟扩展屏仅支持 Windows（WDDM 虚拟显示驱动）"))
}

pub async fn enable() -> Result<VirtualDisplayStatus> {
    Err(anyhow!("虚拟扩展屏仅支持 Windows（WDDM 虚拟显示驱动）"))
}

pub async fn disable() -> Result<VirtualDisplayStatus> {
    Err(anyhow!("虚拟扩展屏仅支持 Windows（WDDM 虚拟显示驱动）"))
}

pub async fn uninstall() -> Result<VirtualDisplayStatus> {
    Err(anyhow!("虚拟扩展屏仅支持 Windows（WDDM 虚拟显示驱动）"))
}
