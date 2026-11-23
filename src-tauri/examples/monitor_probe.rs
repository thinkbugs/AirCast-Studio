//! Product-layer probe: ask the app which capture sources it sees, then open a
//! real `ScreenCapture` on each one, measure content liveness and dump a frame.
//! This exercises the same code path a cast uses, so a green run here means the
//! capture source plumbing works — not just that DXGI exists.
use aerosend::capture::liveness;
use aerosend::capture::monitors;
use aerosend::capture::screen::ScreenCapture;
use std::time::Instant;

fn write_bmp(path: &std::path::Path, width: u32, height: u32, bgra: &[u8]) -> std::io::Result<()> {
    let w = width as usize;
    let h = height as usize;
    let step = (w / 240).max(1);
    let out_w = w / step;
    let out_h = h / step;
    let px = out_w * out_h * 3;
    let mut bytes: Vec<u8> = Vec::with_capacity(54 + px);
    fn put(v: u32, o: &mut Vec<u8>) {
        o.extend_from_slice(&v.to_le_bytes());
    }
    bytes.extend_from_slice(b"BM");
    put(54 + px as u32, &mut bytes);
    put(0, &mut bytes);
    put(54, &mut bytes);
    put(40, &mut bytes);
    put(out_w as u32, &mut bytes);
    put(out_h as u32, &mut bytes);
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&24u16.to_le_bytes());
    put(0, &mut bytes);
    put(px as u32, &mut bytes);
    put(0, &mut bytes);
    put(0, &mut bytes);
    put(0, &mut bytes);
    put(0, &mut bytes);
    for y in (0..out_h).rev() {
        for x in 0..out_w {
            let at = (y * step * w + x * step) * 4;
            bytes.push(bgra[at + 2]);
            bytes.push(bgra[at + 1]);
            bytes.push(bgra[at]);
        }
    }
    std::fs::write(path, &bytes)
}

fn probe(selector: &str) {
    let started = Instant::now();
    let mut capture = match ScreenCapture::for_source(Some(selector)) {
        Ok(c) => c,
        Err(e) => {
            println!("  capture failed: {e}");
            return;
        }
    };
    let source = capture.source().clone();
    println!(
        "  opened {} via {} in {:?}: {}x{} source={}x{} at ({},{}), primary={}",
        source.label,
        capture.backend_name(),
        started.elapsed(),
        capture.width(),
        capture.height(),
        source.width,
        source.height,
        source.x,
        source.y,
        source.primary
    );

    let mut buffer = Vec::new();
    let mut frames = 0usize;
    let mut verdict = None;
    let mut first = Vec::new();
    let deadline = Instant::now() + std::time::Duration::from_millis(1200);
    while Instant::now() < deadline {
        match capture.capture_frame_into(50, &mut buffer) {
            Ok(true) => {
                frames += 1;
                if verdict.is_none() {
                    verdict = Some(liveness::of_bgra(capture.width(), capture.height(), &buffer));
                    first = buffer.clone();
                }
            }
            Ok(false) => {}
            Err(e) => {
                println!("  capture error after {frames} frames: {e}");
                break;
            }
        }
    }

    if verdict.map(|v| v.is_blank()).unwrap_or(false) {
        println!("  duplicated frames are all black; switching this capture to GDI BitBlt");
        if let Err(e) = capture.use_gdi() {
            println!("  GDI fallback failed: {e}");
        } else {
            frames = 0;
            verdict = None;
            first = Vec::new();
            let deadline = Instant::now() + std::time::Duration::from_millis(400);
            while Instant::now() < deadline {
                match capture.capture_frame_into(50, &mut buffer) {
                    Ok(true) => {
                        frames += 1;
                        if verdict.is_none() {
                            verdict = Some(liveness::of_bgra(
                                capture.width(),
                                capture.height(),
                                &buffer,
                            ));
                            first = buffer.clone();
                        }
                    }
                    Ok(false) => {}
                    Err(e) => {
                        println!("  GDI capture error after {frames} frames: {e}");
                        break;
                    }
                }
            }
            println!("  backend is now {}", capture.backend_name());
        }
    }

    match verdict {
        Some(v) => {
            println!(
                "  received {frames} frames, liveness: {} of {} samples lit, max channel {} -> {}",
                v.lit,
                v.samples,
                v.max_channel,
                if v.is_blank() { "BLANK" } else { "content" }
            );
            let path = std::env::temp_dir().join(format!(
                "aerosend_frame_{}.bmp",
                source.label.replace(' ', "_")
            ));
            if let Err(e) = write_bmp(&path, capture.width(), capture.height(), &first) {
                println!("  frame dump failed: {e}");
            } else {
                println!("  frame dump: {}", path.display());
            }
        }
        None => println!("  no frame arrived in 1.2s (static or disconnected output)"),
    }
}

fn main() {
    let sources = match monitors::list() {
        Ok(s) => s,
        Err(e) => {
            println!("enumeration failed: {e}");
            return;
        }
    };
    println!("=== capture sources ({}) ===", sources.len());
    for source in &sources {
        println!(
            "  {:<10} {}x{} at ({},{}) rotation={} primary={} adapter={}",
            source.label,
            source.width,
            source.height,
            source.x,
            source.y,
            source.rotation,
            source.primary,
            source.adapter
        );
    }
    println!("\n=== per-source capture (production path) ===");
    for source in &sources {
        println!("{}:", source.label);
        probe(&source.id);
    }
}
