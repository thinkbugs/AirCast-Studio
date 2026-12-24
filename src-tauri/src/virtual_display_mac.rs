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
//! 1. `CGVirtualDisplayDescriptor` names the screen, sets its pixel ceiling and
//!    a physical size (a zero size leaves WindowServer refusing to attach it).
//! 2. `[[CGVirtualDisplay alloc] initWithDescriptor:]` registers it with
//!    WindowServer and yields a `displayID`.
//! 3. `CGVirtualDisplaySettings` + `CGVirtualDisplayMode` apply the mode: the
//!    mode width/height are the *logical* size when `hiDPI = 1` (physical is 2×).
//!    Casting wants the framebuffer to be exactly the size the user picked, so
//!    the mode is applied at 1× (`hiDPI = 0`) with the full resolution.
//! 4. After WindowServer publishes the display, one display configuration
//!    transaction unmirrors it and places it to the right of the main screen
//!    (`CGConfigureDisplayOrigin`) — without that transaction the display keeps
//!    its `displayID` and pixel size but never joins the active display list.
//!
//! `monitors_mac` enumerates CoreGraphics' active display list, whose order is
//! exactly ffmpeg's `Capture screen N`, so the virtual screen's position in
//! that list is its `screen:{N}` id — the same `CaptureSource
//! { virtual_display: true }` shape the Windows driver produces.

use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, Result};
use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSMutableArray, NSPoint, NSSize, NSString};
use serde::Serialize;
use tracing::{info, warn};

use crate::capture::monitors::{CaptureSource, DisplayMode};

