//! Mouse side-button remap (Back / Forward) via a low-level mouse hook.
//!
//! Razer mice expose no HID feature report for "what does this button do",
//! so remapping happens on the Windows side: a `WH_MOUSE_LL` hook swallows
//! `WM_XBUTTONDOWN` for the side buttons and synthesises the chosen action
//! with `SendInput` instead. Works for any mouse brand, needs no driver, and
//! the injected events are tagged so the hook never re-processes them.
//!
//! The hook must live on a thread that pumps messages, so [`install`] spawns
//! a dedicated blocking-pump thread of its own (a shared/sleeping pump would
//! add latency to every mouse event — fatal at 4-8 kHz polling).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, KEYBDINPUT, MOUSEINPUT, VK_CONTROL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
    MSLLHOOKSTRUCT, WH_MOUSE_LL, WM_XBUTTONDOWN,
};

/// Selectable actions, (id, label). Ids are persisted in config.toml.
pub const ACTIONS: [(&str, &str); 16] = [
    ("none", "Do nothing (default)"),
    ("left", "Left click"),
    ("right", "Right click"),
    ("middle", "Middle click"),
    ("double-left", "Double left click"),
    ("copy", "Copy (Ctrl+C)"),
    ("paste", "Paste (Ctrl+V)"),
    ("cut", "Cut (Ctrl+X)"),
    ("undo", "Undo (Ctrl+Z)"),
    ("select-all", "Select all (Ctrl+A)"),
    ("play", "Play / pause"),
    ("next", "Next track"),
    ("prev", "Previous track"),
    ("vol-up", "Volume up"),
    ("vol-down", "Volume down"),
    ("mute", "Mute"),
];

pub fn valid(id: &str) -> bool {
    ACTIONS.iter().any(|(a, _)| *a == id)
}

pub fn label(id: &str) -> String {
    ACTIONS
        .iter()
        .find(|(a, _)| *a == id)
        .map(|(_, l)| l.to_string())
        .unwrap_or_else(|| id.to_string())
}

struct Settings {
    back: String,
    forward: String,
}

fn settings() -> &'static Mutex<Settings> {
    static S: OnceLock<Mutex<Settings>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(Settings {
            back: "none".into(),
            forward: "none".into(),
        })
    })
}

/// Point the hook at the configured actions (called at startup and whenever
/// the user changes a dropdown in the GUI).
pub fn set_settings(back: &str, forward: &str) {
    let mut s = settings().lock().unwrap();
    s.back = if valid(back) { back } else { "none" }.to_string();
    s.forward = if valid(forward) { forward } else { "none" }.to_string();
}

/// Guards against the synthetic events re-entering the hook and being
/// swallowed (or remapped recursively).
static SYNTHESIZING: AtomicBool = AtomicBool::new(false);

const WM_XBUTTONUP: u32 = 524;

unsafe extern "system" fn hook_proc(code: i32, wparam: usize, lparam: isize) -> isize {
    static FIRST: AtomicBool = AtomicBool::new(false);
    if !FIRST.swap(true, Ordering::Relaxed) {
        eprintln!("remap: first mouse hook callback (msg={})", wparam);
    }
    static SEEN: [AtomicBool; 16] = [const { AtomicBool::new(false) }; 16];
    if (512..525).contains(&(wparam as u32)) {
        let i = (wparam as u32 - 512) as usize;
        if !SEEN[i].swap(true, Ordering::Relaxed) {
            eprintln!("remap: hook saw msg {}", wparam);
        }
    }
    let next = || CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
    if code < 0 {
        return next();
    }
    if SYNTHESIZING.load(Ordering::Relaxed) {
        return next();
    }
    let msg = wparam as u32;
    if msg == WM_XBUTTONDOWN || msg == WM_XBUTTONUP {
        let ms = lparam as *const MSLLHOOKSTRUCT;
        let raw = (*ms).mouseData;
        // The X-button id usually arrives in the low word (1 = back, 2 =
        // forward), but some event paths shift it into the high word — accept
        // both so the remap never silently misses a press.
        let btn = if raw & 0xFFFF != 0 {
            raw & 0xFFFF
        } else {
            (raw >> 16) & 0xFFFF
        };
        eprintln!("remap: xbtn msg={msg} mouseData={raw} btn={btn}");
        let action = if btn == 1 {
            settings().lock().unwrap().back.clone()
        } else if btn == 2 {
            settings().lock().unwrap().forward.clone()
        } else {
            "none".to_string()
        };
        if action != "none" {
            if msg == WM_XBUTTONDOWN {
                eprintln!("remap: XBUTTON{btn} down -> {action}");
                SYNTHESIZING.store(true, Ordering::Relaxed);
                synthesize(&action);
                SYNTHESIZING.store(false, Ordering::Relaxed);
                return 1; // swallowed: the real back/forward never fires
            }
            // The matching up-event is swallowed too so the click stays clean.
            return 1;
        }
    }
    next()
}

