//! Native Win32 GUI window (v1.4.0+): the full settings surface of the tray
//! menu in one window — DPI + brightness sliders, polling-rate / lighting /
//! EQ dropdowns, mouse side-button remap, keyboard Snap Tap, and the general
//! tray actions. Opened by left-clicking the tray icon; the right-click
//! quick menu keeps working exactly as before.
//!
//! Plain Win32 controls (trackbar / combobox / checkbox / button) with the
//! Common-Controls-v6 manifest for the modern look — no WebView, no extra
//! crate, matching the app's zero-bloat rule.
//!
//! Threading: this module runs on its own thread with its own message loop
//! (the mouse-remap low-level hook also lives there — hooks need a pump).
//! The tray's main thread owns the device/config state; the two communicate
//! through a string command channel (GUI -> tray, re-using the ids the menu
//! uses) and a versioned [`Snapshot`] (tray -> GUI).

use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, DT_CENTER,
    DT_SINGLELINE, DT_VCENTER, EndPaint, FillRect, FrameRect, GetStockObject, PAINTSTRUCT,
    Polygon, SelectObject, SetBkColor, SetBkMode, SetTextColor, WHITE_BRUSH,
};
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, SetWindowTheme, DRAWITEMSTRUCT, INITCOMMONCONTROLSEX, ICC_BAR_CLASSES,
    ICC_STANDARD_CLASSES, ICC_USEREX_CLASSES, TBM_SETRANGE, TBM_SETPOS,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, BM_GETCHECK, BM_SETCHECK, CallWindowProcW, CB_ADDSTRING,
    CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CreateWindowExW, DefWindowProcW,
    DispatchMessageW, EnumChildWindows, GWLP_WNDPROC, GetClientRect, GetSystemMetrics,
    GetWindowTextW, IDC_ARROW, IMAGE_ICON, LR_SHARED, LoadCursorW, LoadImageW, PeekMessageW,
    PostMessageW, RegisterClassExW, SendMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW,
    SetWindowTextW, ShowWindow, SW_HIDE, SW_SHOW, TranslateMessage, WNDCLASSEXW, WS_CAPTION,
    WS_CHILD, WS_EX_WINDOWEDGE, WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLORSTATIC, WM_DRAWITEM, WM_ERASEBKGND, WM_HSCROLL, WM_PAINT, WM_QUIT, WM_TIMER,
};

use crate::equalizer;
use crate::remap;
use crate::tray::{self, AppState, ID_RGB, RGB_MODES};

const WM_APP_SHOW: u32 = 0x8001;

// Control ids (also the Win32 control identifiers passed at creation).
const ID_STATUS: i32 = 1001;
const ID_STATUS2: i32 = 1002;
const ID_DPI_TB: i32 = 1003;
const ID_DPI_LBL: i32 = 1004;
const ID_POLL_CB: i32 = 1005;
const ID_BACK_CB: i32 = 1006;
const ID_FWD_CB: i32 = 1007;
const ID_SNAP_CK: i32 = 1008;
const ID_RGB_CB: i32 = 1009;
const ID_COLOR_BTN: i32 = 1011;
const ID_BRIGHT_TB: i32 = 1012;
const ID_BRIGHT_LBL: i32 = 1013;
const ID_KEEP_CK: i32 = 1014;
const ID_EQ_CB: i32 = 1015;
const ID_STARTUP_CK: i32 = 1017;
const ID_REFRESH_BTN: i32 = 1018;
const ID_REAPPLY_BTN: i32 = 1019;
const ID_EXIT_BTN: i32 = 1020;
const ID_DARK_CK: i32 = 1021;
const ID_TIMER: usize = 7;

/// Windows-dark-grey background for the theme (32,32,32).
const DARK_BG: u32 = 32 | (32 << 8) | (32 << 16);
const LIGHT_TEXT: u32 = 230 | (230 << 8) | (230 << 16);
/// WM_CTLCOLORLISTBOX (0x13D) — the dropdown list reports its colours here.
const WM_CTLCOLORLISTBOX: u32 = 317;
const BS_OWNERDRAW: u32 = 0x00000300;
const ODS_SELECTED: u32 = 0x0001;
const ODS_DISABLED: u32 = 0x0002;

fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}

/// (bg, border, text, disabled-text, box-bg) for the owner-drawn controls,
/// dark or light per the active theme.
unsafe fn skin(dark: bool) -> (u32, u32, u32, u32, u32) {
    if dark {
        (rgb(45, 45, 45), rgb(90, 90, 90), LIGHT_TEXT, rgb(120, 120, 120), rgb(45, 45, 45))
    } else {
        (rgb(240, 240, 240), rgb(122, 122, 122), rgb(0, 0, 0), rgb(120, 120, 120), rgb(255, 255, 255))
    }
}

const CLIENT_W: i32 = 660;
const CLIENT_H: i32 = 380;
const WM_SETFONT: u32 = 0x30;
/// WM_HSCROLL notify code for "user released the thumb" (winuser.h: 8).
const SB_ENDSCROLL: u32 = 8;