const DISPLAY_NAME: &str = "AirCast Studio Display";
/// macOS remembers per-display state (arrangement, "Stop Extending", failed
/// configurations) keyed by vendor/product/serial. An identity whose saved
/// state is hostile is created successfully but never joins the active display
/// list again, so earlier builds that used 0x0A1C/0x0001/0x0001 could poison it
/// on machines that ran them. Start on a fresh identity and fall back to the
/// next one when WindowServer still refuses to publish the display; both
/// product and serial move because some macOS versions key the state on the
/// product rather than the serial.
const VENDOR_ID: u32 = 0x4143;
const PRODUCT_ID: u32 = 0x5354;
const SERIAL_NUMBER: u32 = 0x0001;
const IDENTITY_ATTEMPTS: u32 = 4;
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
    /// The display this one mirrors, or 0 (`kCGNullDirectDisplay`) when it is
    /// not in a mirror set.
    fn CGDisplayMirrorsDisplay(display: u32) -> u32;
    fn CGGetActiveDisplayList(max_displays: u32, active: *mut u32, count: *mut u32) -> i32;
    fn CGGetOnlineDisplayList(max_displays: u32, online: *mut u32, count: *mut u32) -> i32;
    fn CGConfigureDisplayOrigin(
        config: *mut c_void,
        display: u32,
        x: i32,
        y: i32,
    ) -> i32;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGDisplayCopyAllDisplayModes(display: u32, options: *const c_void) -> *const c_void;
    fn CGDisplayModeGetWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetHeight(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: *const c_void) -> usize;
    fn CGConfigureDisplayWithDisplayMode(
        config: *mut c_void,
        display: u32,
        mode: *const c_void,
        options: *const c_void,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFRelease(cf: *const c_void);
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

/// Put the freshly created virtual display beside the main one as an extended
/// screen. WindowServer publishes a new CGVirtualDisplay asynchronously, so
/// the caller waits a moment after applySettings before opening the display
/// configuration transaction; without a successful transaction the display
/// stays created (displayID assigned, pixels readable) but never joins the
/// active display list.
///
/// Returns a short note with the CGError codes for diagnostics.
unsafe fn configure_extended(display_id: u32, width: u32, height: u32) -> Result<String, String> {
    let main = CGMainDisplayID();
    let main_width = if main != 0 {
        CGDisplayBounds(main).size.width as i32
    } else {
        0
    };
    // Pick our mode out of the list the display exposes and select it in the
    // same configuration transaction. A freshly applied virtual display can
    // sit without a selected mode on a real Mac (the CI runner attached on the
    // origin alone); until a mode is chosen WindowServer keeps it out of the
    // online/active display lists.
    let modes = CGDisplayCopyAllDisplayModes(display_id, ptr::null());
    let mut chosen: *const c_void = ptr::null();
    let mut mode_list = String::from("none");
    if !modes.is_null() {
        let count = CFArrayGetCount(modes);
        let mut names = Vec::new();
        let mut exact: *const c_void = ptr::null();
        let mut pixels: *const c_void = ptr::null();
        let mut logical: *const c_void = ptr::null();
        for index in 0..count {
            let mode = CFArrayGetValueAtIndex(modes, index);
            if mode.is_null() {
                continue;
            }
            let (mw, mh) = (
                CGDisplayModeGetWidth(mode) as u32,
                CGDisplayModeGetHeight(mode) as u32,
            );
            let (pw, ph) = (
                CGDisplayModeGetPixelWidth(mode) as u32,
                CGDisplayModeGetPixelHeight(mode) as u32,
            );
            names.push(format!("{mw}x{mh}/{pw}x{ph}"));
            if mw == width && mh == height && pw == width && ph == height {
                exact = mode;
            } else if exact.is_null() && pw == width && ph == height && pixels.is_null() {
                pixels = mode;
            } else if exact.is_null() && pixels.is_null() && mw == width && mh == height && logical.is_null() {
                logical = mode;
            }
        }
        chosen = if !exact.is_null() {
            exact
        } else if !pixels.is_null() {
            pixels
        } else {
            logical
        };
        mode_list = format!("[{}]", names.join(","));
    }
    let mut config: *mut c_void = ptr::null_mut();
    let begin = CGBeginDisplayConfiguration(&mut config);
    if begin != 0 {
        if !modes.is_null() {
            CFRelease(modes);
        }
        let master = CGDisplayMirrorsDisplay(display_id);
        if master == 0 {
            return Ok(format!("begin={begin} (not mirrored)"));
        }
        return Err(format!(
            "CGBeginDisplayConfiguration 返回 {begin}，显示器仍镜像 {master}"
        ));
    }
    let mirror = CGConfigureDisplayMirrorOfDisplay(config, display_id, 0);
    let mode_select = if chosen.is_null() {
        -1
    } else {
        CGConfigureDisplayWithDisplayMode(config, display_id, chosen, ptr::null())
    };
    let origin = CGConfigureDisplayOrigin(config, display_id, main_width, 0);
    // kCGConfigureForSession: lasts for the login session, the lifetime of the
    // virtual display itself.
    let complete = CGCompleteDisplayConfiguration(config, 1);
    if !modes.is_null() {
        CFRelease(modes);
    }
    std::thread::sleep(Duration::from_millis(1000));
    let master = CGDisplayMirrorsDisplay(display_id);
    let note = format!(
        "begin={begin} mirror={mirror} mode={mode_select} origin={origin} complete={complete} mirrors={master} main={main} main_width={main_width} modes={mode_list}"
    );
    if complete != 0 {
        return Err(format!("CGCompleteDisplayConfiguration 返回 {complete}（{note}）"));
    }
    if master != 0 {
        return Err(format!("显示器仍在镜像 {master}（{note}）"));
    }
    Ok(note)
}

struct Created {
    display: *mut AnyObject,
    display_id: u32,
}

/// Create the `CGVirtualDisplay` and apply one mode. Runs inside an autorelease
/// pool so the temporary descriptor/settings/array do not leak.
fn create_virtual_display(
    width: u32,
    height: u32,
    refresh: u32,
    product_id: u32,
    serial_number: u32,
) -> Result<Created> {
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
        let _: () = msg_send![descriptor, setProductID: product_id];
        let _: () = msg_send![descriptor, setSerialNumber: serial_number];
        let _: () = msg_send![descriptor, setSerialNum: serial_number];
        // A zero physical size (the descriptor default) leaves WindowServer
        // refusing to attach the screen: every working implementation sets a
        // millimetre size and the sRGB primaries. 110 dpi keeps the size sane.
        let _: () = msg_send![descriptor,
            setSizeInMillimeters: NSSize {
                width: f64::from(width) * 25.4 / 110.0,
                height: f64::from(height) * 25.4 / 110.0,
            }
        ];
        let _: () = msg_send![descriptor,
            setWhitePoint: NSPoint { x: 0.3125, y: 0.3291 }
        ];
        let _: () = msg_send![descriptor,
            setBluePrimary: NSPoint { x: 0.1494, y: 0.0557 }
        ];
        let _: () = msg_send![descriptor,
            setGreenPrimary: NSPoint { x: 0.2559, y: 0.6983 }
        ];
        let _: () = msg_send![descriptor,
            setRedPrimary: NSPoint { x: 0.6797, y: 0.3203 }
        ];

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

fn create_active(width: u32, height: u32, refresh: u32) -> Result<Active> {
    let mut failures = Vec::new();
    for attempt in 0..IDENTITY_ATTEMPTS {
        let product_id = PRODUCT_ID + attempt;
        let serial_number = SERIAL_NUMBER + attempt;
        match create_active_with_identity(width, height, refresh, product_id, serial_number) {
            Ok(active) => return Ok(active),
            Err(error) => {
                let note = format!(
                    "vendor=0x{VENDOR_ID:04x} product=0x{product_id:04x} serial=0x{serial_number:04x}: {error:#}"
                );
                warn!("virtual display identity attempt {attempt} failed: {note}");
                failures.push(note);
            }
        }
    }
    Err(anyhow!(
        "无法让虚拟显示器进入活动显示器列表（已尝试 {IDENTITY_ATTEMPTS} 个显示器身份）：{}",
        failures.join("；")
    ))
}

fn create_active_with_identity(
    width: u32,
    height: u32,
    refresh: u32,
    product_id: u32,
    serial_number: u32,
) -> Result<Active> {
    let created = create_virtual_display(width, height, refresh, product_id, serial_number)?;
    // WindowServer publishes the new display asynchronously; the display
    // configuration transaction is only accepted once it has settled.
    std::thread::sleep(Duration::from_millis(1500));
    let config_note = match unsafe { configure_extended(created.display_id, width, height) } {
        Ok(note) => note,
        Err(error) => {
            unsafe { release(created.display) };
            wait_for_display_gone(created.display_id);
            return Err(anyhow!("无法把虚拟显示器设为扩展屏：{error}"));
        }
    };
    let Some(index) = wait_for_active_index(created.display_id) else {
        let pixels = crate::capture::monitors::pixels(created.display_id);
        let active = crate::capture::monitors::active_display_ids();
        let online = cg_online_ids();
        unsafe { release(created.display) };
        wait_for_display_gone(created.display_id);
        return Err(anyhow!(
            "虚拟显示器已创建，但没有进入活动显示器列表（displayID={} pixels={}x{} cg_active={active:?} cg_online={online:?} cfg[{config_note}]）",
            created.display_id,
            pixels.0,
            pixels.1
        ));
    };
    let device = crate::capture::monitors::ScreenDevice {
        index,
        display_id: created.display_id,
        name: format!("Capture screen {index}"),
    };
    let source = crate::capture::monitors::describe(&device, true);
    if source.width != width || source.height != height {
        warn!(
            "virtual display came up {}x{}, requested {width}x{height}",
            source.width, source.height
        );
    }
    info!(
        "virtual display created: displayID={} screen={} {}x{}@{} at {},{} identity=0x{:04x}/0x{:04x}/0x{:04x}",
        created.display_id,
        source.id,
        source.width,
        source.height,
        refresh,
        source.x,
        source.y,
        VENDOR_ID,
        product_id,
        serial_number
    );
    Ok(Active {
        display: created.display,
        display_id: created.display_id,
        source,
    })
}

/// Wait for the new display to become an active CoreGraphics display and return
/// its position in `CGGetActiveDisplayList` — the N ffmpeg's "Capture screen N"
/// parses, so no second enumeration has to agree with this one.
fn wait_for_active_index(display_id: u32) -> Option<u32> {
    for _ in 0..12 {
        if let Ok(devices) = crate::capture::monitors::screen_devices() {
            if let Some(device) = devices
                .into_iter()
                .find(|device| device.display_id == display_id)
            {
                return Some(device.index);
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    None
}

/// Wait until a released display leaves the active list before creating the
/// replacement, so WindowServer is not asked to juggle two virtual displays.
fn wait_for_display_gone(display_id: u32) {
    for _ in 0..16 {
        if !crate::capture::monitors::active_display_ids().contains(&display_id) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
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

/// The virtual display's CGDirectDisplayID while it is on, for the capture list
/// to label that screen.
pub(crate) fn active_display_id() -> Option<u32> {
    lock().active.as_ref().map(|active| active.display_id)
}

pub fn enable_sync() -> Result<VirtualDisplayStatus, String> {
    let mut state = lock();
    if state.active.is_some() {
        return Ok(status_of(&state));
    }
    let (width, height, refresh) = (state.width, state.height, state.refresh);
    match create_active(width, height, refresh) {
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
        info!(
            "virtual display {} released (displayID={})",
            active.source.id, active.display_id
        );
        unsafe { release(active.display) };
        wait_for_display_gone(active.display_id);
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
        unsafe { release(active.display) };
        wait_for_display_gone(active.display_id);
        let refresh = state.refresh;
        state.active = Some(create_active(width, height, refresh)?);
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