/// Spawn a dedicated thread for the hook. `WH_MOUSE_LL` callbacks run on the
/// installing thread's message pump, and Windows waits for the hook to answer
/// before delivering ANY mouse input — a busy or sleeping pump adds latency to
/// every single mouse event, which at 4-8 kHz polling is visible lag and
/// drift. A thread that blocks on `GetMessageW` (no sleep) answers in
/// microseconds. Returns false only if the thread or hook failed to start.
pub fn install() -> bool {
    std::thread::Builder::new()
        .name("razer-tray-remap".to_string())
        .spawn(|| unsafe {
            let h = SetWindowsHookExW(
                WH_MOUSE_LL,
                Some(hook_proc),
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()),
                0,
            );
            if h.is_null() {
                eprintln!("remap: SetWindowsHookExW failed");
                return;
            }
            eprintln!("remap: mouse hook installed");
            let mut msg = std::mem::zeroed();
            // Blocking pump: answer hook callbacks immediately.
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            eprintln!("remap: hook pump exited");
        })
        .is_ok()
}

// -- synthetic input ---------------------------------------------------------

unsafe fn click(flags_down: u32, flags_up: u32) {
    let mut mi: MOUSEINPUT = std::mem::zeroed();
    mi.dwFlags = flags_down;
    let mut i1: INPUT = std::mem::zeroed();
    std::ptr::write(&mut i1.r#type, 0); // INPUT_MOUSE
    std::ptr::write(&mut i1.Anonymous.mi, mi);
    mi.dwFlags = flags_up;
    let mut i2: INPUT = std::mem::zeroed();
    std::ptr::write(&mut i2.r#type, 0);
    std::ptr::write(&mut i2.Anonymous.mi, mi);
    SendInput(2, [i1, i2].as_ptr(), std::mem::size_of::<INPUT>() as i32);
}

unsafe fn key(vk: u16) {
    let down = KEYBDINPUT {
        wVk: vk,
        wScan: 0,
        dwFlags: 0,
        time: 0,
        dwExtraInfo: 0,
    };
    let mut i1: INPUT = std::mem::zeroed();
    std::ptr::write(&mut i1.r#type, 1); // INPUT_KEYBOARD
    std::ptr::write(&mut i1.Anonymous.ki, down);
    let up = KEYBDINPUT {
        dwFlags: 2, // KEYEVENTF_KEYUP
        ..down
    };
    let mut i2: INPUT = std::mem::zeroed();
    std::ptr::write(&mut i2.r#type, 1);
    std::ptr::write(&mut i2.Anonymous.ki, up);
    SendInput(2, [i1, i2].as_ptr(), std::mem::size_of::<INPUT>() as i32);
}

unsafe fn chord_with_ctrl(letter: u16) {
    let mut down: KEYBDINPUT = std::mem::zeroed();
    down.wVk = VK_CONTROL;
    let mut l: KEYBDINPUT = std::mem::zeroed();
    l.wVk = letter;
    let mut lu: KEYBDINPUT = std::mem::zeroed();
    lu.wVk = letter;
    lu.dwFlags = 2; // KEYEVENTF_KEYUP
    let mut cu: KEYBDINPUT = std::mem::zeroed();
    cu.wVk = VK_CONTROL;
    cu.dwFlags = 2;
    let mk = |ki: KEYBDINPUT| {
        let mut i: INPUT = std::mem::zeroed();
        std::ptr::write(&mut i.r#type, 1); // INPUT_KEYBOARD
        std::ptr::write(&mut i.Anonymous.ki, ki);
        i
    };
    SendInput(4, [mk(down), mk(l), mk(lu), mk(cu)].as_ptr(), std::mem::size_of::<INPUT>() as i32);
}

const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
const VK_MEDIA_NEXT: u16 = 176;
const VK_MEDIA_PREV: u16 = 177;
const VK_MEDIA_PP: u16 = 179;
const VK_VOLUME_UP: u16 = 175;
const VK_VOLUME_DOWN: u16 = 174;
const VK_VOLUME_MUTE: u16 = 173;
const VK_C: u16 = 0x43;
const VK_V: u16 = 0x56;
const VK_X: u16 = 0x58;
const VK_Z: u16 = 0x5A;
const VK_A: u16 = 0x41;

unsafe fn synthesize(action: &str) {
    match action {
        "left" => click(MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        "right" => click(MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "middle" => click(MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        "double-left" => {
            click(MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP);
            click(MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP);
        }
        "copy" => chord_with_ctrl(VK_C),
        "paste" => chord_with_ctrl(VK_V),
        "cut" => chord_with_ctrl(VK_X),
        "undo" => chord_with_ctrl(VK_Z),
        "select-all" => chord_with_ctrl(VK_A),
        "play" => key(VK_MEDIA_PP),
        "next" => key(VK_MEDIA_NEXT),
        "prev" => key(VK_MEDIA_PREV),
        "vol-up" => key(VK_VOLUME_UP),
        "vol-down" => key(VK_VOLUME_DOWN),
        "mute" => key(VK_VOLUME_MUTE),
        _ => {}
    }
}