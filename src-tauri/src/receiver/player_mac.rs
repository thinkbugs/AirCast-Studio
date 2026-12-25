//! AVPlayer playback for the DLNA renderer on macOS.
//!
//! The Windows player uses `IMFMediaEngine` (`player.rs`). macOS has no Media
//! Foundation; the same job is done by `AVPlayer`, the system media engine
//! behind QuickTime and Safari: it resolves an arbitrary HTTP URL, decodes
//! MP4/MOV/HLS/MP3/WAV/FLAC and renders into an `AVPlayerView` window placed on
//! the monitor the operator picked.
//!
//! ## Threading
//!
//! AppKit windows and views are created and torn down on the main queue; the
//! player thread owns (and talks to) the `AVPlayer` and dispatches window
//! updates asynchronously to main, so it can never deadlock against a main
//! thread that is joining it. A 40 ms poll loop publishes `PlaybackState` the
//! same way the Windows player does, one snapshot behind a mutex.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use objc2::msg_send;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_av_foundation::AVPlayer;
use objc2_core_media::CMTime;
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use tracing::warn;

use crate::receiver::error::{CastError, CastResult};
use crate::receiver::track::Track;

const POLL_MS: u64 = 40;
const WINDOW_LEVEL: isize = 25; // NSStatusWindowLevel: above the menu bar and Dock.
const COLLECTION_BEHAVIOR: usize = (1 << 0) | (1 << 4) | (1 << 8); // all spaces | stationary | fullscreen auxiliary

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// No source has been set.
    Idle,
    /// A source has been set and is not playing yet.
    Loading,
    Playing,
    Paused,
    Stopped,
    Ended,
    Error,
}

/// The snapshot the control plane answers SOAP from.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackState {
    pub phase: Phase,
    pub uri: Option<String>,
    /// Seconds. Zero when the source has no known duration.
    pub position: f64,
    pub duration: f64,
    /// 0.0–1.0.
    pub volume: f64,
    pub muted: bool,
    pub error: Option<String>,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            uri: None,
            position: 0.0,
            duration: 0.0,
            volume: 0.5,
            muted: false,
            error: None,
        }
    }
}

/// What every receiver protocol can ask its player to do.
pub trait Transport: Send + Sync {
    fn load(&self, uri: &str) -> CastResult<()>;
    fn play(&self) -> CastResult<()>;
    fn pause(&self) -> CastResult<()>;
    fn stop(&self) -> CastResult<()>;
    fn seek(&self, seconds: f64) -> CastResult<()>;
    fn set_volume(&self, volume: f64) -> CastResult<()>;
    fn set_mute(&self, muted: bool) -> CastResult<()>;
    fn state(&self) -> PlaybackState;
    fn set_next(&self, _uri: &str) -> CastResult<()> {
        Err(CastError::Unsupported("no playlist to hold a next source"))
    }
    fn next(&self) -> CastResult<()> {
        Err(CastError::Unsupported("no playlist to advance"))
    }
    fn previous(&self) -> CastResult<()> {
        Err(CastError::Unsupported("no playlist to step back"))
    }
    fn has_next(&self) -> bool {
        false
    }
    fn current(&self) -> Option<Track> {
        self.state().uri.as_deref().map(Track::from_uri)
    }
    fn present(&self, _rect: Option<(i32, i32, i32, i32)>) -> CastResult<()> {
        Ok(())
    }
    fn bounds(&self, _rect: (i32, i32, i32, i32)) -> CastResult<()> {
        Ok(())
    }
    /// Hide the player's own video window without stopping playback.
    fn hide_video(&self) -> CastResult<()> {
        Ok(())
    }
}

/// Why the renderer cannot play on a platform without AVFoundation.
pub const NO_PLAYER: &str = "DLNA 接收播放暂不支持此平台";

