//! Virtual extended display on macOS, through CoreGraphics' private
//! `CGVirtualDisplay` family (the same mechanism VirtualDisplay and BetterDisplay
//! use). No kext or driver is installed: a process that holds a `CGVirtualDisplay`
//! object keeps one virtual screen alive in WindowServer, and releasing the object
//! removes it. This module owns at most one screen — the extended screen a cast
//! can read — for as long as the app process is alive.
//!
//! The API is private (not in the SDK headers), so the classes are looked up by
//! name at runtime and called through `objc2`. Its shape:
//!
//! 1. `CGVirtualDisplayDescriptor` names the screen and sets its pixel ceiling.
//! 2. `[[CGVirtualDisplay alloc] initWithDescriptor:]` registers it with
//!    WindowServer and yields a `displayID`. A fresh virtual display starts
//!    mirroring another screen, so `CGConfigureDisplayMirrorOfDisplay(…,
//!    kCGNullDirectDisplay)` is what turns it into an extended screen.
//! 3. `CGVirtualDisplaySettings` + `CGVirtualDisplayMode` apply the mode: the
//!    mode width/height are the *logical* size when `hiDPI = 1` (physical is 2×).
//!    Casting wants the framebuffer to be exactly the size the user picked, so
//!    the mode is applied at 1× (`hiDPI = 0`) with the full resolution.
//!
//! WindowServer does not tell ffmpeg which screen index it gave the new display,
//! so the mapping is an observed diff: list the AVFoundation screens before
//! creating the display, list again after, and the new `Capture screen N` is the
//! virtual one. `monitors_mac` then presents it as the same kind of
//! `CaptureSource { virtual_display: true }` the Windows driver produces, so the
//! cast page and capture pipeline need no macOS-specific branch.

use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, Result};
use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSMutableArray, NSString};
use serde::Serialize;
use tracing::{info, warn};

use crate::capture::monitors::{CaptureSource, DisplayMode};

const DISPLAY_NAME: &str = "AirCast Studio 扩展屏";
const VENDOR_ID: u32 = 0x0A1C;
const PRODUCT_ID: u32 = 0x0001;
const SERIAL_NUMBER: u32 = 0x0001;
const DEFAULT_WIDTH: u32 = 1920;
const DEFAULT_HEIGHT: u32 = 1080;
const DEFAULT_REFRESH: u32 = 60;

/// Resolutions the extended screen offers. 1080p is the cast default: larger
/// screens cost encode time and Wi-Fi bandwidth on the same link.
const PRESETS: &[(u32, u32, u32)] = &[
    (1280, 720, 60),
    (1920, 1080, 60),
    (2560, 1440, 60),
    (3840, 2160, 60),
    (3840, 1080, 60),
];

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGBeginDisplayConfiguration(config: *mut *mut c_void) -> i32;
    fn CGConfigureDisplayMirrorOfDisplay(
        config: *mut c_void,
        display: u32,
        master_display: u32,
    ) -> i32;
    fn CGCompleteDisplayConfiguration(config: *mut c_void, option: u32) -> i32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGDisplayPixelsWide(display: u32) -> usize;
    fn CGDisplayPixelsHigh(display: u32) -> usize;
    /// The display this one mirrors, or 0 (`kCGNullDirectDisplay`) when it is
    /// not in a mirror set.
    fn CGDisplayMirrorsDisplay(display: u32) -> u32;
    fn CGGetActiveDisplayList(max_displays: u32, active: *mut u32, count: *mut u32) -> i32;
    fn CGGetOnlineDisplayList(max_displays: u32, online: *mut u32, count: *mut u32) -> i32;
}

/// The display IDs CoreGraphics considers active, for diagnostics and smoke output.
pub fn cg_display_ids() -> Vec<u32> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != 0 {
        return Vec::new();
    }
    ids[..(count as usize).min(ids.len())].to_vec()
}

/// The display IDs CoreGraphics considers online (attached), active or asleep.
pub fn cg_online_ids() -> Vec<u32> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    let err = unsafe { CGGetOnlineDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != 0 {
        return Vec::new();
    }
    ids[..(count as usize).min(ids.len())].to_vec()
}

extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
    fn dlopen(path: *const std::ffi::c_char, mode: i32) -> *mut c_void;
    fn dlerror() -> *const std::ffi::c_char;
}

