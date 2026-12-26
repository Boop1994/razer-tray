//! Native Win32 modal number-input dialog (the "Custom DPI…" popup).
//!
//! muda (the tray-icon menu backend) has no input boxes, and this app is a
//! console-less GUI process, so "Custom DPI…" gets its own tiny dialog:
//! heading + hint line, quick-pick buttons, a digits-only edit field and an
//! inline (non-modal) validation hint.
//!
//! Everything here is a STANDARD themed control (STATIC / BUTTON / EDIT) with
//! a Segoe UI font — no owner-draw, no custom classes, no WM_CTLCOLOR games.
//! An earlier hand-painted dark version looked right in synthetic captures but
//! fell apart on real desktops: owner-drawn buttons and recoloured statics
//! kept their creation-time default paint. Native controls always render
//! correctly, light or dark Windows theme.
//!
//! The process is DPI-aware (set in main) and every coordinate here is scaled
//! by the dialog window's DPI, so the dialog stays crisp and correctly
//! proportioned at 100/125/150/200 % scaling.
//!
//! `--uidlg-selftest` verifies the whole pipeline headlessly: the dialog is
//! created hidden, driven with SetWindowTextW + a posted WM_COMMAND, and the
//! outcome is written to a file — no user, no visible window needed.

use anyhow::{Context, Result};
use std::time::Duration;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, UpdateWindow, BITMAPINFO, BITMAPINFOHEADER, HFONT,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    mouse_event, GetFocus, SetFocus, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

const CLASS_NAME: &str = "RtUidlg";
const QUICK_IDS: [isize; 4] = [1010, 1011, 1012, 1013];
const QUICK_VALUES: [u32; 4] = [400, 800, 1600, 3200];
/// BS_DEFPUSHBUTTON — the thick-bordered default button (Enter confirms).
const BS_DEFPUSHBUTTON: u32 = 0x0000_0001;
/// EM_SETSEL — select a range (used to preselect the current value).
const EM_SETSEL: u32 = 0x00B1;

/// Logical (96 dpi) client size, multiplied by the window's DPI scale.
const LW: i32 = 384;
const LH: i32 = 196;

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Resolve a user32 export that this windows-sys version doesn't re-export.
unsafe fn user32(name: &[u8]) -> Option<*const std::ffi::c_void> {
    let h = GetModuleHandleW(w("user32.dll").as_ptr());
    if h.is_null() {
        return None;
    }
    // windows-sys 0.59 returns Option<fn() -> isize>; widen to a raw pointer
    // so callers can transmute to whatever signature they need.
    match GetProcAddress(h, name.as_ptr()) {
        Some(f) => Some(std::mem::transmute(f)),
        None => None,
    }
}

/// Per-monitor DPI scale of a window (1.0, 1.25, 1.5, 2.0 …).
unsafe fn dpi_scale(hwnd: HWND) -> f64 {
    match user32(b"GetDpiForWindow\0") {
        Some(f) => {
            let f: unsafe extern "system" fn(HWND) -> u32 = std::mem::transmute(f);
            let dpi = f(hwnd);
            if dpi == 0 {
                1.0
            } else {
                dpi as f64 / 96.0
            }
        }
        None => 1.0,
    }
}

/// Segoe UI at `pt` points, given weight, scaled for the DPI.
unsafe fn create_font_scaled(pt: f64, weight: i32, s: f64) -> HFONT {
    let face: Vec<u16> = "Segoe UI".encode_utf16().chain(std::iter::once(0)).collect();
    let h = ((pt * 96.0 / 72.0) * s).round() as i32;
    CreateFontW(
        -h,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        1,
        0,
        6,
        5,
        3,
        face.as_ptr(),
    )
}