/// Photo formats a DLNA controller may push. AVPlayer only plays timed media
/// (a JPEG fails as an unsupported asset), so stills are tracked without an
/// item and reported as loaded/playing the way the Windows player does.
fn is_still_image(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or(&lower);
    [
        ".jpg", ".jpeg", ".png", ".webp", ".gif", ".bmp", ".heic", ".heif", ".avif",
    ]
    .iter()
    .any(|ext| path.ends_with(ext))
}

/// Objective-C objects created by `create_ui_on_main`; `window`/`view` are null
/// when the transport was started headless (audio-only tests).
struct Ui {
    window: *mut AnyObject,
    view: *mut AnyObject,
    player: *mut AnyObject,
}

// The pointers are only dereferenced on the main queue (UI) or by the player
// thread (AVPlayer), and the lifetime is governed by the player thread + the
// teardown closure it posts last.
unsafe impl Send for Ui {}
unsafe impl Sync for Ui {}

// ---------------------------------------------------------------- frameworks

extern "C" {
    fn dlopen(filename: *const std::ffi::c_char, flag: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const std::ffi::c_char) -> *mut c_void;
    fn pthread_main_np() -> i32;
}

/// AVFoundation/AVKit are not linked directly; loading them by path makes the
/// Objective-C classes visible to `AnyClass::get` without adding link flags.
fn ensure_frameworks() {
    static FRAMEWORKS: OnceLock<()> = OnceLock::new();
    FRAMEWORKS.get_or_init(|| unsafe {
        for path in [
            c"/System/Library/Frameworks/AVFoundation.framework/AVFoundation",
            c"/System/Library/Frameworks/AVKit.framework/AVKit",
        ] {
            dlopen(path.as_ptr(), 2);
        }
    });
}

// ------------------------------------------------------------ main dispatch

type DispatchWork = unsafe extern "C" fn(*mut c_void);
type DispatchAsync = unsafe extern "C" fn(*mut c_void, *mut c_void, DispatchWork);
type DispatchSync = unsafe extern "C" fn(*mut c_void, *mut c_void, DispatchWork);

struct DispatchApi {
    queue: *mut c_void,
    async_f: DispatchAsync,
    sync_f: DispatchSync,
}

unsafe impl Send for DispatchApi {}
unsafe impl Sync for DispatchApi {}

fn dispatch_api() -> Result<&'static DispatchApi, CastError> {
    static API: OnceLock<Result<DispatchApi, String>> = OnceLock::new();
    API.get_or_init(|| {
        unsafe {
            let mut handles = vec![(-2isize) as *mut c_void]; // RTLD_DEFAULT
            for path in [
                c"/usr/lib/system/libdispatch.dylib",
                c"/usr/lib/libSystem.B.dylib",
            ] {
                let handle = dlopen(path.as_ptr(), 2);
                if !handle.is_null() {
                    handles.push(handle);
                }
            }
            let mut queue = std::ptr::null_mut();
            for handle in &handles {
                // dispatch_get_main_queue is a macro around &_dispatch_main_q.
                let symbol = dlsym(*handle, c"_dispatch_main_q".as_ptr());
                if !symbol.is_null() {
                    queue = symbol;
                    break;
                }
            }
            if queue.is_null() {
                for handle in &handles {
                    let symbol = dlsym(*handle, c"dispatch_get_main_queue".as_ptr());
                    if symbol.is_null() {
                        continue;
                    }
                    let get: unsafe extern "C" fn() -> *mut c_void = std::mem::transmute(symbol);
                    queue = get();
                    if !queue.is_null() {
                        break;
                    }
                }
            }
            let mut async_f: Option<DispatchAsync> = None;
            let mut sync_f: Option<DispatchSync> = None;
            for handle in &handles {
                if async_f.is_none() {
                    let symbol = dlsym(*handle, c"dispatch_async_f".as_ptr());
                    if !symbol.is_null() {
                        async_f = Some(std::mem::transmute(symbol));
                    }
                }
                if sync_f.is_none() {
                    let symbol = dlsym(*handle, c"dispatch_sync_f".as_ptr());
                    if !symbol.is_null() {
                        sync_f = Some(std::mem::transmute(symbol));
                    }
                }
            }
            match (queue.is_null(), async_f, sync_f) {
                (false, Some(async_f), Some(sync_f)) => Ok(DispatchApi {
                    queue,
                    async_f,
                    sync_f,
                }),
                _ => Err("libdispatch 主队列不可用".to_string()),
            }
        }
    })
    .as_ref()
    .map_err(|_| CastError::InvalidState("main dispatch queue unavailable"))
}

