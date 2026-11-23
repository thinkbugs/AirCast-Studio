//! GDI BitBlt capture of one monitor — the fallback for sessions where Desktop
//! Duplication samples but returns an all-black surface (remote sessions,
//! headless virtual adapters, some VDD configurations) even though the desktop
//! is being composed normally.
//!
//! It copies the composed desktop of this session, so layered and DWM content
//! appears, but hardware-overlay video and HDR surfaces may not. The cursor is
//! not part of the BitBlt and is drawn into the same buffer explicitly.

use anyhow::{Context, Result};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC,
    ReleaseDC, SelectObject, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CAPTUREBLT, DIB_RGB_COLORS, HDC,
    HGDIOBJ, ROP_CODE, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL,
};

use super::monitors::CaptureSource;

/// One monitor copied with `BitBlt(SRCCOPY | CAPTUREBLT)` every frame.
pub struct GdiCapture {
    screen: HDC,
    mem: HDC,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
    width: u32,
    height: u32,
    origin: POINT,
    len: usize,
    /// When the last frame was actually handed to the caller. A static desktop
    /// is still re-sent at least once a second: a receiver that attaches after
    /// the first frame would otherwise wait forever for a picture.
    last_sent: Option<Instant>,
}

/// A screen that has not changed is re-sent this often.
const KEEPALIVE: Duration = Duration::from_millis(1000);

// The DC and bitmap are created and released on the capture thread; nothing
// else touches them.
unsafe impl Send for GdiCapture {}

impl GdiCapture {
    pub fn for_source(source: &CaptureSource) -> Result<Self> {
        let (width, height) = (source.width, source.height);
        if width == 0 || height == 0 {
            anyhow::bail!("{} has no desktop area to copy", source.label);
        }

        unsafe {
            let screen = GetDC(HWND::default());
            if screen.is_invalid() {
                anyhow::bail!("GetDC returned no screen device context");
            }
            let mem = CreateCompatibleDC(screen);
            if mem.is_invalid() {
                ReleaseDC(HWND::default(), screen);
                anyhow::bail!("CreateCompatibleDC failed");
            }

            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative height: rows arrive top-down, the order the encoder
                // and the liveness grid expect.
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };

            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .context("CreateDIBSection failed")?;
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                let _ = DeleteDC(mem);
                ReleaseDC(HWND::default(), screen);
                anyhow::bail!("CreateDIBSection returned no pixels");
            }
            let previous = SelectObject(mem, HGDIOBJ(bitmap.0));

            Ok(Self {
                screen,
                mem,
                bitmap,
                previous,
                bits: bits.cast(),
                width,
                height,
                origin: POINT {
                    x: source.x,
                    y: source.y,
                },
                len: width as usize * height as usize * 4,
                last_sent: None,
            })
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn capture_frame_into(&mut self, _timeout_ms: u32, data: &mut Vec<u8>) -> Result<bool> {
        unsafe {
            let copied = BitBlt(
                self.mem,
                0,
                0,
                self.width as i32,
                self.height as i32,
                self.screen,
                self.origin.x,
                self.origin.y,
                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
            );
            copied.context("BitBlt failed")?;
            self.draw_cursor();
            let _ = GdiFlush();

            // Match Desktop Duplication's contract: an unchanged desktop is not
            // a new frame, so a static screen is not re-encoded every tick — but
            // do send it again on a slow beat, or a receiver that started after
            // the first frame would never receive a picture.
            let pixels = std::slice::from_raw_parts(self.bits, self.len);
            let unchanged = data.len() == self.len && pixels == data.as_slice();
            let stale = self
                .last_sent
                .map(|sent| sent.elapsed() >= KEEPALIVE)
                .unwrap_or(true);
            if unchanged && !stale {
                return Ok(false);
            }

            data.resize(self.len, 0);
            std::ptr::copy_nonoverlapping(self.bits, data.as_mut_ptr(), self.len);
            self.last_sent = Some(Instant::now());
            Ok(true)
        }
    }

    /// The cursor is a separate sprite, not part of the composed desktop, so a
    /// BitBlt alone would ship a receiver with no pointer.
    unsafe fn draw_cursor(&self) {
        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut info).is_err() || info.flags.0 & CURSOR_SHOWING.0 == 0 {
            return;
        }
        let _ = DrawIconEx(
            self.mem,
            info.ptScreenPos.x - self.origin.x,
            info.ptScreenPos.y - self.origin.y,
            info.hCursor,
            0,
            0,
            0,
            None,
            DI_NORMAL,
        );
    }
}

impl Drop for GdiCapture {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem, self.previous);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.mem);
            ReleaseDC(HWND::default(), self.screen);
        }
    }
}