/// Everything the window procedure needs to know about this dialog instance.
struct DlgState {
    edit: HWND,
    hint: HWND,
    min: u32,
    max: u32,
    result: Option<u32>,
    font_body: HFONT,
    font_head: HFONT,
    hint_ok: Vec<u16>,
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DlgState;
    match msg {
        WM_COMMAND => {
            if state.is_null() {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let id = (wp & 0xFFFF) as isize;
            if id == IDOK as isize {
                let st = &mut *state;
                let mut buf = [0u16; 16];
                let n = GetWindowTextW(st.edit, buf.as_mut_ptr(), buf.len() as i32);
                let text = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
                match text.trim().parse::<u32>() {
                    Ok(v) if (st.min..=st.max).contains(&v) => {
                        st.result = Some(v);
                        DestroyWindow(hwnd);
                        return 0;
                    }
                    _ => {
                        // Inline hint instead of a second modal pop-up.
                        let m = format!("Not a valid value — enter {}-{}", st.min, st.max);
                        SetWindowTextW(st.hint, w(&m).as_ptr());
                        SetFocus(st.edit);
                    }
                }
                return 0;
            }
            if id == IDCANCEL as isize {
                DestroyWindow(hwnd);
                return 0;
            }
            if let Some(i) = QUICK_IDS.iter().position(|q| *q == id) {
                let t = w(&QUICK_VALUES[i].to_string());
                let st = &mut *state;
                SetWindowTextW(st.edit, t.as_ptr());
                SetFocus(st.edit);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Dev-only message trace (set RT_UIDLG_TRACE=1): appends every message the
/// dialog's pump sees, so click/keyboard paths can be verified end to end.
fn trace(msg: &MSG) {
    if std::env::var_os("RT_UIDLG_TRACE").is_none() {
        return;
    }
    use std::io::Write;
    let path = std::env::temp_dir().join("rt-uidlg-trace.txt");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(
            f,
            "msg={:#06x} hwnd={:?} wp={:#x}",
            msg.message, msg.hwnd, msg.wParam
        );
    }
}

/// Show the dialog and return the typed value, or None on Cancel.
///
/// `visible=false` keeps the window hidden — used by `--uidlg-selftest`.
pub fn prompt_u32(
    title: &str,
    label: &str,
    current: u32,
    min: u32,
    max: u32,
    visible: bool,
) -> Option<u32> {
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let class = w(CLASS_NAME);
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: LoadCursorW(std::ptr::null_mut(), 32512usize as *const u16),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        });
        // Created unsized and hidden: the DPI is only known once a window
        // exists, and everything below is scaled from it. WS_EX_TOPMOST so a
        // modal number box can never end up under another window (clicks that
        // land on whatever covers it look like dead buttons).
        let hwnd = CreateWindowExW(
            0x0000_0008 /* WS_EX_TOPMOST */,
            class.as_ptr(),
            w(title).as_ptr(),
            WS_POPUP | WS_CAPTION | WS_SYSMENU,
            0,
            0,
            1,
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null_mut(),
        );
        if hwnd.is_null() {
            UnregisterClassW(class.as_ptr(), hinstance);
            return None;
        }
        let s = dpi_scale(hwnd);
        let px = |v: i32| ((v as f64 * s).round() as i32).max(1);

        let font_body = create_font_scaled(9.0, 400, s);
        let font_head = create_font_scaled(12.0, 700, s);
        let sptr = Box::into_raw(Box::new(DlgState {
            edit: std::ptr::null_mut(),
            hint: std::ptr::null_mut(),
            min,
            max,
            result: None,
            font_body,
            font_head,
            hint_ok: w(&format!("Enter {min}-{max}.")),
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, sptr as isize);

        let cls_static = w("STATIC");
        let cls_button = w("BUTTON");
        let cls_edit = w("EDIT");
        // The hMenu slot of CreateWindowEx is also the child control's ID:
        // buttons MUST carry their ID there or WM_COMMAND arrives with id 0
        // and the handlers below never match (real clicks then do nothing).
        let mk = |cls: *const u16,
                  text: &str,
                  x: i32,
                  y: i32,
                  ww: i32,
                  hh: i32,
                  style: u32,
                  cid: usize| {
            CreateWindowExW(
                0,
                cls,
                w(text).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                px(x),
                px(y),
                px(ww),
                px(hh),
                hwnd,
                cid as HMENU,
                hinstance,
                std::ptr::null_mut(),
            )
        };
        let h_head = mk(cls_static.as_ptr(), "Custom DPI", 16, 10, 352, 24, 0, 0);
        let h_label = mk(cls_static.as_ptr(), label, 16, 38, 352, 20, 0, 0);
        #[allow(clippy::needless_range_loop)]
        let mut quick = [std::ptr::null_mut(); 4];
        for (i, v) in QUICK_VALUES.iter().enumerate() {
            quick[i] = mk(
                cls_button.as_ptr(),
                &v.to_string(),
                16 + i as i32 * 92,
                64,
                84,
                30,
                0,
                QUICK_IDS[i] as usize,
            );
        }
        let h_edit = mk(
            cls_edit.as_ptr(),
            "",
            16,
            104,
            200,
            30,
            (ES_NUMBER as u32) | WS_BORDER | WS_TABSTOP,
            0,
        );
        let h_hint = mk(cls_static.as_ptr(), "", 232, 110, 136, 20, 0, 0);
        let h_ok = mk(
            cls_button.as_ptr(),
            "OK",
            240,
            152,
            64,
            30,
            WS_TABSTOP | BS_DEFPUSHBUTTON,
            IDOK as usize,
        );
        let h_cancel = mk(
            cls_button.as_ptr(),
            "Cancel",
            312,
            152,
            64,
            30,
            WS_TABSTOP,
            IDCANCEL as usize,
        );
        if h_head.is_null()
            || h_label.is_null()
            || h_edit.is_null()
            || h_hint.is_null()
            || h_ok.is_null()
            || h_cancel.is_null()
            || quick.iter().any(|h| h.is_null())
        {
            DestroyWindow(hwnd);
            drop(Box::from_raw(sptr));
            UnregisterClassW(class.as_ptr(), hinstance);
            return None;
        }
        (*sptr).edit = h_edit;
        (*sptr).hint = h_hint;
        SetWindowTextW(h_hint, (*sptr).hint_ok.as_ptr());

        // Segoe UI everywhere; the edit starts selected so typing replaces.
        for h in [h_head, h_label, h_edit, h_hint, h_ok, h_cancel]
            .into_iter()
            .chain(quick.iter().copied())
        {
            SendMessageW(h, WM_SETFONT, (*sptr).font_body as usize, 1);
        }
        SendMessageW(h_head, WM_SETFONT, (*sptr).font_head as usize, 1);
        let cur = w(&current.to_string());
        SetWindowTextW(h_edit, cur.as_ptr());
        SendMessageW(h_edit, EM_SETSEL, usize::MAX, -1);

        // Real size + centring now that the DPI scale is known.
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            ((GetSystemMetrics(SM_CXSCREEN) - px(LW)) / 2).max(0),
            ((GetSystemMetrics(SM_CYSCREEN) - px(LH)) / 2 - 60).max(0),
            px(LW) + 2 * GetSystemMetrics(SM_CXFIXEDFRAME),
            px(LH) + GetSystemMetrics(SM_CYCAPTION) + 2 * GetSystemMetrics(SM_CYFIXEDFRAME),
            SWP_NOZORDER | SWP_NOACTIVATE | 0x0004 /* SWP_NOOWNERZORDER */,
        );
        // Dark title bar on Windows 11 (cosmetic; client stays themed).
        let on: u32 = 1;
        DwmSetWindowAttribute(
            hwnd,
            20,
            &on as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );

        if visible {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
        }
        SetFocus(h_edit);

        let mut msg: MSG = std::mem::zeroed();
        if std::env::var_os("RT_UIDLG_TRACE").is_some() {
            let _ = std::fs::remove_file(std::env::temp_dir().join("rt-uidlg-trace.txt"));
        }
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            trace(&msg);
            // IsDialogMessage gives us Tab/arrow/Enter/Esc navigation and
            // mnemonic handling, but it also swallows mouse messages aimed at
            // child controls (real clicks on OK/Cancel then do nothing while
            // posted WM_COMMANDs still work). Only consult it for
            // non-mouse messages; mouse input goes straight to the controls.
            let mouse = msg.message >= WM_MOUSEFIRST && msg.message <= WM_MOUSELAST;
            if mouse || IsDialogMessageW(hwnd, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if (*sptr).result.is_some() || IsWindow(hwnd) == 0 {
                break;
            }
        }
        let result = (*sptr).result;
        DestroyWindow(hwnd);
        UnregisterClassW(class.as_ptr(), hinstance);
        let st = Box::from_raw(sptr);
        DeleteObject(st.font_body as *mut _);
        DeleteObject(st.font_head as *mut _);
        result
    }
}

/// `--uidlg-selftest`: headless round-trip through the real dialog.
pub fn run_selftest(out_path: Option<String>) -> Result<()> {
    let out_path = out_path.unwrap_or_else(|| {
        std::env::temp_dir()
            .join("rt-uidlg-selftest.txt")
            .to_string_lossy()
            .into_owned()
    });
    let handle =
        std::thread::spawn(|| prompt_u32("Custom DPI", "DPI (50-30000):", 1550, 50, 30_000, false));
    std::thread::sleep(Duration::from_millis(400));
    let ok = drive_selftest();
    let got = handle.join().unwrap_or(None);
    let text = match (ok, got) {
        (true, Some(2400)) => "PASS: dialog accepted 2400 and returned it".to_string(),
        (true, Some(other)) => format!("FAIL: dialog returned {other}, expected 2400"),
        (false, _) => "FAIL: dialog window not found".to_string(),
        (true, None) => "FAIL: dialog closed without a value".to_string(),
    };
    std::fs::write(&out_path, &text).with_context(|| format!("writing {out_path}"))?;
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

/// Hidden dev aid (`--dlg-png`): open the dialog for real, capture its pixels
/// (screen region + PrintWindow) to PNG files while it is open, then cancel.
pub fn debug_shot(path: &str) -> Result<()> {
    let handle =
        std::thread::spawn(|| prompt_u32("Custom DPI", "DPI (50-30000):", 1550, 50, 30_000, true));
    std::thread::sleep(Duration::from_millis(1200));
    unsafe {
        let class = w(CLASS_NAME);
        let hwnd = FindWindowW(class.as_ptr(), std::ptr::null());
        if hwnd.is_null() {
            let _ = handle.join();
            anyhow::bail!("dialog window not found");
        }
        let mut rc: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut rc);
        let (wpx, hpx) = ((rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32);
        println!("window {wpx}x{hpx} at ({},{})", rc.left, rc.top);
        let memdc = {
            let hdc0 = GetDC(std::ptr::null_mut());
            let d = CreateCompatibleDC(hdc0);
            ReleaseDC(std::ptr::null_mut(), hdc0);
            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = wpx as i32;
            bmi.bmiHeader.biHeight = -(hpx as i32);
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(d, &bmi, 0, &mut bits, std::ptr::null_mut(), 0);
            SelectObject(d, dib);
            (d, dib, bits)
        };
        // PrintWindow: the window's own paint, straight from the DWM surface.
        if let Some(f) = user32(b"PrintWindow\0") {
            let f: unsafe extern "system" fn(HWND, *const std::ffi::c_void, u32) -> i32 =
                std::mem::transmute(f);
            f(hwnd, memdc.0 as *const std::ffi::c_void, 2 /* PW_RENDERFULLCONTENT */);
        }
        let src = std::slice::from_raw_parts(memdc.2 as *const u8, (wpx * hpx * 4) as usize);
        let mut rgba = vec![0u8; (wpx * hpx * 4) as usize];
        for (d, s) in rgba.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
            d.copy_from_slice(&[s[2], s[1], s[0], 255]);
        }
        DeleteObject(memdc.1);
        DeleteDC(memdc.0);
        let out = format!("{}.pw.png", path.trim_end_matches(".png"));
        crate::pngw::write(&out, wpx, hpx, &rgba)?;
        println!("wrote {out} ({wpx}x{hpx})");
        PostMessageW(hwnd, WM_COMMAND, IDCANCEL as usize, 0);
    }
    let _ = handle.join();
    Ok(())
}

/// Hidden dev aid (`--dlg-click`): open the dialog visibly, click its OK
/// button with a real synthetic mouse click — the exact path a human uses —
/// and report whether the dialog accepted the click. The posted-WM_COMMAND
/// selftest bypasses the button/click chain, so this closes that gap.
pub fn debug_click(out_path: Option<String>) -> Result<()> {
    let out_path = out_path.unwrap_or_else(|| {
        std::env::temp_dir()
            .join("rt-dlg-click.txt")
            .to_string_lossy()
            .into_owned()
    });
    let handle =
        std::thread::spawn(|| prompt_u32("Custom DPI", "DPI (50-30000):", 1550, 50, 30_000, true));
    std::thread::sleep(Duration::from_millis(800));
    let mut status = "FAIL: dialog window not found".to_string();
    let mut notes: Vec<String> = Vec::new();
    unsafe {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{keybd_event, VK_RETURN};
        let class = w(CLASS_NAME);
        let hwnd = FindWindowW(class.as_ptr(), std::ptr::null());
        if !hwnd.is_null() {
            let cls_button = w("BUTTON");
            let ok_text = w("OK");
            let ok = FindWindowExW(hwnd, std::ptr::null_mut(), cls_button.as_ptr(), ok_text.as_ptr());
            if ok.is_null() {
                status = "FAIL: OK button not found".to_string();
                PostMessageW(hwnd, WM_COMMAND, IDCANCEL as usize, 0);
                let _ = handle.join();
            } else {
                let mut rc: RECT = std::mem::zeroed();
                GetWindowRect(ok, &mut rc);
                let (cx, cy) = ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2);
                let under = WindowFromPoint(windows_sys::Win32::Foundation::POINT { x: cx, y: cy });
                let mut uclass = [0u16; 64];
                let n = if under.is_null() {
                    0
                } else {
                    GetClassNameW(under, uclass.as_mut_ptr(), 63)
                };
                let uclass = String::from_utf16_lossy(&uclass[..n.max(0) as usize]);
                let utext = if under.is_null() {
                    String::new()
                } else {
                    let mut b = [0u16; 64];
                    let n = GetWindowTextW(under, b.as_mut_ptr(), 63);
                    String::from_utf16_lossy(&b[..n.max(0) as usize])
                };
                let mut uparent: HWND = std::mem::zeroed();
                if !under.is_null() {
                    uparent = GetParent(under);
                }
                let fg = GetForegroundWindow();
                notes.push(format!(
                    "ok rect {}x{} at ({cx},{cy}); under: class={uclass} text={utext:?} parent={uparent:?} fg={fg:?} (ok={ok:?}, dialog={hwnd:?})",
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                ));
                SetCursorPos(cx, cy);
                std::thread::sleep(Duration::from_millis(150));
                mouse_event(MOUSEEVENTF_LEFTDOWN, 0, 0, 0, 0);
                mouse_event(MOUSEEVENTF_LEFTUP, 0, 0, 0, 0);
                std::thread::sleep(Duration::from_millis(700));
                if IsWindow(hwnd) == 0 {
                    status = format!(
                        "PASS: real click on OK closed the dialog, returned {:?}",
                        handle.join().unwrap_or(None)
                    );
                } else {
                    let focus = GetFocus();
                    notes.push(format!("still open after mouse click; focus={focus:?}"));
                    // Enter on the focused edit should reach the default
                    // button through IsDialogMessage — same WM_COMMAND path.
                    keybd_event(VK_RETURN as u8, 0, 0, 0);
                    keybd_event(VK_RETURN as u8, 0, 0x0002, 0);
                    std::thread::sleep(Duration::from_millis(700));
                    if IsWindow(hwnd) == 0 {
                        status = format!(
                            "PASS(via Enter): Enter closed the dialog, returned {:?}",
                            handle.join().unwrap_or(None)
                        );
                    } else {
                        status = "FAIL: dialog still open after real click and after Enter".to_string();
                        // Unstick the nested loop so this helper can exit.
                        PostMessageW(hwnd, WM_COMMAND, IDCANCEL as usize, 0);
                        let _ = handle.join();
                    }
                }
            }
        }
        // If the window was never found the helper thread is either finished
        // (creation failed) or wedged; either way don't block: the process
        // exits and takes it with us.
    }
    let text = if notes.is_empty() {
        status.clone()
    } else {
        format!("{status}\n{}", notes.join("\n"))
    };
    std::fs::write(&out_path, &text).with_context(|| format!("writing {out_path}"))?;
    println!("{text}");
    Ok(())
}