unsafe extern "C" fn run_once<F: FnOnce() + Send + 'static>(context: *mut c_void) {
    let work = Box::from_raw(context as *mut F);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
}

fn dispatch_async_main<F: FnOnce() + Send + 'static>(work: F) {
    if unsafe { pthread_main_np() != 0 } {
        work();
        return;
    }
    let Ok(api) = dispatch_api() else {
        warn!("DLNA AVPlayer: main dispatch queue unavailable");
        return;
    };
    let context = Box::into_raw(Box::new(work)) as *mut c_void;
    unsafe {
        (api.async_f)(
            api.queue,
            context,
            run_once::<F> as DispatchWork,
        );
    }
}

fn dispatch_sync_main<F: FnOnce() + Send + 'static>(work: F) -> CastResult<()> {
    if unsafe { pthread_main_np() != 0 } {
        work();
        return Ok(());
    }
    let api = dispatch_api()?;
    let context = Box::into_raw(Box::new(work)) as *mut c_void;
    unsafe {
        (api.sync_f)(
            api.queue,
            context,
            run_once::<F> as DispatchWork,
        );
    }
    Ok(())
}

// --------------------------------------------------------------- UI geometry

unsafe fn primary_screen_frame() -> NSRect {
    if let Some(cls) = AnyClass::get(c"NSScreen") {
        let screen: *mut AnyObject = msg_send![cls, mainScreen];
        if !screen.is_null() {
            let frame: NSRect = msg_send![screen, frame];
            if frame.size.width > 0.0 && frame.size.height > 0.0 {
                return frame;
            }
        }
    }
    NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(1280.0, 720.0),
    )
}

unsafe fn default_window_frame() -> NSRect {
    let screen = primary_screen_frame();
    let width = 960.0f64.min(screen.size.width);
    let height = 540.0f64.min(screen.size.height);
    NSRect::new(
        NSPoint::new(
            screen.origin.x + (screen.size.width - width) / 2.0,
            screen.origin.y + (screen.size.height - height) / 2.0,
        ),
        NSSize::new(width, height),
    )
}

/// Match the physical-pixel monitor rectangle reported by Tauri (`monitor_rect`
/// in `commands/receiver.rs`) to an AppKit screen. Tauri multiplies the
/// CoreGraphics point bounds by the screen's backing scale; NSScreen.frame is
/// already in global points and has a bottom-left origin, which is the space
/// `NSWindow setFrame:` expects.
unsafe fn frame_for_monitor(bounds: (i32, i32, i32, i32)) -> Option<NSRect> {
    let cls = AnyClass::get(c"NSScreen")?;
    let main_screen: *mut AnyObject = msg_send![cls, mainScreen];
    let main_frame = if main_screen.is_null() {
        primary_screen_frame()
    } else {
        let frame: NSRect = msg_send![main_screen, frame];
        frame
    };
    let screens: *mut AnyObject = msg_send![cls, screens];
    if !screens.is_null() {
        let count: usize = msg_send![screens, count];
        for index in 0..count {
            let screen: *mut AnyObject = msg_send![screens, objectAtIndex: index];
            if screen.is_null() {
                continue;
            }
            let frame: NSRect = msg_send![screen, frame];
            let scale: f64 = msg_send![screen, backingScaleFactor];
            let scale = if scale > 0.0 { scale } else { 1.0 };
            let top = main_frame.size.height - (frame.origin.y + frame.size.height);
            let px = (frame.origin.x * scale).round() as i32;
            let py = (top * scale).round() as i32;
            let pw = (frame.size.width * scale).round() as i32;
            let ph = (frame.size.height * scale).round() as i32;
            let (bx, by, bw, bh) = bounds;
            if (px - bx).abs() <= 4
                && (py - by).abs() <= 4
                && (pw - bw).abs() <= 4
                && (ph - bh).abs() <= 4
            {
                return Some(frame);
            }
        }
    }
    if !main_screen.is_null() {
        Some(main_frame)
    } else {
        None
    }
}

