//! Minimal Win32 modal number-input dialog.
//!
//! muda (the tray-icon menu backend) has no input boxes, and this app is a
//! console-less GUI process, so "Custom DPI…" gets its own tiny dialog: one
//! popup window with a label, a digits-only edit field, and OK / Cancel.
//! It runs a nested modal message loop on the calling thread (the tray
//! thread); the tray icon keeps servicing its own messages underneath.
//!
//! `--uidlg-selftest` verifies the whole pipeline headlessly: the dialog is
//! created hidden, driven with SetWindowTextW + a posted WM_COMMAND, and the
//! outcome is written to a file — no user, no visible window needed.

use anyhow::{Context, Result};
use std::time::Duration;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, SetBkColor, SetTextColor, HBRUSH, HDC, HGDIOBJ,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

const CLASS_NAME: &str = "RtUidlg";
const EDIT_ID: isize = 1001;
/// COLORREF (0x00BBGGRR) — Windows 11 dark-dialog grey / white text.
const DARK_BG: u32 = 0x0020_2020;
const WHITE_TEXT: u32 = 0x00FF_FFFF;

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Everything the window procedure needs to know about this dialog instance.
struct DlgState {
    edit: HWND,
    min: u32,
    max: u32,
    result: Option<u32>,
    brush: HBRUSH,
    warn: Vec<u16>,
    caption: Vec<u16>,
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DlgState;
    match msg {
        WM_COMMAND => {
            let id = (wp & 0xFFFF) as i32;
            if !state.is_null() && (id == IDOK || id == IDCANCEL) {
                if id == IDOK {
                    let mut buf = [0u16; 12];
                    let n = GetWindowTextW((*state).edit, buf.as_mut_ptr(), buf.len() as i32);
                    let text = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
                    match text.trim().parse::<u32>() {
                        Ok(v) if v >= (*state).min && v <= (*state).max => {
                            (*state).result = Some(v);
                            DestroyWindow(hwnd);
                        }
                        _ => {
                            MessageBoxW(
                                hwnd,
                                (*state).warn.as_ptr(),
                                (*state).caption.as_ptr(),
                                MB_ICONWARNING | MB_TOPMOST,
                            );
                            SetFocus((*state).edit);
                        }
                    }
                } else {
                    DestroyWindow(hwnd);
                }
                return 0;
            }
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            if !state.is_null() {
                SetTextColor(lp as HDC, WHITE_TEXT);
                SetBkColor(lp as HDC, DARK_BG);
                return (*state).brush as LRESULT;
            }
        }
        WM_ERASEBKGND => {
            if !state.is_null() {
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                FillRect(lp as HDC, &rc, (*state).brush);
                return 1;
            }
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// Show a modal "enter a number" dialog and return the validated value, or
/// `None` if the user cancelled. With `visible = false` the same window is
/// created hidden — only the selftest uses that.
pub fn prompt_u32(
    title: &str,
    label: &str,
    initial: u32,
    min: u32,
    max: u32,
    visible: bool,
) -> Option<u32> {
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());

        let class = w(CLASS_NAME);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        // Centre on the primary screen.
        let (ww, wh) = (330i32, 118i32);
        let x = (GetSystemMetrics(SM_CXSCREEN) - ww) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - wh) / 2;

        let title_w = w(title);
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | if visible { WS_VISIBLE } else { 0 };
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title_w.as_ptr(),
            style,
            x,
            y,
            ww,
            wh,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            UnregisterClassW(class.as_ptr(), hinstance);
            return None;
        }