/// The main dispatch queue, resolved at runtime.
///
/// `dispatch_get_main_queue` is a macro on macOS (`&_dispatch_main_q`), so there
/// is no function symbol to link or dlsym — the exported symbol is the queue
/// storage `_dispatch_main_q` itself. Tauri links with `-nodefaultlibs` and has
/// no `libdispatch.tbd` on the link line, so the symbol is looked up with
/// `dlsym` (RTLD_DEFAULT first, then libdispatch opened by path).
fn main_dispatch_queue() -> Result<*mut c_void, String> {
    // RTLD_DEFAULT on dyld is (void *)-2; RTLD_NOW is 2.
    const RTLD_DEFAULT: *mut c_void = (-2isize) as *mut c_void;
    const RTLD_NOW: i32 = 2;
    unsafe {
        let mut handles: Vec<*mut c_void> = vec![RTLD_DEFAULT];
        for path in [
            c"/usr/lib/system/libdispatch.dylib",
            c"/usr/lib/libSystem.B.dylib",
        ] {
            let handle = dlopen(path.as_ptr(), RTLD_NOW);
            if !handle.is_null() {
                handles.push(handle);
            }
        }
        // The macro expands to &_dispatch_main_q.
        let data = c"_dispatch_main_q";
        for handle in &handles {
            let symbol = dlsym(*handle, data.as_ptr());
            if !symbol.is_null() {
                return Ok(symbol);
            }
        }
        // Some SDKs may export a real function; accept that shape too.
        let function = c"dispatch_get_main_queue";
        for handle in &handles {
            let symbol = dlsym(*handle, function.as_ptr());
            if symbol.is_null() {
                continue;
            }
            let get: unsafe extern "C" fn() -> *mut c_void = std::mem::transmute(symbol);
            let queue = get();
            if !queue.is_null() {
                return Ok(queue);
            }
        }
        let error = dlerror();
        let detail = if error.is_null() {
            "dlsym/dlerror returned nothing".to_string()
        } else {
            std::ffi::CStr::from_ptr(error)
                .to_string_lossy()
                .into_owned()
        };
        Err(format!("无法解析主线程队列（_dispatch_main_q）：{detail}"))
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualDisplayStatus {
    pub installed: bool,
    pub enabled: bool,
    pub attached: bool,
    /// Raw status string; `ok` / `idle` here.
    pub device_status: String,
    pub problem_code: Option<u32>,
    pub needs_restart: bool,
    /// The virtual output while it is attached to the desktop.
    pub display: Option<CaptureSource>,
    /// Empty on macOS: there is no driver package directory, which the Settings
    /// page reads as "nothing to install or uninstall".
    pub install_dir: String,
    /// Empty on macOS: the backend is the system API, not a versioned driver.
    pub driver_version: String,
    pub busy: bool,
}

struct Active {
    /// +1 retained `CGVirtualDisplay`; releasing it removes the screen.
    display: *mut AnyObject,
    display_id: u32,
    source: CaptureSource,
}

// The pointer is an Objective-C object owned by this module and only touched
// while the state mutex is held.
unsafe impl Send for Active {}

struct State {
    active: Option<Active>,
    width: u32,
    height: u32,
    refresh: u32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            active: None,
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            refresh: DEFAULT_REFRESH,
        }
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    active: None,
    width: DEFAULT_WIDTH,
    height: DEFAULT_HEIGHT,
    refresh: DEFAULT_REFRESH,
});

fn lock() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

unsafe fn release(object: *mut AnyObject) {
    if !object.is_null() {
        let _: () = msg_send![object, release];
    }
}

/// Turn the freshly registered virtual display from a mirror into an extended
/// screen. Without this WindowServer keeps mirroring the physical display.
///
/// A display that is not in any mirror set is already what we want, so the
/// mirror state is read back after the call: a headless session can refuse the
/// configuration request while the display is in fact extended, and failing the
/// whole enable over that would be wrong.
unsafe fn unmute_mirror(display_id: u32) -> Result<(), String> {
    let mut config: *mut c_void = ptr::null_mut();
    let begin = CGBeginDisplayConfiguration(&mut config);
    if begin != 0 {
        let master = CGDisplayMirrorsDisplay(display_id);
        if master == 0 {
            warn!("CGBeginDisplayConfiguration returned {begin}, but display {display_id} is not in a mirror set");
            return Ok(());
        }
        return Err(format!(
            "CGBeginDisplayConfiguration 返回 {begin}，显示器仍镜像 {master}"
        ));
    }
    let mirror = CGConfigureDisplayMirrorOfDisplay(config, display_id, 0);
    // kCGConfigureForSession: the change lasts for the login session, which is
    // the lifetime of the virtual display itself.
    let done = CGCompleteDisplayConfiguration(config, 1);
    let master = CGDisplayMirrorsDisplay(display_id);
    if master == 0 {
        if mirror != 0 || done != 0 {
            warn!(
                "mirror configuration reported mirror={mirror} complete={done}, but display {display_id} is not in a mirror set"
            );
        }
        return Ok(());
    }
    Err(format!(
        "解除镜像失败（mirror={mirror} complete={done}），显示器仍镜像 {master}"
    ))
}