unsafe fn destroy_ui_on_main(ui: &Ui) {
    if !ui.view.is_null() {
        let _: () = msg_send![ui.view, setPlayer: null_mut::<AnyObject>()];
    }
    if !ui.player.is_null() {
        let _: () = msg_send![ui.player, pause];
        let _: () = msg_send![ui.player, replaceCurrentItemWithPlayerItem: null_mut::<AnyObject>()];
        let _: () = msg_send![ui.player, release];
    }
    if !ui.window.is_null() {
        let _: () = msg_send![ui.window, orderOut: null_mut::<AnyObject>()];
        let _: () = msg_send![ui.window, close];
        let _: () = msg_send![ui.window, release];
    }
    if !ui.view.is_null() {
        let _: () = msg_send![ui.view, release];
    }
}

unsafe fn apply_window_on_main(ui: &Ui, bounds: Option<(i32, i32, i32, i32)>, show: bool) {
    if ui.window.is_null() {
        return;
    }
    let frame = bounds
        .and_then(|rect| frame_for_monitor(rect))
        .unwrap_or_else(|| unsafe { default_window_frame() });
    let _: () = msg_send![ui.window, setFrame: frame, display: true];
    if !ui.view.is_null() {
        let view_frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(frame.size.width, frame.size.height),
        );
        let _: () = msg_send![ui.view, setFrame: view_frame];
    }
    if show {
        let _: () = msg_send![ui.window, orderFrontRegardless];
    }
}

fn apply_window(ui: &Arc<Ui>, bounds: Option<(i32, i32, i32, i32)>, show: bool) {
    if ui.window.is_null() {
        return;
    }
    let ui = Arc::clone(ui);
    dispatch_async_main(move || unsafe {
        apply_window_on_main(&ui, bounds, show);
    });
}

fn hide_window(ui: &Arc<Ui>) {
    if ui.window.is_null() {
        return;
    }
    let ui = Arc::clone(ui);
    dispatch_async_main(move || unsafe {
        let _: () = msg_send![ui.window, orderOut: null_mut::<AnyObject>()];
    });
}

// ------------------------------------------------------------------ creation

unsafe fn create_audio_only() -> Result<Ui, String> {
    objc2::rc::autoreleasepool(|_| {
        ensure_frameworks();
        let player_cls = AnyClass::get(c"AVPlayer").ok_or("AVPlayer class unavailable")?;
        let player: *mut AnyObject = msg_send![player_cls, alloc];
        let player: *mut AnyObject = msg_send![player, initWithPlayerItem: null_mut::<AnyObject>()];
        if player.is_null() {
            return Err("AVPlayer init failed".into());
        }
        Ok(Ui {
            window: null_mut(),
            view: null_mut(),
            player,
        })
    })
}

