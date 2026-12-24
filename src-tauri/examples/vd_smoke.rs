//! Best-effort smoke for the macOS virtual display.
//!
//! Enable → list capture sources → disable, printing one line per step. Meant
//! for a macOS build runner (or a developer Mac); a runner without a GUI
//! session may refuse to create displays, which this reports instead of
//! failing the build. The main thread pumps the run loop while enable runs on a
//! worker, the way the real app's event loop does: `CGVirtualDisplay` is handed
//! the main dispatch queue and its setup callbacks never run while main sleeps.
//! Run with:
//! `cargo run --release --target aarch64-apple-darwin --example vd_smoke`

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8)
            -> i32;
        static kCFRunLoopDefaultMode: *const c_void;
    }

    pub fn main_run_loop(seconds: f64) {
        unsafe {
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, 0);
        }
    }

    pub fn run() {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(aerosend::virtual_display::enable_sync());
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut result = None;
        while Instant::now() < deadline {
            main_run_loop(0.25);
            if let Ok(value) = rx.try_recv() {
                result = Some(value);
                break;
            }
        }
        match result {
            Some(Ok(status)) => {
                println!(
                    "vd_smoke: enabled display={:?} source={:?}",
                    status.display.as_ref().map(|d| (d.width, d.height)),
                    status.display.as_ref().map(|d| d.id.clone())
                );
                // Let WindowServer settle with the run loop still pumping.
                main_run_loop(1.0);
                println!(
                    "vd_smoke: cg_active={:?} cg_online={:?}",
                    aerosend::virtual_display::cg_display_ids(),
                    aerosend::virtual_display::cg_online_ids()
                );
                match aerosend::capture::monitors::list() {
                    Ok(list) => {
                        for source in &list {
                            println!(
                                "vd_smoke: source id={} label={} {}x{} virtual={}",
                                source.id,
                                source.label,
                                source.width,
                                source.height,
                                source.virtual_display
                            );
                        }
                    }
                    Err(error) => println!("vd_smoke: list failed: {error:#}"),
                }
                match aerosend::virtual_display::disable_sync() {
                    Ok(status) => {
                        println!("vd_smoke: disabled enabled={} after", status.enabled);
                        println!("VD_SMOKE_OK");
                    }
                    Err(error) => println!("vd_smoke: disable failed: {error}"),
                }
            }
            Some(Err(error)) => {
                println!("vd_smoke: enable FAILED: {error}");
                match aerosend::capture::monitors::screen_devices() {
                    Ok(devices) => println!(
                        "vd_smoke: ffmpeg screens: {:?}",
                        devices
                            .iter()
                            .map(|device| (device.index, device.name.clone()))
                            .collect::<Vec<_>>()
                    ),
                    Err(list_error) => println!("vd_smoke: ffmpeg list failed: {list_error:#}"),
                }
            }
            None => println!("vd_smoke: enable timed out"),
        }
    }
}

fn main() {
    #[cfg(not(target_os = "macos"))]
    {
        println!("vd_smoke: skipped (not macOS)");
    }
    #[cfg(target_os = "macos")]
    {
        mac::run();
    }
}
