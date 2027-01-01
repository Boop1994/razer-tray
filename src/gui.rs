//! WebView2 settings GUI (v1.5.0+): the full settings surface of the tray
//! menu rendered as a local HTML page inside an embedded Edge WebView2
//! control (wry + tao), so the dark theme is real CSS and every control
//! looks native-dark without owner-drawing.
//!
//! The tray itself stays fully native (tray-icon + muda). This module owns a
//! window + message pump on its own thread; HTML posts commands through
//! wry's IPC channel which are forwarded to the tray's string command
//! channel (the same ids the right-click menu uses), and the tray publishes
//! a versioned [`Snapshot`] that is pushed into the page as JSON.
//!
//! Threading note: the mouse-remap low-level hook lives on its own dedicated
//! blocking-pump thread (remap::install) — sharing this GUI thread's pump
//! would add latency to every mouse event at high polling rates.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, DispatchMessageW, GetSystemMetrics, GWLP_WNDPROC, IsWindow,
    MSG, PeekMessageW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TranslateMessage,
    WNDPROC, SW_HIDE, SW_RESTORE, SW_SHOW, WM_CLOSE, WM_QUIT,
};

use crate::audio;
use crate::equalizer;
use crate::remap;
use crate::tray::{self, AppState, ID_RGB, RGB_MODES};

/// The whole UI: one embedded HTML page (styles + script included).
const HTML: &str = include_str!("gui.html");

/// (hwnd, original wndproc) pairs for the subclassed GUI windows.
static WIN_SUBS: Mutex<Vec<(isize, isize)>> = Mutex::new(Vec::new());

/// X button: tao's window proc ignores WM_CLOSE when no event loop is
/// running, so intercept it here and hide the window instead — the tray
/// keeps running and the next tray left-click shows it again.
unsafe extern "system" fn win_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_CLOSE {
        ShowWindow(hwnd, SW_HIDE);
        return 0;
    }
    let orig = WIN_SUBS
        .lock()
        .unwrap()
        .iter()
        .find(|(h, _)| *h == hwnd as isize)
        .map(|(_, o)| *o)
        .unwrap_or(0);
    if orig == 0 {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let proc: WNDPROC = std::mem::transmute(orig);
    CallWindowProcW(proc, hwnd, msg, wp, lp)
}

/// What the GUI shows; the tray thread publishes a fresh copy (version++)
/// after every action and battery tick.
#[derive(Clone, serde::Serialize)]
pub struct Snapshot {
    pub version: u64,
    pub device: String,
    pub battery: String,
    pub status: String,
    pub dpi: Option<u32>,
    pub dpi_max: u32,
    pub poll: Option<u32>,
    pub poll_rates: Vec<u32>,
    pub snap: bool,
    pub keep: bool,
    pub startup: bool,
    pub rgb_mode: String,
    pub rgb_color: String,
    pub brightness: u8,
    pub eq: String,
    pub eq_ready: bool,
    /// (id, label) pairs for the equalizer dropdown.
    pub eq_presets: Vec<(String, String)>,
    pub back: String,
    pub forward: String,
    pub dark: bool,
    /// Connected mouse / keyboard names for the "Detected devices" panel.
    pub mouse_name: String,
    pub kb_name: String,
    /// Friendly name of the Windows default output device (Speakers card).
    pub spk_name: String,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            version: 0,
            device: String::new(),
            battery: String::new(),
            status: String::new(),
            dpi: None,
            dpi_max: 30_000,
            poll: None,
            poll_rates: Vec::new(),
            snap: false,
            keep: false,
            startup: false,
            rgb_mode: "rgb-wave".into(),
            rgb_color: "#00FF66".into(),
            brightness: 80,
            eq: "flat".into(),
            eq_ready: false,
            eq_presets: Vec::new(),
            back: "none".into(),
            forward: "none".into(),
            dark: false,
            mouse_name: String::new(),
            kb_name: String::new(),
            spk_name: String::new(),
        }
    }
}

static SNAP: Mutex<Option<Snapshot>> = Mutex::new(None);
static GUI_HWND: AtomicIsize = AtomicIsize::new(0);

// -- GUI -> tray command channel ----------------------------------------------

static TX: OnceLock<mpsc::Sender<String>> = OnceLock::new();
static RX: OnceLock<Mutex<mpsc::Receiver<String>>> = OnceLock::new();