/// What the GUI shows; the tray thread publishes a fresh copy (version++)
/// after every action and battery tick.
#[derive(Clone)]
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
    pub back: String,
    pub forward: String,
    pub dark: bool,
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
            rgb_mode: "rgb-static".into(),
            rgb_color: "#00FF66".into(),
            brightness: 80,
            eq: "flat".into(),
            eq_ready: false,
            back: "none".into(),
            forward: "none".into(),
            dark: false,
        }
    }
}

static SNAP: Mutex<Option<Snapshot>> = Mutex::new(None);
static LAST_VER: AtomicU64 = AtomicU64::new(0);
/// Last theme the window was painted with (-1 = not applied yet).
static LAST_DARK: AtomicIsize = AtomicIsize::new(-1);
/// Lazily created solid brush for the dark background.
static DARK_BRUSH: AtomicIsize = AtomicIsize::new(0);
static LAST_POLL: Mutex<String> = Mutex::new(String::new());
static GUI_HWND: AtomicIsize = AtomicIsize::new(0);

/// Child-window handles the WndProc needs. Heap-allocated, one per process.
struct Ctl {
    font: isize,
    dpi_pos: std::cell::Cell<u32>,
    dpi_max: std::cell::Cell<u32>,
    bright_pos: std::cell::Cell<u32>,
    status: HWND,
    status2: HWND,
    dpi_tb: HWND,
    dpi_lbl: HWND,
    poll_cb: HWND,
    back_cb: HWND,
    fwd_cb: HWND,
    snap_ck: HWND,
    rgb_cb: HWND,
    color_btn: HWND,
    bright_tb: HWND,
    bright_lbl: HWND,
    keep_ck: HWND,
    eq_cb: HWND,
    startup_ck: HWND,
    dark_ck: HWND,
}
static GUI_CTL: AtomicIsize = AtomicIsize::new(0);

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

/// Publish the current tray state so the GUI refreshes on its next poll.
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
    s.keep = state.keep_awake;
    s.startup = state.startup;
    let mode = state.active_rgb.unwrap_or(state.cfg.rgb_mode);
    s.rgb_mode = ID_RGB[RGB_MODES.iter().position(|m| *m == mode).unwrap_or(0)].to_string();
    s.rgb_color = state.cfg.rgb_color.clone();
    s.brightness = state.cfg.rgb_brightness;
    s.eq = state.active_eq.clone();
    s.eq_ready = state.eq_ready;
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
            let _ = writeln!(f, "{}", s.status);
        }
    }
}

/// Whether the GUI thread has created its window yet.
pub fn is_open() -> bool {
    GUI_HWND.load(Ordering::Relaxed) != 0
}

/// Ask the GUI window to show itself (tray left-click).
pub fn request_show() {
    let hwnd = GUI_HWND.load(Ordering::Relaxed) as HWND;
    if !hwnd.is_null() {
        unsafe { PostMessageW(hwnd, WM_APP_SHOW, 0, 0) };
    }
}

// -- helpers --------------------------------------------------------------------