unsafe fn create_ui_on_main() -> Result<Ui, String> {
    objc2::rc::autoreleasepool(|_| {
        ensure_frameworks();
        let window_cls = AnyClass::get(c"NSWindow").ok_or("NSWindow class unavailable")?;
        let view_cls = AnyClass::get(c"AVPlayerView").ok_or("AVPlayerView class unavailable")?;
        let player_cls = AnyClass::get(c"AVPlayer").ok_or("AVPlayer class unavailable")?;

        let frame = default_window_frame();
        let window: *mut AnyObject = msg_send![window_cls, alloc];
        let window: *mut AnyObject =
            msg_send![window, initWithContentRect: frame, styleMask: 0usize, backing: 2usize, defer: false];
        if window.is_null() {
            return Err("NSWindow init failed".into());
        }
        let _: () = msg_send![window, setReleasedWhenClosed: false];
        let _: () = msg_send![window, setLevel: WINDOW_LEVEL];
        let _: () = msg_send![window, setCollectionBehavior: COLLECTION_BEHAVIOR];
        let _: () = msg_send![window, setOpaque: true];
        let _: () = msg_send![window, setHasShadow: false];
        if let Some(color_cls) = AnyClass::get(c"NSColor") {
            let black: *mut AnyObject = msg_send![color_cls, blackColor];
            if !black.is_null() {
                let _: () = msg_send![window, setBackgroundColor: black];
            }
        }

        let view: *mut AnyObject = msg_send![view_cls, alloc];
        let view: *mut AnyObject = msg_send![view, initWithFrame: frame];
        if view.is_null() {
            let _: () = msg_send![window, release];
            return Err("AVPlayerView init failed".into());
        }
        let _: () = msg_send![view, setControlsStyle: 0isize];
        let gravity = NSString::from_str("AVLayerVideoGravityResizeAspect");
        let _: () = msg_send![view, setVideoGravity: &*gravity];
        let _: () = msg_send![view, setAllowsPictureInPicturePlayback: false];

        let player: *mut AnyObject = msg_send![player_cls, alloc];
        let player: *mut AnyObject = msg_send![player, initWithPlayerItem: null_mut::<AnyObject>()];
        if player.is_null() {
            let _: () = msg_send![view, release];
            let _: () = msg_send![window, release];
            return Err("AVPlayer init failed".into());
        }
        let _: () = msg_send![view, setPlayer: player];
        let _: () = msg_send![window, setContentView: view];
        Ok(Ui {
            window,
            view,
            player,
        })
    })
}

fn create_ui(show_video: bool) -> CastResult<Ui> {
    if !show_video {
        return unsafe { create_audio_only() }.map_err(|error| {
            warn!("DLNA AVPlayer headless start failed: {error}");
            CastError::InvalidState("AVPlayer unavailable")
        });
    }
    let (tx, rx) = channel::<Result<Ui, String>>();
    dispatch_sync_main(move || {
        let result = unsafe { create_ui_on_main() };
        if let Err(error) = tx.send(result) {
            if let Ok(ui) = error.0 {
                unsafe { destroy_ui_on_main(&ui) };
            }
        }
    })?;
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(ui)) => Ok(ui),
        Ok(Err(error)) => {
            warn!("DLNA AVPlayer window failed: {error}");
            Err(CastError::InvalidState("AVPlayer window unavailable"))
        }
        Err(_) => Err(CastError::Timeout),
    }
}

// ------------------------------------------------------------------- player

enum Command {
    Load(String),
    Play,
    Pause,
    Stop,
    Seek(f64),
    Volume(f64),
    Mute(bool),
    Bounds((i32, i32, i32, i32)),
    Present(Option<(i32, i32, i32, i32)>),
    Hide,
    Quit,
}

/// AVPlayer-backed [`Transport`].
pub struct MediaEngineTransport {
    tx: Sender<Command>,
    state: Arc<Mutex<PlaybackState>>,
    thread: Option<JoinHandle<()>>,
}

impl MediaEngineTransport {
    /// Start the player. `show_video` only decides whether a window is created
    /// and shown when a source is loaded; audio plays either way.
    pub fn start(show_video: bool) -> CastResult<Self> {
        Self::start_with(show_video, None)
    }

    /// Same signature as the Windows player; the parent window handle does not
    /// apply on macOS (the renderer uses its own monitor-covering window).
    pub fn start_with(show_video: bool, _parent: Option<isize>) -> CastResult<Self> {
        let ui = Arc::new(create_ui(show_video)?);
        let (tx, rx) = channel();
        let state = Arc::new(Mutex::new(PlaybackState::default()));
        let thread_ui = Arc::clone(&ui);
        let thread_state = Arc::clone(&state);
        let thread = std::thread::Builder::new()
            .name("aircast-player".into())
            .spawn(move || player_thread(thread_ui, show_video, rx, thread_state))
            .map_err(|_| CastError::Io)?;
        Ok(Self {
            tx,
            state,
            thread: Some(thread),
        })
    }