/// Called once from the tray's main thread before the GUI spawns.
pub fn init_channel() {
    let (tx, rx) = mpsc::channel();
    let _ = TX.set(tx);
    let _ = RX.set(Mutex::new(rx));
}

fn send_cmd(s: String) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(s);
    }
}

/// Drain pending GUI commands (called from the tray's main loop).
pub fn take_commands() -> Vec<String> {
    let mut out = Vec::new();
    if let Some(rx) = RX.get() {
        if let Ok(mut rx) = rx.lock() {
            while let Ok(c) = rx.try_recv() {
                out.push(c);
            }
        }
    }
    out
}

// -- tray -> GUI snapshot ------------------------------------------------------

/// Publish the current tray state so the GUI pushes it into the page.
pub fn publish(state: &AppState) {
    let mut guard = SNAP.lock().unwrap();
    let s = guard.get_or_insert_with(Snapshot::default);
    s.version += 1;
    s.device = if state.device_name == "no device" {
        "Device: NONE CONNECTED".into()
    } else {
        format!("Device: {}", state.device_name)
    };
    s.battery = tray::battery_label(state);
    s.status = state.status.clone();
    s.dpi = state.active_dpi;
    s.dpi_max = state.dpi_caps.map_or(30_000, |c| c.max_dpi);
    s.poll = state.active_poll;
    s.poll_rates = match &state.poll_caps {
        Some(c) if !c.polling.is_empty() => c.polling.to_vec(),
        _ => tray::POLL_RATES.to_vec(),
    };
    s.snap = state.snap_tap;
    let (mn, kn) = state.bus.names_by_kind();
    s.mouse_name = mn.map(|n| n.strip_prefix("Razer ").unwrap_or(&n).to_string()).unwrap_or_default();
    s.kb_name = kn.map(|n| n.strip_prefix("Razer ").unwrap_or(&n).to_string()).unwrap_or_default();
    // Cached ~10 s inside audio.rs, so this is cheap on the 100 ms loop.
    s.spk_name = audio::default_output_name().unwrap_or_default();
    s.keep = state.keep_awake;
    s.startup = state.startup;
    let mode = state.active_rgb.unwrap_or(state.cfg.rgb_mode);
    s.rgb_mode = ID_RGB[RGB_MODES.iter().position(|m| *m == mode).unwrap_or(0)].to_string();
    s.rgb_color = state.cfg.rgb_color.clone();
    s.brightness = state.cfg.rgb_brightness;
    s.eq = state.active_eq.clone();
    s.eq_ready = state.eq_ready;
    s.eq_presets = equalizer::PRESETS
        .iter()
        .map(|p| (p.id.to_string(), p.label.to_string()))
        .collect();
    s.back = state.cfg.mouse_back_action.clone();
    s.forward = state.cfg.mouse_forward_action.clone();
    s.dark = state.cfg.dark_mode;

    // Hidden dev aid: RT_GUI_LOG=1 appends every published status to a temp
    // file so command paths can be verified headlessly.
    if std::env::var_os("RT_GUI_LOG").is_some() {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(std::env::temp_dir().join("rt-gui-status.log"))
        {
            let _ = writeln!(f, "{} | spk={}", s.status, s.spk_name);
        }
    }
}

/// Whether the GUI window exists right now.
pub fn is_open() -> bool {
    let hwnd = GUI_HWND.load(Ordering::Relaxed) as HWND;
    !hwnd.is_null() && unsafe { IsWindow(hwnd) != 0 }
}