unsafe fn wtext(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn set_text(h: HWND, s: &str) {
    let t = wtext(s);
    SetWindowTextW(h, t.as_ptr());
}

unsafe fn check(h: HWND, on: bool) {
    SendMessageW(h, BM_SETCHECK, if on { 1 } else { 0 } as usize, 0);
}

/// Create a child control. `id` is the Win32 control identifier delivered
/// back in WM_COMMAND (0 = no notifications).
unsafe fn mk(
    parent: HWND,
    cls: &[u16],
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    font: isize,
    id: i32,
) -> HWND {
    // Keep the owned UTF-16 buffer alive for the whole call (a bare
    // `wtext(text).as_ptr()` would dangle the moment the temporary drops).
    let owned = wtext(text);
    let tw = if text.is_empty() {
        std::ptr::null()
    } else {
        owned.as_ptr()
    };
    let h = CreateWindowExW(
        0,
        cls.as_ptr(),
        tw,
        style | WS_VISIBLE | WS_CHILD,
        x,
        y,
        w,
        h,
        parent,
        id as HWND,
        GetModuleHandleW(std::ptr::null()),
        std::ptr::null_mut(),
    );
    if font != 0 {
        SendMessageW(h, WM_SETFONT, font as usize, 1);
    }
    h
}

const RGB_LABELS: [&str; 9] = [
    "Static", "Breathing", "Spectrum Cycle", "Wave", "Reactive", "Ripple", "Starlight",
    "Fire", "Off",
];

/// Push the current snapshot into the controls (no-op when unchanged).
unsafe fn refresh() {
    let ctl_ptr = GUI_CTL.load(Ordering::Relaxed) as *const Ctl;
    if ctl_ptr.is_null() {
        return;
    }
    let snap = match SNAP.lock().unwrap().clone() {
        Some(s) => s,
        None => return,
    };
    if snap.version == LAST_VER.load(Ordering::Relaxed) {
        return;
    }
    LAST_VER.store(snap.version, Ordering::Relaxed);
    let c = &*ctl_ptr;

    set_text(c.status, &format!("{}    {}", snap.device, snap.battery));
    set_text(c.status2, &snap.status);

    // DPI slider: range follows the sensor ceiling, thumb follows the value.
    let pos = snap.dpi.unwrap_or(50).min(snap.dpi_max);
    SendMessageW(
        c.dpi_tb,
        TBM_SETRANGE,
        0,
        (50isize | ((snap.dpi_max as isize) << 16)) as LPARAM,
    );
    SendMessageW(c.dpi_tb, TBM_SETPOS, 1, pos as isize);
    c.dpi_pos.set(pos);
    c.dpi_max.set(snap.dpi_max);
    set_text(c.dpi_lbl, &format!("{}", pos));

    // Polling combo: rebuild only when the supported list changed.
    let sig = snap
        .poll_rates
        .iter()
        .map(|r| r.to_string())
        .collect::<Vec<_>>()
        .join(",");
    {
        let mut last = LAST_POLL.lock().unwrap();
        if *last != sig {
            *last = sig;
            SendMessageW(c.poll_cb, CB_RESETCONTENT, 0, 0);
            for r in &snap.poll_rates {
                let t = wtext(&format!("{}", r));
                SendMessageW(c.poll_cb, CB_ADDSTRING, 0, t.as_ptr() as isize);
            }
        }
    }
    let sel = snap
        .poll
        .and_then(|p| snap.poll_rates.iter().position(|r| *r == p))
        .map_or(-1i32, |i| i as i32);
    SendMessageW(c.poll_cb, CB_SETCURSEL, sel as usize, 0);

    // Dropdown selections.
    if let Some(i) = ID_RGB.iter().position(|s| *s == snap.rgb_mode) {
        SendMessageW(c.rgb_cb, CB_SETCURSEL, i as usize, 0);
    }
    if let Some(i) = equalizer::PRESETS.iter().position(|p| p.id == snap.eq) {
        SendMessageW(c.eq_cb, CB_SETCURSEL, i as usize, 0);
        EnableWindow(c.eq_cb, snap.eq_ready as i32);
    }
    if let Some(i) = remap::ACTIONS.iter().position(|(a, _)| *a == snap.back) {
        SendMessageW(c.back_cb, CB_SETCURSEL, i as usize, 0);
    }
    if let Some(i) = remap::ACTIONS.iter().position(|(a, _)| *a == snap.forward) {
        SendMessageW(c.fwd_cb, CB_SETCURSEL, i as usize, 0);
    }

    check(c.snap_ck, snap.snap);
    check(c.keep_ck, snap.keep);
    check(c.startup_ck, snap.startup);
    check(c.dark_ck, snap.dark);

    // Apply the theme only when it actually changed (first refresh paints
    // whatever the config says).
    if LAST_DARK.load(Ordering::Relaxed) != snap.dark as isize {
        let h = GUI_HWND.load(Ordering::Relaxed) as HWND;
        if !h.is_null() {
            apply_theme(h, snap.dark);
        }
    }

    SendMessageW(c.bright_tb, TBM_SETPOS, 1, snap.brightness as isize);
    c.bright_pos.set(snap.brightness as u32);
    set_text(c.bright_lbl, &format!("{}%", snap.brightness));
}

unsafe fn init_controls(hwnd: HWND, font: isize) -> Box<Ctl> {
    let cls_static = wtext("STATIC");
    let cls_button = wtext("BUTTON");
    let cls_combo = wtext("COMBOBOX");
    let cls_tb = wtext("msctls_trackbar32");
    let group = 0x7u32; // BS_GROUPBOX
    let checkbox = 0x3u32 | BS_OWNERDRAW; // BS_AUTOCHECKBOX, drawn by us
    let pushbtn = BS_OWNERDRAW; // drawn by us
    let drop = 0x3u32; // CBS_DROPDOWNLIST

    let status = mk(hwnd, &cls_static, "", 0, 12, 8, 636, 20, font, ID_STATUS);
    let status2 = mk(hwnd, &cls_static, "", 0, 12, 30, 636, 18, font, ID_STATUS2);
    mk(hwnd, &cls_button, "Mouse", group, 12, 54, 316, 180, font, 0);
    mk(hwnd, &cls_static, "DPI", 0, 24, 80, 40, 20, font, 0);
    let dpi_tb = mk(hwnd, &cls_tb, "", 1, 66, 78, 200, 24, font, ID_DPI_TB);
    let dpi_val = mk(hwnd, &cls_static, "", 0, 270, 80, 46, 20, font, ID_DPI_LBL);
    mk(hwnd, &cls_static, "Polling", 0, 24, 110, 50, 20, font, 0);
    let poll_cb = mk(hwnd, &cls_combo, "", drop, 76, 106, 110, 300, font, ID_POLL_CB);
    mk(hwnd, &cls_static, "Back", 0, 24, 140, 60, 20, font, 0);
    let back_cb = mk(hwnd, &cls_combo, "", drop, 86, 136, 190, 300, font, ID_BACK_CB);
    mk(hwnd, &cls_static, "Forward", 0, 24, 170, 60, 20, font, 0);
    let fwd_cb = mk(hwnd, &cls_combo, "", drop, 86, 166, 190, 300, font, ID_FWD_CB);

    mk(hwnd, &cls_button, "Keyboard", group, 336, 54, 312, 180, font, 0);
    let snap_ck = mk(
        hwnd,
        &cls_button,
        "Snap Tap — A/D last-input-wins",
        checkbox,
        348,
        80,
        290,
        20,
        font,
        ID_SNAP_CK,
    );
    mk(hwnd, &cls_static, "Lighting", 0, 348, 110, 60, 20, font, 0);
    let rgb_cb = mk(hwnd, &cls_combo, "", drop, 410, 106, 140, 300, font, ID_RGB_CB);
    let color_btn = mk(hwnd, &cls_button, "Colour…", pushbtn, 556, 106, 80, 24, font, ID_COLOR_BTN);
    mk(hwnd, &cls_static, "Brightness", 0, 348, 140, 70, 20, font, 0);
    let bright_tb = mk(hwnd, &cls_tb, "", 1, 420, 138, 180, 24, font, ID_BRIGHT_TB);
    let bright_lbl = mk(hwnd, &cls_static, "", 0, 604, 140, 36, 20, font, ID_BRIGHT_LBL);
    SendMessageW(bright_tb, TBM_SETRANGE, 0, (0isize | (100isize << 16)) as LPARAM);

    mk(hwnd, &cls_button, "Speakers", group, 12, 244, 316, 120, font, 0);
    let keep_ck = mk(
        hwnd,
        &cls_button,
        "Keep speakers awake",
        checkbox,
        24,
        268,
        290,
        20,
        font,
        ID_KEEP_CK,
    );
    mk(hwnd, &cls_static, "Equalizer", 0, 24, 298, 70, 20, font, 0);
    let eq_cb = mk(hwnd, &cls_combo, "", drop, 96, 294, 150, 300, font, ID_EQ_CB);

    mk(hwnd, &cls_button, "General", group, 336, 244, 312, 120, font, 0);
    let startup_ck = mk(
        hwnd,
        &cls_button,
        "Start with Windows",
        checkbox,
        348,
        268,
        200,
        20,
        font,
        ID_STARTUP_CK,
    );
    let dark_ck = mk(hwnd, &cls_button, "Dark mode", checkbox, 552, 268, 96, 20, font, ID_DARK_CK);
    let refresh_btn = mk(hwnd, &cls_button, "Refresh device", pushbtn, 348, 298, 140, 26, font, ID_REFRESH_BTN);
    let reapply_btn = mk(hwnd, &cls_button, "Re-apply settings", pushbtn, 496, 298, 140, 26, font, ID_REAPPLY_BTN);
    let _exit_btn = mk(hwnd, &cls_button, "Close", pushbtn, 560, 330, 88, 26, font, ID_EXIT_BTN);

    // Combos: subclassed so their selection area follows the dark theme.
    subclass_combo(poll_cb);
    subclass_combo(back_cb);
    subclass_combo(fwd_cb);
    subclass_combo(rgb_cb);
    subclass_combo(eq_cb);
    // Trackbars: stock paint leaves white tick stripes in dark mode; draw
    // them by hand (groove + thumb, no ticks).
    subclass_tb(dpi_tb);
    subclass_tb(bright_tb);

    // Dropdowns whose content never changes.
    for l in RGB_LABELS {
        let t = wtext(l);
        SendMessageW(rgb_cb, CB_ADDSTRING, 0, t.as_ptr() as isize);
    }
    for p in equalizer::PRESETS {
        let t = wtext(&p.label);
        SendMessageW(eq_cb, CB_ADDSTRING, 0, t.as_ptr() as isize);
    }
    for (_, l) in remap::ACTIONS.iter() {
        let t = wtext(l);
        SendMessageW(back_cb, CB_ADDSTRING, 0, t.as_ptr() as isize);
        SendMessageW(fwd_cb, CB_ADDSTRING, 0, t.as_ptr() as isize);
    }

    Box::new(Ctl {
        font,
        dpi_pos: std::cell::Cell::new(50),
        dpi_max: std::cell::Cell::new(30_000),
        bright_pos: std::cell::Cell::new(80),
        status,
        status2,
        dpi_tb,
        dpi_lbl: dpi_val,
        poll_cb,
        back_cb,
        fwd_cb,
        snap_ck,
        rgb_cb,
        color_btn,
        bright_tb,
        bright_lbl,
        keep_ck,
        eq_cb,
        startup_ck,
        dark_ck,
    })
}

// -- window procedure -----------------------------------------------------------

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => {
            // Hide, don't destroy: reopening is instant and the remap hook
            // (same thread) must stay alive.
            ShowWindow(hwnd, SW_HIDE);
            return 0;
        }
        WM_APP_SHOW => {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            refresh();
            return 0;
        }
        WM_TIMER => {
            refresh();
            return 0;
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as i32;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            if code == 1 {
                // CBN_SELCHANGE
                let snap = SNAP.lock().unwrap().clone().unwrap_or_default();
                let sel = SendMessageW(lparam as HWND, CB_GETCURSEL, 0, 0) as i32;
                match id {
                    ID_POLL_CB => {
                        if sel >= 0 && (sel as usize) < snap.poll_rates.len() {
                            send_cmd(format!("poll-{}", snap.poll_rates[sel as usize]));
                        }
                    }
                    ID_RGB_CB => {
                        if sel >= 0 {
                            send_cmd(ID_RGB[sel as usize].to_string());
                        }
                    }
                    ID_EQ_CB => {
                        if sel >= 0 && (sel as usize) < equalizer::PRESETS.len() {
                            send_cmd(format!("eq-{}", equalizer::PRESETS[sel as usize].id));
                        }
                    }
                    ID_BACK_CB => {
                        if sel >= 0 && (sel as usize) < remap::ACTIONS.len() {
                            send_cmd(format!("remap-back-{}", remap::ACTIONS[sel as usize].0));
                        }
                    }
                    ID_FWD_CB => {
                        if sel >= 0 && (sel as usize) < remap::ACTIONS.len() {
                            send_cmd(format!("remap-fwd-{}", remap::ACTIONS[sel as usize].0));
                        }
                    }
                    _ => {}
                }
            } else {
                match id {
                    ID_SNAP_CK => send_cmd("snap-tap".into()),
                    ID_KEEP_CK => send_cmd("keepalive".into()),
                    ID_STARTUP_CK => send_cmd("startup".into()),
                    ID_DARK_CK => {
                        // Apply immediately for snappiness; the tray persists.
                        let on = SendMessageW(lparam as HWND, BM_GETCHECK, 0, 0) != 0;
                        apply_theme(hwnd, on);
                        send_cmd(if on { "dark-on".into() } else { "dark-off".into() });
                    }
                    ID_REFRESH_BTN => send_cmd("refresh".into()),
                    ID_REAPPLY_BTN => send_cmd("reapply".into()),
                    ID_EXIT_BTN => {
                        // "Close" only hides the window — the tray (and the
                        // mouse remap) keep running. Quitting lives in the
                        // tray menu.
                        ShowWindow(hwnd, SW_HIDE);
                    }
                    ID_COLOR_BTN => {
                        let hex = SNAP
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map(|s| s.rgb_color.clone())
                            .unwrap_or_else(|| "#00FF66".into());
                        let (r, g, b) = hex_rgb(&hex);
                        let mut cc: windows_sys::Win32::UI::Controls::Dialogs::CHOOSECOLORW =
                            unsafe { std::mem::zeroed() };
                        cc.lStructSize =
                            std::mem::size_of::<
                                windows_sys::Win32::UI::Controls::Dialogs::CHOOSECOLORW,
                            >() as u32;
                        cc.hwndOwner = hwnd;
                        // The v6 dialog WRITES the custom-colour palette back
                        // through lpCustColors; leaving it NULL crashes it.
                        static mut CUST: [u32; 16] = [0; 16];
                        cc.lpCustColors = CUST.as_mut_ptr();
                        cc.rgbResult = (b << 16) | (g << 8) | r;
                        cc.Flags = 0x0000_0001 | 0x0000_0002; // CC_FULLOPEN | CC_RGBINIT
                        if windows_sys::Win32::UI::Controls::Dialogs::ChooseColorW(&mut cc) != 0 {
                            let rr = cc.rgbResult & 0xFF;
                            let gg = (cc.rgbResult >> 8) & 0xFF;
                            let bb = (cc.rgbResult >> 16) & 0xFF;
                            send_cmd(format!("color-#{rr:02X}{gg:02X}{bb:02X}"));
                        }
                    }
                    _ => {}
                }
            }
            return 0;
        }
        WM_DRAWITEM => {
            // Owner-drawn buttons + checkboxes (the theme trick leaves these
            // white on native Win32).
            let ds = &*(lparam as *const DRAWITEMSTRUCT);
            let id = ds.CtlID as i32;
            if [ID_SNAP_CK, ID_KEEP_CK, ID_STARTUP_CK, ID_DARK_CK].contains(&id) {
                draw_check(ds);
            } else if [ID_COLOR_BTN, ID_REFRESH_BTN, ID_REAPPLY_BTN, ID_EXIT_BTN].contains(&id) {
                draw_button(ds);
            } else {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            return 1;
        }
        WM_CTLCOLORLISTBOX => {
            // Dropdown lists (open combos) follow the theme too.
            if LAST_DARK.load(Ordering::Relaxed) == 1 {
                let hdc = lparam as _;
                unsafe {
                    SetTextColor(hdc, LIGHT_TEXT);
                    SetBkColor(hdc, DARK_BG);
                    return dark_brush() as LRESULT;
                }
            }
        }
        WM_CTLCOLORSTATIC => {
            // Light text on the dark background for labels/status lines.
            if LAST_DARK.load(Ordering::Relaxed) == 1 {
                let hdc = lparam as _;
                unsafe {
                    SetTextColor(hdc, LIGHT_TEXT);
                    SetBkColor(hdc, DARK_BG);
                    return dark_brush() as LRESULT;
                }
            }
        }
        WM_ERASEBKGND => {
            // Paint the whole client area with the theme colour.
            let hdc = wparam as _;
            let mut r = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            unsafe {
                GetClientRect(hwnd, &mut r);
                if LAST_DARK.load(Ordering::Relaxed) == 1 {
                    FillRect(hdc, &r, dark_brush());
                } else {
                    FillRect(hdc, &r, GetStockObject(WHITE_BRUSH) as _);
                }
            }
            return 1;
        }
        WM_HSCROLL => {
            // SB_* notify codes live in the LOWORD of wParam; lParam is the
            // trackbar window. Update the live label, act on release.
            let code = (wparam & 0xFFFF) as u32;
            // The live thumb position rides in the HIWORD of wParam (the
            // trackbar's own TBM_GETPOS is not re-exported by windows-sys).
            let pos = ((wparam >> 16) & 0xFFFF) as u32;
            let tb = lparam as HWND;
            let c = GUI_CTL.load(Ordering::Relaxed) as *const Ctl;
            if c.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let c = &*c;
            if tb == c.dpi_tb {
                if pos > 0 {
                    c.dpi_pos.set(pos);
                }
                set_text(c.dpi_lbl, &format!("{}", c.dpi_pos.get()));
                if code == SB_ENDSCROLL {
                    send_cmd(format!("dpi-{}", c.dpi_pos.get()));
                }
            } else if tb == c.bright_tb {
                if pos > 0 {
                    c.bright_pos.set(pos);
                }
                set_text(c.bright_lbl, &format!("{}%", c.bright_pos.get()));
                if code == SB_ENDSCROLL {
                    send_cmd(format!("bright-{}", c.bright_pos.get()));
                }
            }
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

// windows-sys 0.59 doesn't re-export InvalidateRect; link it directly.
unsafe extern "system" {
    fn InvalidateRect(hwnd: HWND, rect: *const RECT, erase: i32);
}

// -- owner-drawn / subclassed controls -----------------------------------------
//
// The undocumented "DarkMode_Explorer" theme only repaints part of the
// controls (trackbars yes, combos/buttons/checkboxes no), so those are drawn
// by hand: buttons + checkboxes via BS_OWNERDRAW (WM_DRAWITEM), combos via a
// classic subclass overriding WM_PAINT, and the dropdown list colours come
// from WM_CTLCOLORLISTBOX. Everything follows the live theme.

/// (hwnd, original wndproc) pairs for the subclassed combos.
static SUBS: Mutex<Vec<(isize, isize)>> = Mutex::new(Vec::new());

unsafe fn subclass_combo(cb: HWND) {
    let orig = SetWindowLongPtrW(cb, GWLP_WNDPROC, combo_proc as isize);
    SUBS.lock().unwrap().push((cb as isize, orig));
}

unsafe extern "system" fn combo_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        let dark = LAST_DARK.load(Ordering::Relaxed) == 1;
        let (_, border, text, _, _) = skin(dark);
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut r);
        let bg = CreateSolidBrush(if dark { rgb(45, 45, 45) } else { rgb(255, 255, 255) });
        FillRect(hdc, &r, bg);
        DeleteObject(bg as _);
        let fb = CreateSolidBrush(border);
        FrameRect(hdc, &r, fb);
        DeleteObject(fb as _);
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), 255);
        SetTextColor(hdc, text);
        SetBkMode(hdc, 1); // TRANSPARENT
        let mut tr = RECT {
            left: r.left + 4,
            top: r.top,
            right: r.right - 18,
            bottom: r.bottom,
        };
        DrawTextW(hdc, buf.as_ptr(), n as i32, &mut tr, DT_VCENTER | DT_SINGLELINE);
        // dropdown arrow
        let mid = (r.top + r.bottom) / 2;
        let pts = [
            POINT { x: r.right - 12, y: mid - 2 },
            POINT { x: r.right - 6, y: mid - 2 },
            POINT { x: r.right - 9, y: mid + 3 },
        ];
        let ab = CreateSolidBrush(if dark { rgb(200, 200, 200) } else { rgb(0, 0, 0) });
        let old = SelectObject(hdc, ab as _);
        Polygon(hdc, pts.as_ptr(), 3);
        SelectObject(hdc, old);
        DeleteObject(ab as _);
        EndPaint(hwnd, &ps);
        return 0;
    }
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if msg == WM_CTLCOLORLISTBOX {
        // The open dropdown list asks THIS window (its parent) for colours.
        if LAST_DARK.load(Ordering::Relaxed) == 1 {
            let hdc = lp as _;
            unsafe {
                SetTextColor(hdc, LIGHT_TEXT);
                SetBkColor(hdc, DARK_BG);
                return dark_brush() as LRESULT;
            }
        }
    }
    let orig = SUBS
        .lock()
        .unwrap()
        .iter()
        .find(|(h, _)| *h == hwnd as isize)
        .map(|(_, o)| *o)
        .unwrap_or(0);
    if orig == 0 {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let proc: windows_sys::Win32::UI::WindowsAndMessaging::WNDPROC = std::mem::transmute(orig);
    CallWindowProcW(proc, hwnd, msg, wp, lp)
}