    fn record(&self, volume: f64, muted: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.volume = volume;
        state.muted = muted;
    }

    fn send(&self, command: Command) -> CastResult<()> {
        self.tx
            .send(command)
            .map_err(|_| CastError::InvalidState("player thread is gone"))
    }
}

impl Transport for MediaEngineTransport {
    fn load(&self, uri: &str) -> CastResult<()> {
        self.send(Command::Load(uri.to_string()))
    }

    fn play(&self) -> CastResult<()> {
        self.send(Command::Play)
    }

    fn pause(&self) -> CastResult<()> {
        self.send(Command::Pause)
    }

    fn stop(&self) -> CastResult<()> {
        self.send(Command::Stop)
    }

    fn seek(&self, seconds: f64) -> CastResult<()> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(CastError::Unsupported("seek outside the timeline"));
        }
        self.send(Command::Seek(seconds))
    }

    fn set_volume(&self, volume: f64) -> CastResult<()> {
        if !volume.is_finite() {
            return Err(CastError::Unsupported("volume is not a number"));
        }
        let volume = volume.clamp(0.0, 1.0);
        self.record(volume, self.state().muted);
        self.send(Command::Volume(volume))
    }

    fn set_mute(&self, muted: bool) -> CastResult<()> {
        self.record(self.state().volume, muted);
        self.send(Command::Mute(muted))
    }

    fn state(&self) -> PlaybackState {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn present(&self, rect: Option<(i32, i32, i32, i32)>) -> CastResult<()> {
        self.send(Command::Present(rect))
    }

    fn bounds(&self, rect: (i32, i32, i32, i32)) -> CastResult<()> {
        self.send(Command::Bounds(rect))
    }

    fn hide_video(&self) -> CastResult<()> {
        self.send(Command::Hide)
    }
}