/// Ask the GUI window to show itself (tray left-click).
pub fn request_show() {
    let hwnd = GUI_HWND.load(Ordering::Relaxed) as HWND;
    if !hwnd.is_null() {
        unsafe {
            // SW_RESTORE, not SW_SHOW: tao's window rejects SW_SHOW after it
            // was hidden cross-thread, but SW_RESTORE always re-displays it.
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
}

// -- GUI thread -----------------------------------------------------------------

/// A command posted from the page's IPC channel.
fn handle_ipc(cmd: &str) {
    if cmd == "close" {
        // "Close" hides the window; the tray keeps running (same as before).
        let hwnd = GUI_HWND.load(Ordering::Relaxed) as HWND;
        if !hwnd.is_null() {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        return;
    }
    send_cmd(cmd.to_string());
}

fn build_window(event_loop: &tao::event_loop::EventLoop<()>) -> Option<tao::window::Window> {
    use tao::dpi::{LogicalPosition, LogicalSize};
    use tao::platform::windows::WindowExtWindows;
    let sw = unsafe { GetSystemMetrics(0) } as f64;
    let sh = unsafe { GetSystemMetrics(1) } as f64;
    let (w, h) = (780.0f64, 500.0f64);
    let window = tao::window::WindowBuilder::new()
        .with_title("Snake")
        .with_inner_size(LogicalSize::new(w, h))
        .with_position(LogicalPosition::new((sw - w) / 2.0, (sh - h) / 2.0))
        .with_resizable(false)
        .build(event_loop)
        .ok()?;

    // Title-bar + taskbar icon: the snake icon embedded in the exe (same one
    // the tray uses), applied straight to the window handle.
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        LoadImageW, SendMessageW, IMAGE_ICON, LR_SHARED,
    };
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    unsafe {
        let icon = LoadImageW(
            GetModuleHandleW(std::ptr::null()),
            1 as *const u16,
            IMAGE_ICON,
            0,
            0,
            LR_SHARED,
        );
        if !icon.is_null() {
            let hwnd = window.hwnd() as HWND;
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL, icon as isize);
            SendMessageW(hwnd, WM_SETICON, ICON_BIG, icon as isize);
        }
    }

    // Make the X button hide the window (see win_proc).
    unsafe {
        let hwnd = window.hwnd() as HWND;
        let orig = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, win_proc as isize);
        if orig != 0 {
            WIN_SUBS.lock().unwrap().push((hwnd as isize, orig));
        }
    }
    Some(window)
}

pub fn spawn() {
    let _ = std::thread::Builder::new()
        .name("snake-gui".to_string())
        .spawn(|| {
            use tao::platform::windows::{EventLoopBuilderExtWindows, WindowExtWindows};

            // Side-button remap hook: installed once by main() so it also runs
            // in tray-only mode; nothing to do here.

            // tao refuses event loops outside the main thread by default; this
            // GUI deliberately runs on its own thread (the tray owns the main
            // one), hence the explicit opt-in.
            let mut builder = tao::event_loop::EventLoopBuilder::new();
            builder.with_any_thread(true);
            let event_loop = builder.build();

            // Outer loop: if the user closes the window with the X, rebuild it
            // on the next tray left-click instead of losing the GUI forever.
            loop {
                let Some(window) = build_window(&event_loop) else { return };
                let hwnd = window.hwnd() as HWND;
                GUI_HWND.store(hwnd as isize, Ordering::Relaxed);

                let webview = match wry::WebViewBuilder::new()
                    .with_html(HTML)
                    .with_ipc_handler(|req| handle_ipc(req.body()))
                    .build(&window)
                {
                    Ok(w) => w,
                    Err(e) => {
                        // No WebView2 runtime (pre-Win11 machine without it):
                        // keep the tray running, log, and give up on the GUI.
                        eprintln!("webview unavailable: {e}");
                        GUI_HWND.store(0, Ordering::Relaxed);
                        return;
                    }
                };

                // Pump this window's messages and push snapshot updates.
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                let mut last_ver: u64 = 0;
                let mut tick: u32 = 0;
                loop {
                    while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, 1) } != 0 {
                        if msg.message == WM_QUIT {
                            return;
                        }
                        unsafe {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }

                    // Push the snapshot into the page when the tray published
                    // a new version (retried until the page accepts it).
                    tick = tick.wrapping_add(1);
                    if tick % 10 == 0 {
                        let snap = SNAP.lock().unwrap().clone();
                        if let Some(s) = snap {
                            if s.version != last_ver {
                                if let Ok(json) = serde_json::to_string(&s) {
                                    if webview
                                        .evaluate_script(&format!("applySnapshot({json})"))
                                        .is_ok()
                                    {
                                        last_ver = s.version;
                                    }
                                }
                            }
                        }
                    }

                    // Window destroyed via the X? Rebuild on next request.
                    if unsafe { IsWindow(hwnd) } == 0 {
                        GUI_HWND.store(0, Ordering::Relaxed);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
}