struct Created {
    display: *mut AnyObject,
    display_id: u32,
}

/// Create the `CGVirtualDisplay` and apply one mode. Runs inside an autorelease
/// pool so the temporary descriptor/settings/array do not leak.
fn create_virtual_display(width: u32, height: u32, refresh: u32) -> Result<Created> {
    let descriptor_cls = AnyClass::get(c"CGVirtualDisplayDescriptor")
        .ok_or_else(|| anyhow!("系统不提供 CGVirtualDisplayDescriptor（需要 macOS 13 及以上）"))?;
    let display_cls =
        AnyClass::get(c"CGVirtualDisplay").ok_or_else(|| anyhow!("系统不提供 CGVirtualDisplay"))?;
    let settings_cls = AnyClass::get(c"CGVirtualDisplaySettings")
        .ok_or_else(|| anyhow!("系统不提供 CGVirtualDisplaySettings"))?;
    let mode_cls =
        AnyClass::get(c"CGVirtualDisplayMode").ok_or_else(|| anyhow!("系统不提供 CGVirtualDisplayMode"))?;

    objc2::rc::autoreleasepool(|_| unsafe {
        let descriptor: *mut AnyObject = msg_send![descriptor_cls, alloc];
        let descriptor: *mut AnyObject = msg_send![descriptor, init];
        if descriptor.is_null() {
            return Err(anyhow!("创建虚拟显示描述失败"));
        }
        let name = NSString::from_str(DISPLAY_NAME);
        let queue_ptr = match main_dispatch_queue() {
            Ok(queue) => queue,
            Err(error) => {
                release(descriptor);
                return Err(anyhow!("{error}"));
            }
        };
        let queue: &AnyObject = &*(queue_ptr as *const AnyObject);
        let _: () = msg_send![descriptor, setName: &*name];
        let _: () = msg_send![descriptor, setDispatchQueue: queue];
        let _: () = msg_send![descriptor, setMaxPixelsWide: width];
        let _: () = msg_send![descriptor, setMaxPixelsHigh: height];
        let _: () = msg_send![descriptor, setVendorID: VENDOR_ID];
        let _: () = msg_send![descriptor, setProductID: PRODUCT_ID];
        let _: () = msg_send![descriptor, setSerialNumber: SERIAL_NUMBER];
        let _: () = msg_send![descriptor, setSerialNum: SERIAL_NUMBER];

        let display: *mut AnyObject = msg_send![display_cls, alloc];
        let display: *mut AnyObject = msg_send![display, initWithDescriptor: descriptor];
        release(descriptor);
        if display.is_null() {
            return Err(anyhow!("WindowServer 拒绝创建虚拟显示器"));
        }
        let display_id: u32 = msg_send![display, displayID];
        if display_id == 0 {
            release(display);
            return Err(anyhow!("虚拟显示器没有获得 displayID"));
        }
        if let Err(error) = unmute_mirror(display_id) {
            release(display);
            return Err(anyhow!("无法把虚拟显示器设为扩展模式：{error}"));
        }

        let settings: *mut AnyObject = msg_send![settings_cls, alloc];
        let settings: *mut AnyObject = msg_send![settings, init];
        if settings.is_null() {
            release(display);
            return Err(anyhow!("创建虚拟显示设置失败"));
        }
        // 1x modes: the framebuffer is exactly width×height, which is what the
        // capture side reads and the user picked in Settings.
        let _: () = msg_send![settings, setHiDPI: 0u32];
        let _: () = msg_send![settings, setRotation: 0u32];

        let modes = NSMutableArray::<AnyObject>::new();
        let mode: *mut AnyObject = msg_send![mode_cls, alloc];
        let mode: *mut AnyObject = msg_send![mode,
            initWithWidth: width as usize,
            height: height as usize,
            refreshRate: refresh as f64
        ];
        if mode.is_null() {
            release(settings);
            release(display);
            return Err(anyhow!("创建分辨率模式失败"));
        }
        modes.addObject(&*mode);
        release(mode);
        let _: () = msg_send![settings, setModes: &*modes];

        let applied: bool = msg_send![display, applySettings: settings];
        release(settings);
        if !applied {
            release(display);
            return Err(anyhow!("虚拟显示器拒绝了 {width}×{height}@{refresh} 这一分辨率"));
        }
        Ok(Created { display, display_id })
    })
}