impl Drop for MediaEngineTransport {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

enum Intent {
    Idle,
    Loaded,
    Playing,
    Paused,
    Stopped,
}

unsafe fn replace_item(ui: &Ui, source: &str) -> Result<(), String> {
    let ns_uri = NSString::from_str(source);
    let url_cls = AnyClass::get(c"NSURL").ok_or("NSURL class unavailable")?;
    let url: *mut AnyObject = msg_send![url_cls, URLWithString: &*ns_uri];
    if url.is_null() {
        return Err("无效的媒体地址".into());
    }
    let item_cls = AnyClass::get(c"AVPlayerItem").ok_or("AVPlayerItem class unavailable")?;
    let item: *mut AnyObject = msg_send![item_cls, alloc];
    let item: *mut AnyObject = msg_send![item, initWithURL: url];
    if item.is_null() {
        return Err("无法创建播放项目".into());
    }
    let _: () = msg_send![ui.player, replaceCurrentItemWithPlayerItem: item];
    let _: () = msg_send![item, release];
    Ok(())
}

/// A default `seekToTime:` asks AVPlayer to pick any nearby keyframe; while a
/// video layer is attached and playback is paused, macOS can resolve that to
/// zero instead of the requested time. Asking for zero tolerance keeps seeks
/// exact and deterministic.
unsafe fn seek_player(player: *mut AnyObject, seconds: f64) {
    let player: &AVPlayer = &*(player as *const AVPlayer);
    let time = CMTime::with_seconds(seconds, 600);
    let zero = CMTime::with_seconds(0.0, 600);
    player.seekToTime_toleranceBefore_toleranceAfter(time, zero, zero);
}

fn player_thread(
    ui: Arc<Ui>,
    show_video: bool,
    rx: Receiver<Command>,
    shared: Arc<Mutex<PlaybackState>>,
) {
    let mut intent = Intent::Idle;
    let mut uri: Option<String> = None;
    let mut still: Option<String> = None;
    let mut bounds: Option<(i32, i32, i32, i32)> = None;
    let mut position = 0.0f64;
    let mut duration = 0.0f64;
    let mut volume = 0.5f64;
    let mut muted = false;
    let mut problem: Option<String> = None;
    let mut ended = false;
    let mut hidden_on_error = false;
    let mut quit = false;

    while !quit {
        let mut commands = Vec::new();
        match rx.recv_timeout(Duration::from_millis(POLL_MS)) {
            Ok(command) => {
                commands.push(command);
                while let Ok(command) = rx.try_recv() {
                    commands.push(command);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        if !commands.is_empty() {
            objc2::rc::autoreleasepool(|_| {
                for command in commands {
                    match command {
                        Command::Load(source) => {
                            problem = None;
                            ended = false;
                            hidden_on_error = false;
                            position = 0.0;
                            duration = 0.0;
                            if is_still_image(&source) {
                                unsafe {
                                    let _: () = msg_send![ui.player, pause];
                                    seek_player(ui.player, 0.0);
                                    let _: () = msg_send![
                                        ui.player,
                                        replaceCurrentItemWithPlayerItem: null_mut::<AnyObject>()
                                    ];
                                }
                                still = Some(source.clone());
                                uri = Some(source);
                                intent = Intent::Loaded;
                                hide_window(&ui);
                            } else {
                                match unsafe { replace_item(&ui, &source) } {
                                    Ok(()) => {
                                        still = None;
                                        unsafe {
                                            let _: () = msg_send![ui.player, setVolume: volume as f32];
                                            let _: () = msg_send![ui.player, setMuted: muted];
                                            let _: () = msg_send![ui.player, pause];
                                        }
                                        uri = Some(source);
                                        intent = Intent::Loaded;
                                        if show_video {
                                            apply_window(&ui, bounds, true);
                                        }
                                    }
                                    Err(error) => {
                                        still = None;
                                        problem = Some(error);
                                        uri = Some(source);
                                        intent = Intent::Idle;
                                        hide_window(&ui);
                                    }
                                }
                            }
                        }
                        Command::Play => {
                            ended = false;
                            if still.is_some() {
                                intent = Intent::Playing;
                            } else {
                                unsafe {
                                    if duration > 0.0 && position >= duration - 0.25 {
                                        seek_player(ui.player, 0.0);
                                        position = 0.0;
                                    }
                                    let _: () = msg_send![ui.player, play];
                                }
                                intent = Intent::Playing;
                                if show_video {
                                    apply_window(&ui, bounds, true);
                                }
                            }
                        }
                        Command::Pause => {
                            if still.is_none() {
                                unsafe {
                                    let _: () = msg_send![ui.player, pause];
                                }
                            }
                            intent = Intent::Paused;
                        }
                        Command::Stop => {
                            if still.is_none() {
                                unsafe {
                                    let _: () = msg_send![ui.player, pause];
                                    seek_player(ui.player, 0.0);
                                }
                            }
                            position = 0.0;
                            intent = Intent::Stopped;
                            ended = false;
                            hide_window(&ui);
                        }
                        Command::Seek(seconds) => {
                            if still.is_none() {
                                unsafe { seek_player(ui.player, seconds) };
                                position = seconds;
                                ended = false;
                                if show_video {
                                    apply_window(&ui, bounds, true);
                                }
                            }
                        }
                        Command::Volume(value) => {
                            volume = value;
                            unsafe {
                                let _: () = msg_send![ui.player, setVolume: value as f32];
                            }
                        }
                        Command::Mute(value) => {
                            muted = value;
                            unsafe {
                                let _: () = msg_send![ui.player, setMuted: value];
                            }
                        }
                        Command::Bounds(rect) => {
                            bounds = Some(rect);
                            let visible = show_video
                                && still.is_none()
                                && problem.is_none()
                                && !ended
                                && matches!(
                                    intent,
                                    Intent::Loaded | Intent::Playing | Intent::Paused
                                );
                            apply_window(&ui, bounds, visible);
                        }
                        Command::Present(_) => {}
                        Command::Hide => hide_window(&ui),
                        Command::Quit => {
                            quit = true;
                            break;
                        }
                    }
                }
            });
        }
        if quit {
            break;
        }

        let snapshot = objc2::rc::autoreleasepool(|_| unsafe {
            let player = ui.player;
            let phase;
            if still.is_some() {
                phase = match intent {
                    Intent::Idle => Phase::Idle,
                    Intent::Loaded | Intent::Stopped => Phase::Stopped,
                    Intent::Playing => Phase::Playing,
                    Intent::Paused => Phase::Paused,
                };
            } else {
                let item: *mut AnyObject = msg_send![player, currentItem];
                let mut item_status = 0isize;
                if !item.is_null() {
                    item_status = msg_send![item, status];
                    if item_status == 2 && problem.is_none() {
                        let error: *mut AnyObject = msg_send![item, error];
                        let detail = if error.is_null() {
                            String::new()
                        } else {
                            let description: *mut AnyObject =
                                msg_send![error, localizedDescription];
                            if description.is_null() {
                                String::new()
                            } else {
                                format!("{}", &*(description as *const NSString))
                            }
                        };
                        problem = Some(if detail.is_empty() {
                            "AVPlayer 无法播放该媒体".to_string()
                        } else {
                            format!("AVPlayer：{detail}")
                        });
                    }
                    let item_duration: CMTime = msg_send![item, duration];
                    let seconds = item_duration.seconds();
                    if seconds.is_finite() && seconds >= 0.0 {
                        duration = seconds;
                    }
                }
                let current: CMTime = msg_send![player, currentTime];
                let seconds = current.seconds();
                if seconds.is_finite() && seconds >= 0.0 {
                    position = seconds;
                }
                let time_control: isize = msg_send![player, timeControlStatus];
                let rate: f32 = msg_send![player, rate];
                let reached_end = matches!(intent, Intent::Playing)
                    && duration > 0.0
                    && position >= duration - 0.25
                    && time_control == 0
                    && rate == 0.0;

                phase = if problem.is_some() {
                    Phase::Error
                } else if reached_end {
                    Phase::Ended
                } else {
                    match intent {
                        Intent::Idle => Phase::Idle,
                        Intent::Loaded | Intent::Stopped => Phase::Stopped,
                        Intent::Playing => {
                            if item.is_null() || item_status == 0 || time_control == 1 {
                                Phase::Loading
                            } else if item_status == 1 && (time_control == 2 || rate > 0.0) {
                                Phase::Playing
                            } else {
                                Phase::Loading
                            }
                        }
                        Intent::Paused => {
                            if item_status == 1 {
                                Phase::Paused
                            } else {
                                Phase::Loading
                            }
                        }
                    }
                };
            }
            if phase == Phase::Ended && !ended {
                ended = true;
                hide_window(&ui);
            }
            if phase == Phase::Error && !hidden_on_error {
                hidden_on_error = true;
                hide_window(&ui);
            }
            PlaybackState {
                phase,
                uri: uri.clone(),
                position,
                duration,
                volume,
                muted,
                error: problem.clone(),
            }
        });
        *shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot;
    }

    unsafe {
        let _: () = msg_send![ui.player, pause];
        if ui.window.is_null() {
            let _: () =
                msg_send![ui.player, replaceCurrentItemWithPlayerItem: null_mut::<AnyObject>()];
            let _: () = msg_send![ui.player, release];
        } else {
            let ui = Arc::clone(&ui);
            dispatch_async_main(move || {
                destroy_ui_on_main(&ui);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_player_starts_idle_and_stops_cleanly() {
        let transport = MediaEngineTransport::start(false).expect("AVPlayer");
        assert_eq!(transport.state().phase, Phase::Idle);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(transport.state().phase, Phase::Idle);
        assert!(transport.state().uri.is_none());
        drop(transport);
    }

    #[test]
    fn seek_rejects_values_outside_the_timeline() {
        let transport = MediaEngineTransport::start(false).expect("AVPlayer");
        assert!(transport.seek(-1.0).is_err());
        assert!(transport.seek(f64::NAN).is_err());
    }
}