/// (hwnd, original wndproc) pairs for the subclassed trackbars.
static TB_SUBS: Mutex<Vec<(isize, isize)>> = Mutex::new(Vec::new());

unsafe fn subclass_tb(tb: HWND) {
    let orig = SetWindowLongPtrW(tb, GWLP_WNDPROC, tb_proc as isize);
    TB_SUBS.lock().unwrap().push((tb as isize, orig));
}

/// Trackbars: the stock control paints light grooves + white tick stripes
/// that clash with the dark theme, so WM_PAINT is fully replaced by a clean
/// groove + thumb (theme-aware), while all input still goes to the stock proc.
unsafe extern "system" fn tb_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_PAINT || msg == WM_ERASEBKGND {
        let dark = LAST_DARK.load(Ordering::Relaxed) == 1;
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = if msg == WM_PAINT {
            BeginPaint(hwnd, &mut ps)
        } else {
            wp as _
        };
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut r);
        let bg = CreateSolidBrush(if dark { DARK_BG } else { rgb(255, 255, 255) });
        FillRect(hdc, &r, bg);
        DeleteObject(bg as _);
        let ctl = GUI_CTL.load(Ordering::Relaxed) as *const Ctl;
        if !ctl.is_null() {
            let c = &*ctl;
            let (pos, min, max) = if hwnd == c.dpi_tb {
                (c.dpi_pos.get(), 50, c.dpi_max.get())
            } else if hwnd == c.bright_tb {
                (c.bright_pos.get(), 0, 100)
            } else {
                (0, 0, 0)
            };
            if max > min {
                let frac = (pos - min) as f64 / (max - min) as f64;
                let x0 = r.left + 6;
                let x1 = r.right - 6;
                let gx = x0 + (frac * (x1 - x0) as f64) as i32;
                let mid = (r.top + r.bottom) / 2;
                let grey = if dark { rgb(90, 90, 90) } else { rgb(122, 122, 122) };
                let gb = CreateSolidBrush(grey);
                let gr = RECT {
                    left: x0,
                    top: mid - 1,
                    right: x1,
                    bottom: mid + 2,
                };
                FillRect(hdc, &gr, gb);
                DeleteObject(gb as _);
                let kb = CreateSolidBrush(rgb(0, 120, 215));
                let kr = RECT {
                    left: gx - 5,
                    top: mid - 9,
                    right: gx + 5,
                    bottom: mid + 9,
                };
                FillRect(hdc, &kr, kb);
                DeleteObject(kb as _);
            }
        }
        if msg == WM_PAINT {
            EndPaint(hwnd, &ps);
            return 0;
        }
        return 1;
    }
    let orig = TB_SUBS
        .lock()
        .unwrap()
        .iter()
        .find(|(h, _)| *h == hwnd as isize)
        .map(|(_, o)| *o)
        .unwrap_or(0);
    if orig == 0 {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let proc: windows_sys::Win32::UI::WindowsAndMessaging::WNDPROC = std::mem::transmute(orig);
    CallWindowProcW(proc, hwnd, msg, wp, lp)
}

