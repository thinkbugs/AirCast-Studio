//! Enumerate the outputs the desktop is actually scanned out from, across every
//! DXGI adapter, so a cast can target a monitor other than the primary one —
//! including a virtual display that lives on its own adapter.
use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1, IDXGIOutput1, DXGI_OUTPUT_DESC,
};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW,
    CDS_UPDATEREGISTRY, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DISPLAY_DEVICEW,
    DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
    ENUM_DISPLAY_SETTINGS_MODE, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};

/// A monitor a cast can be pointed at. `id` is the Windows device name, which is
/// what the user sees in display settings and what we persist across restarts.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureSource {
    pub id: String,
    pub label: String,
    pub adapter: String,
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub primary: bool,
    /// 1 identity, 2 90°, 3 180°, 4 270°.
    pub rotation: u32,
    /// The display adapter's description, e.g. "AMD Radeon R5 220" or
    /// "Virtual Display Driver".
    pub driver: String,
    /// The output comes from a software display adapter, not a physical GPU
    /// connector. That is what extended-screen casting is for.
    pub virtual_display: bool,
}

/// A resolved output plus the adapter its D3D device must be created on.
pub struct OutputTarget {
    pub adapter: IDXGIAdapter,
    pub output: IDXGIOutput1,
    pub source: CaptureSource,
}

struct GdiMonitor {
    hmonitor: HMONITOR,
    name: String,
    rect: RECT,
    primary: bool,
}

unsafe extern "system" fn collect(
    hmonitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let list = &mut *(data.0 as *mut Vec<GdiMonitor>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmonitor, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        let end = info.szDevice.iter().position(|c| *c == 0).unwrap_or(info.szDevice.len());
        list.push(GdiMonitor {
            hmonitor,
            name: String::from_utf16_lossy(&info.szDevice[..end]),
            rect: info.monitorInfo.rcMonitor,
            primary: (info.monitorInfo.dwFlags & 1) != 0,
        });
    }
    TRUE
}

unsafe fn gdi_monitors() -> Vec<GdiMonitor> {
    let mut monitors: Vec<GdiMonitor> = Vec::new();
    let ptr = &mut monitors as *mut Vec<GdiMonitor> as isize;
    let _ = EnumDisplayMonitors(HDC::default(), None, Some(collect), LPARAM(ptr));
    monitors
}

pub(crate) fn utf16_field(raw: &[u16]) -> String {
    let end = raw.iter().position(|c| *c == 0).unwrap_or(raw.len());
    String::from_utf16_lossy(&raw[..end])
}

/// An output belongs to a software adapter when PnP puts it under the root
/// enumerator, or when its description says so. Both checks are needed: the
/// IddCx sample and vendor builds disagree about the device id prefix.
fn is_virtual_display(device_id: &str, driver: &str) -> bool {
    let id = device_id.to_ascii_lowercase();
    let driver = driver.to_ascii_lowercase();
    id.starts_with("root\\")
        || driver.contains("virtual display")
        || driver.contains("gameviewer")
        || driver.contains("idddriver")
}

/// The adapter behind each monitor device name. Enumerating with a null name
/// yields the adapters themselves, whose `DeviceName` is the `\\.\DISPLAYn` id
/// DXGI and GDI both report for an output; asking for the monitor index of that
/// name instead returns the *monitor* ("Generic PnP Monitor"), which tells us
/// nothing about who drives the output.
fn adapter_identities() -> HashMap<String, (String, bool)> {
    let mut identities = HashMap::new();
    unsafe {
        for index in 0..64 {
            let mut adapter = DISPLAY_DEVICEW::default();
            adapter.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as u32;
            if !EnumDisplayDevicesW(PCWSTR::null(), index, &mut adapter, 0).as_bool() {
                break;
            }
            let name = utf16_field(&adapter.DeviceName);
            if name.is_empty() {
                continue;
            }
            let driver = utf16_field(&adapter.DeviceString);
            let virtual_display = is_virtual_display(&utf16_field(&adapter.DeviceID), &driver);
            identities.insert(name.to_ascii_lowercase(), (driver, virtual_display));
        }
    }
    identities
}

fn describe(
    adapter: &str,
    desc: &DXGI_OUTPUT_DESC,
    gdi: Option<&GdiMonitor>,
    identities: &HashMap<String, (String, bool)>,
) -> Option<CaptureSource> {
    let rect = gdi.map(|m| m.rect).unwrap_or(desc.DesktopCoordinates);
    let name = gdi
        .map(|m| m.name.clone())
        .unwrap_or_else(|| utf16_field(&desc.DeviceName));
    if name.is_empty() {
        return None;
    }
    let (driver, virtual_display) = identities
        .get(&name.to_ascii_lowercase())
        .cloned()
        .unwrap_or_default();
    Some(CaptureSource {
        label: name.trim_start_matches("\\\\.\\").to_string(),
        id: name,
        adapter: adapter.to_string(),
        width: (rect.right - rect.left).max(0) as u32,
        height: (rect.bottom - rect.top).max(0) as u32,
        x: rect.left,
        y: rect.top,
        primary: gdi.map(|m| m.primary).unwrap_or(false),
        rotation: desc.Rotation.0 as u32,
        driver,
        virtual_display,
    })
}

