// A GUI-subsystem harness for the one bug that only a release build can show:
// a console program spawned without CREATE_NO_WINDOW gets its own terminal
// window, and only when its parent has no console — which is exactly how the
// installed app runs, and not how a `cargo test` binary runs.
//
//   cargo run --release --example fpsap-window
//
// It calls the real `airplay::fpsap::m1`, the same function the AirPlay 2
// handshake uses for FairPlay SAP, twice, and writes what happened to a file
// because a windowless process has nowhere to print. Count terminal windows
// before and after: the fixed spawn makes none.
#![windows_subsystem = "windows"]

use std::time::Duration;

const REPORT: &str = r"C:\Users\Public\aerosend-verify\harness-out.txt";

fn main() {
    let mut lines = Vec::new();
    for round in 0..2 {
        match aerosend::airplay::fpsap::m1() {
            Ok(bytes) => lines.push(format!("round {round}: helper answered {} bytes", bytes.len())),
            Err(e) => lines.push(format!("round {round}: {e:#}")),
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    let _ = std::fs::write(REPORT, lines.join("\n") + "\n");
}