/// Owner-drawn push button.
unsafe fn draw_button(ds: &DRAWITEMSTRUCT) {
    let dark = LAST_DARK.load(Ordering::Relaxed) == 1;
    let (bg, border, text, text_dis, _) = skin(dark);
    let bg = if ds.itemState & ODS_SELECTED != 0 {
        (bg & 0xFEFEFE) - 0x010101 // a touch darker while pressed
    } else {
        bg
    };
    let hdc = ds.hDC;
    let b = CreateSolidBrush(bg);
    FillRect(hdc, &ds.rcItem, b);
    DeleteObject(b as _);
    let fb = CreateSolidBrush(border);
    FrameRect(hdc, &ds.rcItem, fb);
    DeleteObject(fb as _);
    let mut buf = [0u16; 64];
    let n = GetWindowTextW(ds.hwndItem, buf.as_mut_ptr(), 63);
    SetTextColor(hdc, if ds.itemState & ODS_DISABLED != 0 { text_dis } else { text });
    SetBkMode(hdc, 1);
    let mut r = ds.rcItem;
    DrawTextW(
        hdc,
        buf.as_ptr(),
        n as i32,
        &mut r,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
}

/// Owner-drawn checkbox: dark box, blue tick, light label.
unsafe fn draw_check(ds: &DRAWITEMSTRUCT) {
    let dark = LAST_DARK.load(Ordering::Relaxed) == 1;
    let (bg, border, text, text_dis, boxbg) = skin(dark);
    let _ = bg;
    let hdc = ds.hDC;
    let r = ds.rcItem;
    let mut buf = [0u16; 64];
    let n = GetWindowTextW(ds.hwndItem, buf.as_mut_ptr(), 63);
    SetTextColor(hdc, if ds.itemState & ODS_DISABLED != 0 { text_dis } else { text });
    SetBkMode(hdc, 1);
    let mut tr = RECT {
        left: r.left + 24,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    DrawTextW(hdc, buf.as_ptr(), n as i32, &mut tr, DT_VCENTER | DT_SINGLELINE);
    let mid_y = (r.top + r.bottom) / 2;
    let boxr = RECT {
        left: r.left,
        top: mid_y - 8,
        right: r.left + 16,
        bottom: mid_y + 8,
    };
    let bb = CreateSolidBrush(boxbg);
    FillRect(hdc, &boxr, bb);
    DeleteObject(bb as _);
    let fb = CreateSolidBrush(border);
    FrameRect(hdc, &boxr, fb);
    DeleteObject(fb as _);
    if SendMessageW(ds.hwndItem, BM_GETCHECK, 0, 0) != 0 {
        let pen = CreatePen(0, 2, rgb(0, 120, 215));
        let old = SelectObject(hdc, pen as _);
        let pts = [
            POINT { x: r.left + 3, y: mid_y },
            POINT { x: r.left + 6, y: mid_y + 4 },
            POINT { x: r.left + 12, y: mid_y - 4 },
        ];
        Polygon(hdc, pts.as_ptr(), 3);
        SelectObject(hdc, old);
        DeleteObject(pen as _);
    }
}

unsafe fn dark_brush() -> *mut std::ffi::c_void {
    let v = DARK_BRUSH.load(Ordering::Relaxed);
    if v != 0 {
        return v as *mut std::ffi::c_void;
    }
    let b = CreateSolidBrush(DARK_BG);
    DARK_BRUSH.store(b as isize, Ordering::Relaxed);
    b
}

/// Switch the window between light and the Windows-dark-grey theme: dark
/// title bar, `DarkMode_Explorer` theming on the window and every child
/// control, and a repaint. Called on config change and from the first refresh.
unsafe fn apply_theme(hwnd: HWND, dark: bool) {
    LAST_DARK.store(if dark { 1 } else { 0 }, Ordering::Relaxed);
    let v: i32 = if dark { 1 } else { 0 };
    DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
        &v as *const i32 as *const std::ffi::c_void,
        4,
    );
    let name = if dark {
        wtext("DarkMode_Explorer")
    } else {
        wtext("")
    };
    SetWindowTheme(hwnd, name.as_ptr(), std::ptr::null());

    extern "system" fn child_theme(h: HWND, _l: LPARAM) -> i32 {
        unsafe {
            let name = if LAST_DARK.load(Ordering::Relaxed) != 0 {
                wtext("DarkMode_Explorer")
            } else {
                wtext("")
            };
            SetWindowTheme(h, name.as_ptr(), std::ptr::null());
            // The child was painted before the theme existed (labels stuck
            // black-on-white); force a repaint with the new colours.
            InvalidateRect(h, std::ptr::null(), 1);
        }
        1
    }
    EnumChildWindows(hwnd, Some(child_theme), 0);
    InvalidateRect(hwnd, std::ptr::null(), 1);
}

fn hex_rgb(hex: &str) -> (u32, u32, u32) {
    let h = hex.trim_start_matches('#');
    if h.len() == 6 {
        if let Ok(v) = u32::from_str_radix(h, 16) {
            return ((v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF);
        }
    }
    (0, 255, 102)
}

// -- thread entry ----------------------------------------------------------------

/// Spawn the GUI thread (window + message loop + remap hook). Call once from
/// the tray's main thread when `gui` mode is on.
pub fn spawn() {
    let _ = std::thread::Builder::new()
        .name("razer-tray-gui".to_string())
        .spawn(|| unsafe {
            let mut icc = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_BAR_CLASSES | ICC_USEREX_CLASSES | ICC_STANDARD_CLASSES,
            };
            InitCommonControlsEx(&mut icc);

            let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
            let font = CreateFontW(
                -12,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                face.as_ptr(),
            );

            // Title-bar + taskbar icon: the exe's embedded snake icon.
            let icon = LoadImageW(
                GetModuleHandleW(std::ptr::null()),
                1 as *const u16,
                IMAGE_ICON,
                0,
                0,
                LR_SHARED,
            );

            let class_name: Vec<u16> =
                "razer-tray-gui\0".encode_utf16().collect();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: GetModuleHandleW(std::ptr::null()),
                hIcon: icon,
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                hbrBackground: GetStockObject(WHITE_BRUSH),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
                hIconSm: icon,
            };
            if RegisterClassExW(&wc) == 0 {
                return;
            }

            let title = wtext("razer-tray");
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: CLIENT_W,
                bottom: CLIENT_H,
            };
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
            AdjustWindowRectEx(&mut rect, style, 0, WS_EX_WINDOWEDGE);
            let sw = GetSystemMetrics(0); // SM_CXSCREEN
            let sh = GetSystemMetrics(1); // SM_CYSCREEN
            let x = (sw - (rect.right - rect.left)) / 2;
            let y = (sh - (rect.bottom - rect.top)) / 2;
            let hwnd = CreateWindowExW(
                WS_EX_WINDOWEDGE,
                class_name.as_ptr(),
                title.as_ptr(),
                style,
                x,
                y,
                rect.right - rect.left,
                rect.bottom - rect.top,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null_mut(),
            );
            if hwnd.is_null() {
                return;
            }

            let ctl = init_controls(hwnd, font as isize);
            GUI_HWND.store(hwnd as isize, Ordering::Relaxed);
            GUI_CTL.store(Box::into_raw(ctl) as isize, Ordering::Relaxed);

            // Side-button remap: the hook gets its own blocking-pump thread
            // (sharing this GUI thread's pump would add latency to every
            // mouse event at high polling rates).
            let _ = remap::install();

            SetTimer(hwnd, ID_TIMER, 300, None);

            let mut msg = std::mem::zeroed();
            loop {
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, 1) != 0 {
                    if msg.message == WM_QUIT {
                        return;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
}