/// Every output currently attached to the desktop, primary first, then left to
/// right. An adapter with no attached output (a virtual adapter that is installed
/// but not connected) contributes nothing — that is the correct state to show.
pub fn list() -> Result<Vec<CaptureSource>> {
    unsafe {
        let monitors = gdi_monitors();
        let identities = adapter_identities();
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().context("Creating the DXGI factory failed")?;
        let mut sources = Vec::new();
        for adapter_index in 0.. {
            let Ok(adapter) = factory.EnumAdapters(adapter_index) else {
                break;
            };
            let adapter_name = adapter
                .GetDesc()
                .map(|d| utf16_field(&d.Description))
                .unwrap_or_default();
            for output_index in 0.. {
                let Ok(output) = adapter.EnumOutputs(output_index) else {
                    break;
                };
                let Ok(desc) = output.GetDesc() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let gdi = monitors.iter().find(|m| m.hmonitor == desc.Monitor);
                if let Some(source) = describe(&adapter_name, &desc, gdi, &identities) {
                    sources.push(source);
                }
            }
        }
        sources.sort_by(|a, b| {
            b.primary
                .cmp(&a.primary)
                .then(a.x.cmp(&b.x))
                .then(a.y.cmp(&b.y))
        });
        Ok(sources)
    }
}

/// Resolve a persisted source id to a live output. `None` means the primary
/// monitor. When the named display is gone (unplugged, driver reloaded) the
/// error lists what does exist so the caller can fall back deliberately.
pub fn resolve(selector: Option<&str>) -> Result<OutputTarget> {
    unsafe {
        let monitors = gdi_monitors();
        let identities = adapter_identities();
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().context("Creating the DXGI factory failed")?;
        let mut first_attached: Option<OutputTarget> = None;
        let mut available: Vec<String> = Vec::new();

        for adapter_index in 0.. {
            let Ok(adapter) = factory.EnumAdapters(adapter_index) else {
                break;
            };
            let adapter_name = adapter
                .GetDesc()
                .map(|d| utf16_field(&d.Description))
                .unwrap_or_default();
            for output_index in 0.. {
                let Ok(output) = adapter.EnumOutputs(output_index) else {
                    break;
                };
                let Ok(desc) = output.GetDesc() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let gdi = monitors.iter().find(|m| m.hmonitor == desc.Monitor);
                let Some(source) = describe(&adapter_name, &desc, gdi, &identities) else {
                    continue;
                };
                available.push(source.label.clone());
                let Ok(output1) = output.cast::<IDXGIOutput1>() else {
                    continue;
                };
                let target = OutputTarget {
                    adapter: adapter.clone(),
                    output: output1,
                    source,
                };
                let matched = match selector {
                    Some(wanted) => {
                        target.source.id.eq_ignore_ascii_case(wanted)
                            || target.source.label.eq_ignore_ascii_case(wanted)
                    }
                    None => target.source.primary,
                };
                if matched {
                    return Ok(target);
                }
                if first_attached.is_none() {
                    first_attached = Some(target);
                }
            }
        }

        match (selector, first_attached) {
            (Some(wanted), _) => Err(anyhow!(
                "display {wanted} has no attached output (available: {})",
                if available.is_empty() {
                    "none".to_string()
                } else {
                    available.join(", ")
                }
            )),
            (None, Some(target)) => Ok(target),
            (None, None) => Err(anyhow!("no display output is attached to the desktop")),
        }
    }
}

/// One resolution an output can be driven at, as Windows lists it in its own
/// display settings.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub bits_per_pixel: u32,
    pub current: bool,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A `DEVMODEW` the display driver is willing to fill in: it refuses the call
/// unless the struct declares its own size first.
fn blank_mode() -> DEVMODEW {
    let mut mode = DEVMODEW::default();
    mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
    mode
}

fn read_mode(device: &str, index: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
    let name = wide(device);
    let mut mode = blank_mode();
    let ok = unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), index, &mut mode) }.as_bool();
    ok.then_some(mode)
}

/// Every mode record the output advertises, in the order the driver lists them.
fn raw_modes(device: &str) -> Vec<DEVMODEW> {
    (0..512u32)
        .map_while(|index| read_mode(device, ENUM_DISPLAY_SETTINGS_MODE(index)))
        .collect()
}