        // Child controls: label, digits-only edit, OK (default), Cancel.
        let cls_static = w("STATIC");
        let cls_edit = w("EDIT");
        let cls_button = w("BUTTON");
        let t_ok = w("OK");
        let t_cancel = w("Cancel");
        let label_w = w(label);
        let init_w = w(&initial.to_string());
        let child = WS_CHILD | WS_VISIBLE;
        let h_label = CreateWindowExW(
            0,
            cls_static.as_ptr(),
            label_w.as_ptr(),
            child,
            16,
            14,
            296,
            20,
            hwnd,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        let h_edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            cls_edit.as_ptr(),
            init_w.as_ptr(),
            child | ES_NUMBER as u32 | ES_AUTOHSCROLL as u32,
            16,
            42,
            150,
            26,
            hwnd,
            EDIT_ID as HMENU,
            hinstance,
            std::ptr::null(),
        );
        let h_ok = CreateWindowExW(
            0,
            cls_button.as_ptr(),
            t_ok.as_ptr(),
            child | BS_DEFPUSHBUTTON as u32,
            186,
            42,
            60,
            26,
            hwnd,
            IDOK as HMENU,
            hinstance,
            std::ptr::null(),
        );
        let h_cancel = CreateWindowExW(
            0,
            cls_button.as_ptr(),
            t_cancel.as_ptr(),
            child,
            254,
            42,
            60,
            26,
            hwnd,
            IDCANCEL as HMENU,
            hinstance,
            std::ptr::null(),
        );

        if h_label.is_null() || h_edit.is_null() || h_ok.is_null() || h_cancel.is_null() {
            DestroyWindow(hwnd);
            UnregisterClassW(class.as_ptr(), hinstance);
            return None;
        }

        let brush = CreateSolidBrush(DARK_BG);
        let warn = w(&format!("Enter a number between {min} and {max}."));
        let caption = w("razer-tray");
        let sptr = Box::into_raw(Box::new(DlgState {
            edit: h_edit,
            min,
            max,
            result: None,
            brush,
            warn,
            caption,
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, sptr as isize);

        if visible {
            // Dark title bar (harmless no-op on builds that don't know it).
            // 20 = DWMWA_USE_IMMERSIVE_DARK_MODE (not exported by windows-sys 0.59).
            let dark: u32 = 1;
            DwmSetWindowAttribute(
                hwnd,
                20,
                &dark as *const u32 as *const std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
        }
        SetFocus(h_edit);
        SendMessageW(h_edit, 0x00B1, 0, -1); // EM_SETSEL: select the pre-filled value

        // Modal loop: IsDialogMessage provides Tab / Enter / Esc handling.
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(hwnd, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let state = Box::from_raw(sptr);
        let result = state.result;
        DeleteObject(state.brush as HGDIOBJ);
        UnregisterClassW(class.as_ptr(), hinstance);
        result
    }
}

// ---------------------------------------------------------------------------
// Headless selftest — `razer-tray.exe --uidlg-selftest [out.txt]`
// ---------------------------------------------------------------------------

/// Creates the dialog hidden, types 2400 into the edit field, clicks OK, and
/// writes the outcome to `out_path` (default `%TEMP%\rt-uidlg-selftest.txt`).
/// A PASS proves create → type → validate → return works end to end.
pub fn run_selftest(out_path: &str) -> Result<()> {
    let handle =
        std::thread::spawn(|| prompt_u32("razer-tray selftest", "DPI (50-30000):", 1550, 50, 30_000, false));
    // Give the dialog thread a moment to create its window, then drive it.
    std::thread::sleep(Duration::from_millis(500));
    let driven = drive_selftest();
    let text = match (driven, handle.join()) {
        (true, Ok(Some(2400))) => "PASS: dialog accepted 2400 and returned it".to_string(),
        (true, Ok(Some(v))) => format!("FAIL: expected 2400, dialog returned {v}"),
        (true, Ok(None)) => "FAIL: dialog returned None — OK click not honoured".to_string(),
        (true, Err(_)) => "FAIL: dialog thread panicked".to_string(),
        (false, _) => "FAIL: dialog window not found".to_string(),
    };
    std::fs::write(out_path, &text).with_context(|| format!("writing {out_path}"))?;
    println!("{text}");
    Ok(())
}

/// Find the hidden dialog window, type 2400, post a WM_COMMAND/IDOK to it.
fn drive_selftest() -> bool {
    unsafe {
        let class = w(CLASS_NAME);
        let hwnd = FindWindowW(class.as_ptr(), std::ptr::null());
        if hwnd.is_null() {
            return false;
        }
        let cls_edit = w("EDIT");
        let edit = FindWindowExW(hwnd, std::ptr::null_mut(), cls_edit.as_ptr(), std::ptr::null());
        if edit.is_null() {
            return false;
        }
        let text = w("2400");
        SetWindowTextW(edit, text.as_ptr());
        PostMessageW(hwnd, WM_COMMAND, IDOK as usize, 0);
        true
    }
}