fn screen_indices() -> Vec<u32> {
    crate::capture::monitors::screen_devices()
        .map(|devices| devices.iter().map(|device| device.index).collect())
        .unwrap_or_default()
}

/// Wait for the AVFoundation screen list to contain the new display. WindowServer
/// registers the display asynchronously, so the first listing can still be the
/// old one.
fn wait_for_new_screen(before: &[u32]) -> Option<u32> {
    for _ in 0..20 {
        if let Ok(devices) = crate::capture::monitors::screen_devices() {
            if let Some(device) = devices.into_iter().find(|device| !before.contains(&device.index)) {
                return Some(device.index);
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    None
}

/// Wait until a released screen leaves the list before creating a new one, so
/// WindowServer is not asked to juggle two virtual displays at once.
fn wait_for_screen_gone(index: u32) {
    for _ in 0..12 {
        if !screen_indices().contains(&index) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn build_source(screen_index: u32, display_id: u32, width: u32, height: u32) -> CaptureSource {
    let bounds = unsafe { CGDisplayBounds(display_id) };
    // What the framebuffer actually came up as; the requested size when the
    // query races WindowServer.
    let (pixels_w, pixels_h) = unsafe { (CGDisplayPixelsWide(display_id), CGDisplayPixelsHigh(display_id)) };
    let (real_w, real_h) = if pixels_w > 0 && pixels_h > 0 {
        (pixels_w as u32, pixels_h as u32)
    } else {
        (width, height)
    };
    if real_w != width || real_h != height {
        warn!(
            "virtual display came up {real_w}x{real_h}, requested {width}x{height}"
        );
    }
    CaptureSource {
        id: format!("screen:{screen_index}"),
        label: DISPLAY_NAME.to_string(),
        adapter: "Virtual (CGVirtualDisplay)".to_string(),
        width: real_w,
        height: real_h,
        x: bounds.origin.x as i32,
        y: bounds.origin.y as i32,
        primary: false,
        rotation: 0,
        driver: "CGVirtualDisplay".to_string(),
        virtual_display: true,
    }
}

fn create_active(width: u32, height: u32, refresh: u32, before: &[u32]) -> Result<Active> {
    let created = create_virtual_display(width, height, refresh)?;
    let Some(screen_index) = wait_for_new_screen(before) else {
        let pixels = unsafe {
            (
                CGDisplayPixelsWide(created.display_id),
                CGDisplayPixelsHigh(created.display_id),
            )
        };
        let cg = cg_display_ids();
        let cg_online = cg_online_ids();
        let ffmpeg_list = match crate::capture::monitors::screen_devices() {
            Ok(devices) => devices
                .iter()
                .map(|device| format!("{}={}", device.index, device.name))
                .collect::<Vec<_>>()
                .join(","),
            Err(error) => format!("error: {error:#}"),
        };
        unsafe { release(created.display) };
        return Err(anyhow!(
            "虚拟显示器已创建，但随包 ffmpeg 的屏幕列表里没有出现新屏（displayID={} pixels={}x{} cg_active={cg:?} cg_online={cg_online:?} ffmpeg=[{ffmpeg_list}] before={before:?}）",
            created.display_id,
            pixels.0,
            pixels.1
        ));
    };
    let source = build_source(screen_index, created.display_id, width, height);
    info!(
        "virtual display created: displayID={} screen={} {}x{}@{} at {},{}",
        created.display_id, source.id, source.width, source.height, refresh, source.x, source.y
    );
    Ok(Active {
        display: created.display,
        display_id: created.display_id,
        source,
    })
}

fn status_of(state: &State) -> VirtualDisplayStatus {
    match &state.active {
        Some(active) => VirtualDisplayStatus {
            installed: true,
            enabled: true,
            attached: true,
            device_status: "ok".to_string(),
            problem_code: None,
            needs_restart: false,
            display: Some(active.source.clone()),
            install_dir: String::new(),
            driver_version: String::new(),
            busy: false,
        },
        None => VirtualDisplayStatus {
            installed: true,
            enabled: false,
            attached: false,
            device_status: "idle".to_string(),
            problem_code: None,
            needs_restart: false,
            display: None,
            install_dir: String::new(),
            driver_version: String::new(),
            busy: false,
        },
    }
}

/// The virtual output, for the capture list to label and flag.
pub(crate) fn active_source() -> Option<CaptureSource> {
    lock().active.as_ref().map(|active| active.source.clone())
}

pub fn enable_sync() -> Result<VirtualDisplayStatus, String> {
    let mut state = lock();
    if state.active.is_some() {
        return Ok(status_of(&state));
    }
    let before = screen_indices();
    let (width, height, refresh) = (state.width, state.height, state.refresh);
    match create_active(width, height, refresh, &before) {
        Ok(active) => {
            state.active = Some(active);
            Ok(status_of(&state))
        }
        Err(error) => {
            warn!("virtual display enable failed: {error:#}");
            Err(format!("{error:#}"))
        }
    }
}

pub fn disable_sync() -> Result<VirtualDisplayStatus, String> {
    let mut state = lock();
    if let Some(active) = state.active.take() {
        let screen_index = active
            .source
            .id
            .strip_prefix("screen:")
            .and_then(|rest| rest.parse::<u32>().ok());
        info!(
            "virtual display {} released (displayID={})",
            active.source.id, active.display_id
        );
        unsafe { release(active.display) };
        if let Some(index) = screen_index {
            wait_for_screen_gone(index);
        }
    }
    Ok(status_of(&state))
}

pub fn status_sync() -> Result<VirtualDisplayStatus, String> {
    let state = lock();
    Ok(status_of(&state))
}

pub async fn status() -> Result<VirtualDisplayStatus> {
    status_sync().map_err(|e| anyhow!(e))
}

pub fn modes() -> Result<Vec<DisplayMode>> {
    let state = lock();
    let current = state.active.as_ref().map(|active| active.source.id.clone());
    let _ = current;
    let overlay = state.active.as_ref().map(|active| {
        (active.source.width, active.source.height)
    });
    let mut modes: Vec<DisplayMode> = PRESETS
        .iter()
        .map(|&(width, height, refresh_hz)| DisplayMode {
            width,
            height,
            refresh_hz,
            bits_per_pixel: 32,
            current: overlay == Some((width, height)),
        })
        .collect();
    if let Some((width, height)) = overlay {
        if !modes.iter().any(|mode| mode.width == width && mode.height == height) {
            modes.insert(
                0,
                DisplayMode {
                    width,
                    height,
                    refresh_hz: state.refresh,
                    bits_per_pixel: 32,
                    current: true,
                },
            );
        }
    }
    Ok(modes)
}

/// Resize the virtual screen. A live `CGVirtualDisplay` keeps the max pixel size
/// it was created with, so the display is rebuilt with the new geometry.
pub fn set_resolution(width: u32, height: u32) -> Result<DisplayMode> {
    if width == 0 || height == 0 || width > 7680 || height > 4320 {
        return Err(anyhow!("这个分辨率超出可设置的范围"));
    }
    let mut state = lock();
    state.width = width;
    state.height = height;
    if let Some(active) = state.active.take() {
        let screen_index = active
            .source
            .id
            .strip_prefix("screen:")
            .and_then(|rest| rest.parse::<u32>().ok());
        unsafe { release(active.display) };
        if let Some(index) = screen_index {
            wait_for_screen_gone(index);
        }
        let refresh = state.refresh;
        let before = screen_indices();
        state.active = Some(create_active(width, height, refresh, &before)?);
    }
    Ok(DisplayMode {
        width,
        height,
        refresh_hz: state.refresh,
        bits_per_pixel: 32,
        current: true,
    })
}

pub async fn install(_package: Option<std::path::PathBuf>) -> Result<VirtualDisplayStatus> {
    // Nothing to install: the backend is the system API.
    status_sync().map_err(|e| anyhow!(e))
}

pub async fn enable() -> Result<VirtualDisplayStatus> {
    enable_sync().map_err(|e| anyhow!(e))
}

pub async fn disable() -> Result<VirtualDisplayStatus> {
    disable_sync().map_err(|e| anyhow!(e))
}

pub async fn uninstall() -> Result<VirtualDisplayStatus> {
    // Tear the screen down; there is no driver package to remove.
    disable_sync().map_err(|e| anyhow!(e))
}