/// Resolutions an output offers. A virtual adapter advertises exactly what its
/// own configuration lists, so this is also the honest answer to "what can the
/// extended screen become" — anything missing here is genuinely unavailable.
pub fn modes(device: &str) -> Vec<DisplayMode> {
    let current = read_mode(device, ENUM_CURRENT_SETTINGS)
        .map(|mode| (mode.dmPelsWidth, mode.dmPelsHeight, mode.dmDisplayFrequency));
    let mut seen: HashSet<(u32, u32, u32)> = HashSet::new();
    let mut list = Vec::new();
    for mode in raw_modes(device) {
        let key = (mode.dmPelsWidth, mode.dmPelsHeight, mode.dmDisplayFrequency);
        if key.0 == 0 || key.1 == 0 || !seen.insert(key) {
            continue;
        }
        list.push(DisplayMode {
            width: key.0,
            height: key.1,
            refresh_hz: key.2,
            bits_per_pixel: mode.dmBitsPerPel,
            current: current == Some(key),
        });
    }
    list.sort_by(|a, b| {
        (b.width * b.height, b.refresh_hz).cmp(&(a.width * a.height, a.refresh_hz))
    });
    list
}

/// Drive an output at one of its own modes and write it to the registry, so the
/// screen comes back at that size when the driver is re-enabled. The `DEVMODEW`
/// is taken from the driver's record of the mode rather than built here: only
/// the geometry is ours, the rest stays a value this output accepts.
pub fn set_resolution(device: &str, width: u32, height: u32) -> Result<DisplayMode> {
    // The driver lists one record per refresh rate, in an order that starts at
    // its own default (60 Hz is rarely first). Casting never needs more than 60
    // fps and a high refresh rate costs bitrate, so pick the mode nearest to it.
    let nearest_60 = |mode: &DEVMODEW| match mode.dmDisplayFrequency {
        0 => u32::MAX,
        hz => hz.abs_diff(60),
    };
    let Some(mut mode) = raw_modes(device)
        .into_iter()
        .filter(|mode| mode.dmPelsWidth == width && mode.dmPelsHeight == height)
        .min_by_key(nearest_60)
    else {
        return Err(anyhow!(
            "这块显示器不支持 {width}×{height}，请在扩展屏配置里先加上这个分辨率"
        ));
    };
    mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY;
    let name = wide(device);
    let change = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(name.as_ptr()),
            Some(&mode),
            HWND::default(),
            CDS_UPDATEREGISTRY,
            None,
        )
    };
    if change != DISP_CHANGE_SUCCESSFUL {
        return Err(anyhow!(
            "设置 {width}×{height} 失败：{}",
            change_text(change.0)
        ));
    }
    Ok(DisplayMode {
        width,
        height,
        refresh_hz: mode.dmDisplayFrequency,
        bits_per_pixel: mode.dmBitsPerPel,
        current: true,
    })
}

/// The codes a resolution change actually returns; the rest are rare enough that
/// the number is more useful than a guess.
fn change_text(code: i32) -> String {
    match code {
        1 => "系统需要重启才能应用这个显示模式".to_string(),
        -1 => "显示驱动拒绝了这次修改".to_string(),
        -2 => "这个分辨率或刷新率不被支持".to_string(),
        -3 => "无法保存显示设置（注册表写入被拒绝）".to_string(),
        other => format!("显示设置返回错误码 {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{is_virtual_display, modes};

    #[test]
    fn software_display_adapters_are_recognised() {
        assert!(is_virtual_display(
            "ROOT\\MTTVDD\\0000",
            "Virtual Display Driver"
        ));
        assert!(is_virtual_display(
            "ROOT\\DISPLAY\\0001",
            "Microsoft Basic Display Adapter"
        ));
        assert!(is_virtual_display(
            "PCI\\VEN_1AF4&DEV_1050",
            "GameViewer Virtual Display Adapter"
        ));
        assert!(!is_virtual_display(
            "PCI\\VEN_1002&DEV_6611",
            "AMD Radeon R5 220"
        ));
        assert!(!is_virtual_display("PCI\\VEN_8086&DEV_3E9B", "Intel(R) UHD Graphics 630"));
    }

    /// The picker in Settings starts from the mode the screen is already in, so
    /// the current one has to be among those advertised.
    #[test]
    fn an_attached_output_lists_its_current_mode() {
        let sources = super::list().expect("this machine has at least one output");
        let primary = sources.iter().find(|source| source.primary).unwrap();
        let modes = modes(&primary.id);
        assert!(!modes.is_empty(), "{} advertises no modes", primary.id);
        assert!(
            modes.iter().any(|mode| mode.current),
            "the current mode of {} is missing from {modes:?}",
            primary.id
        );
    }
}
