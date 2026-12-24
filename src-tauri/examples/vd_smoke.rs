//! Best-effort smoke for the macOS virtual display.
//!
//! Enable → list capture sources → disable, printing one line per step. Meant
//! for a macOS build runner (or a developer Mac); a runner without a GUI
//! session may refuse to create displays, which this reports instead of
//! failing the build. Run with:
//! `cargo run --release --target aarch64-apple-darwin --example vd_smoke`

fn main() {
    #[cfg(not(target_os = "macos"))]
    {
        println!("vd_smoke: skipped (not macOS)");
    }
    #[cfg(target_os = "macos")]
    {
        let before = aerosend::virtual_display::status_sync();
        println!(
            "vd_smoke: before {:?}",
            before
                .as_ref()
                .map(|status| (status.enabled, status.display.as_ref().map(|d| d.id.clone())))
        );
        match aerosend::virtual_display::enable_sync() {
            Ok(status) => {
                println!(
                    "vd_smoke: enabled display={:?} source={:?}",
                    status.display.as_ref().map(|d| (d.width, d.height)),
                    status.display.as_ref().map(|d| d.id.clone())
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
                std::thread::sleep(std::time::Duration::from_secs(1));
                match aerosend::virtual_display::disable_sync() {
                    Ok(status) => {
                        println!("vd_smoke: disabled enabled={} after", status.enabled);
                        println!("VD_SMOKE_OK");
                    }
                    Err(error) => println!("vd_smoke: disable failed: {error}"),
                }
            }
            Err(error) => {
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
        }
    }
}
