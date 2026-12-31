//! razer-tray — lightweight Razer USB HID tray utility for Windows 11.
//!
//! Talks to Razer peripherals directly over USB HID (VID 0x1532).
//! No Synapse, no kernel drivers, no input injection — pure hardware
//! feature-report writes, so it stays anti-cheat safe.

mod caps;
mod config;
mod equalizer;
mod gui;
mod keepalive;
mod pngw;
mod protocol;
mod remap;
mod tray;
mod uidlg;

use anyhow::Result;

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn print_help() {
    println!(
        r#"razer-tray — direct USB HID control of Razer peripherals (no Synapse)

USAGE:
    razer-tray.exe            start the system tray + GUI (applies config on
                              startup). Left-click the tray icon opens the GUI
                              window (sliders + dropdowns for everything);
                              right-click shows the quick menu. With gui = false
                              in config.toml, left-click shows the menu instead.
    razer-tray.exe --probe    enumerate 0x1532 HID interfaces + safe read-only
                              battery/DPI/firmware/polling queries (no writes)
    razer-tray.exe --fxtest [pid]
                              lighting command sweep: reports which effect/
                              brightness commands the firmware accepts
    razer-tray.exe --polltest [pid]
                              polling-rate code sweep: writes each candidate
                              rate code and reads the device back, settling
                              the true code map from evidence (restores 1 kHz)
    razer-tray.exe --apply    one-shot: connect, apply config.toml settings, exit
    razer-tray.exe --help     this help

CONFIG:
    %APPDATA%\razer-tray\config.toml   (created with defaults on first run)

TYPICAL FLOW:
    1. razer-tray.exe --probe     -> note VID:PID + working transaction id
    2. edit config.toml           -> pin PIDs / quirks under [device_overrides]
    3. razer-tray.exe --apply     -> verify settings stick
    4. razer-tray.exe             -> run in tray

TRAY MENU (right-click the icon):
    The menu only offers what the connected devices support: DPI presets up to
    the sensor ceiling, polling rates the firmware accepts, Snap Tap on Huntsman
    V3 Pro keyboards only. Plus battery + status readouts, RGB presets,
    "Refresh device" (re-detect after sleep/wake or unplug),
    "Re-apply settings now", "Start with Windows" toggle,
    "Keep speakers awake" (near-inaudible dither so Razer speakers never
    drop into standby), "Exit"

  CUSTOM DPI:
    Type any value from 50 up to the device's sensor maximum (shown in the
    dialog label). It is applied immediately and saved as the
    startup default (config.toml dpi_preset_default), so it survives restarts
    and "Re-apply settings now". Presets stay one click away.

  HIDDEN DEV FLAGS:
    --uidlg-selftest [file] -> headless dialog smoke test; writes PASS/FAIL
                               (default %TEMP%\rt-uidlg-selftest.txt)
    --batttest              -> battery path diagnostic: connect + read the
                               battery 6x through the tray's own bus path,
                               printing every error verbatim
    --refresh               -> exercise the "Refresh device" path headlessly:
                               drop handles, re-enumerate, read battery back
    --keepalive             -> exercise the "Keep speakers awake" stream:
                               open the default output, dither 3 s, stop

NO POWERSHELL NEEDED: everything above is reachable from the tray menu.
"#
    );
}

/// Per-monitor DPI awareness, set before any window exists so the UI is
/// crisp at 125/150/200 % scaling instead of bitmap-stretched. Falls back to
/// the legacy API on old builds; both are resolved at runtime because this
/// windows-sys version doesn't re-export them.
fn enable_dpi_awareness() {
    unsafe {
        let h = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
        if h.is_null() {
            return;
        }
        if let Some(p) = windows_sys::Win32::System::LibraryLoader::GetProcAddress(
            h,
            b"SetProcessDpiAwarenessContext\0".as_ptr(),
        ) {
            let f: unsafe extern "system" fn(isize) -> i32 = std::mem::transmute(p);
            // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = (DPI_AWARENESS_CONTEXT)-4
            if f(-4) != 0 {
                return;
            }
        }
        if let Some(p) = windows_sys::Win32::System::LibraryLoader::GetProcAddress(
            h,
            b"SetProcessDPIAware\0".as_ptr(),
        ) {
            let f: unsafe extern "system" fn() -> i32 = std::mem::transmute(p);
            f();
        }
    }
}

fn run() -> Result<()> {
    enable_dpi_awareness();
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return Ok(());
    }

    if args.iter().any(|a| a == "--probe") {
        return protocol::run_probe();
    }

    if let Some(i) = args.iter().position(|a| a == "--fxtest") {
        // Optional PID argument (hex, e.g. 0x00C1) targets one device.
        let cfg = config::Config::load()?;
        let pid = args.get(i + 1).and_then(|s| {
            let s = s.trim();
            let s = s
                .strip_prefix("0x")
                .or_else(|| s.strip_prefix("0X"))
                .unwrap_or(s);
            u16::from_str_radix(s, 16).ok()
        });
        for line in protocol::fx_sweep_lines(pid, cfg.crc_from) {
            println!("{line}");
        }
        return Ok(());
    }

    if let Some(i) = args.iter().position(|a| a == "--polltest") {
        // Optional PID argument (hex, e.g. 0x00C1) targets one device.
        let cfg = config::Config::load()?;
        let pid = args.get(i + 1).and_then(|s| {
            let s = s.trim();
            let s = s
                .strip_prefix("0x")
                .or_else(|| s.strip_prefix("0X"))
                .unwrap_or(s);
            u16::from_str_radix(s, 16).ok()
        });
        let bus = protocol::RazerBus::new(&cfg);
        for line in bus.poll_sweep_lines(pid) {
            println!("{line}");
        }
        return Ok(());
    }

    if args.iter().any(|a| a == "--batttest") {
        // Hidden diagnostic: run the tray's exact battery path (bus handles
        // from connect_first) repeatedly and print every error verbatim, so a
        // dead battery readout can be told apart from a dead link.
        let cfg = config::Config::load()?;
        let bus = protocol::RazerBus::new(&cfg);
        match bus.connect_first() {
            Ok(name) => println!("connected: {name}"),
            Err(e) => println!("connect_first FAILED: {e:#}"),
        }
        for i in 0..6 {
            match bus.get_battery() {
                Ok(p) => println!("attempt {}: OK {p}%", i + 1),
                Err(e) => println!("attempt {}: ERR {e:#}", i + 1),
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
        return Ok(());
    }

    // --refresh: exercise the tray's "Refresh device" path headlessly — drop
    // handles, re-enumerate from scratch, read the battery back. Verifies the
    // sleep/wake recovery without clicking the menu.
    if args.iter().any(|a| a == "--refresh") {
        let cfg = config::Config::load()?;
        let bus = protocol::RazerBus::new(&cfg);
        match bus.reconnect() {
            Ok(name) => {
                println!("refresh: reconnected to {name}");
                let list = bus.batteries();
                if list.is_empty() {
                    println!("battery: no device answered");
                } else {
                    for b in &list {
                        match b.pct {
                            Some(p) => println!("battery: {} {}%", b.name, p),
                            None => println!("battery: {} n/a", b.name),
                        }
                    }
                }
            }
            Err(e) => {
                eprintln!("refresh: no device found: {e:#}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }

    // --keepalive: exercise the "Keep speakers awake" stream headlessly —
    // open the default output, run the dither for a few seconds, stop.
    if args.iter().any(|a| a == "--keepalive") {
        let amp = config::Config::load().map(|c| c.keepalive_dither).unwrap_or(2) as f32;
        let ka = keepalive::KeepAlive::start(amp).map_err(anyhow::Error::msg)?;
        println!("keep-alive: default output open, dither running 3 s");
        std::thread::sleep(std::time::Duration::from_secs(3));
        drop(ka);
        println!("keep-alive: stopped cleanly");
        return Ok(());
    }

    if args.iter().any(|a| a == "--guishow") {
        // Hidden dev aid: run the tray normally but pop the GUI window open
        // after a short delay, so its rendering can be inspected / screenshotted.
        std::thread::spawn(|| {
            // The GUI window only exists once the tray thread has finished
            // probing devices; poll for it instead of racing.
            for _ in 0..40 {
                std::thread::sleep(std::time::Duration::from_millis(300));
                if gui::is_open() {
                    gui::request_show();
                    return;
                }
            }
        });
    }

    if args.iter().any(|a| a == "--openconfig") {
        // Hidden diagnostic: run the tray's "Open config.toml" path exactly
        // and print the outcome, so a silent menu failure can be reproduced.
        match config::Config::open_in_editor() {
            Ok(p) => println!("opened {}", p.display()),
            Err(e) => {
                eprintln!("open config failed: {e:#}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }

    if let Some(i) = args.iter().position(|a| a == "--dlg-png") {
        // Hidden dev aid: open the Custom DPI dialog, screenshot it to a PNG
        // and close it again, so the real rendering can be inspected.
        let out = args
            .get(i + 1)
            .filter(|s| !s.starts_with('-'))
            .cloned()
            .unwrap_or_else(|| std::env::temp_dir().join("rt-dlg.png").to_string_lossy().into_owned());
        std::env::set_var("RT_UIDLG_LOG", "1");
        return uidlg::debug_shot(&out);
    }

    if let Some(i) = args.iter().position(|a| a == "--dlg-click") {
        // Hidden dev aid: open the dialog and click OK with a real synthetic
        // mouse click; result goes to a file (default %TEMP%).
        let out = args
            .get(i + 1)
            .filter(|s| !s.starts_with('-'))
            .cloned()
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join("rt-dlg-click.txt")
                    .to_string_lossy()
                    .into_owned()
            });
        return uidlg::debug_click(Some(out));
    }

    if let Some(i) = args.iter().position(|a| a == "--uidlg-selftest") {
        // Hidden dialog smoke test: result goes to a file (default %TEMP%).
        let out = args
            .get(i + 1)
            .filter(|s| !s.starts_with('-'))
            .cloned()
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join("rt-uidlg-selftest.txt")
                    .to_string_lossy()
                    .into_owned()
            });
        return uidlg::run_selftest(Some(out));
    }

    let cfg = config::Config::load()?;

    // Hand the saved side-button remap to the low-level mouse hook so the
    // configured actions are live from the first press — not only after the
    // user touches a dropdown during this session.
    remap::set_settings(&cfg.mouse_back_action, &cfg.mouse_forward_action);

    let bus = protocol::RazerBus::new(&cfg);

    let connected = match bus.connect_first() {
        Ok(name) => {
            println!("connected: {name}");
            true
        }
        Err(e) => {
            eprintln!("warning: {e}");
            false
        }
    };

    if args.iter().any(|a| a == "--apply") {
        for line in protocol::apply_all(&bus, &cfg) {
            println!("{line}");
        }
        return Ok(());
    }

    // Tray mode.
    if cfg.apply_on_startup {
        for line in protocol::apply_all(&bus, &cfg) {
            println!("{line}");
        }
    }

    // Equalizer APO: re-apply the remembered preset so the speaker's EQ always
    // matches the last choice. Best effort — a missing engine or a permissions
    // hiccup must never stop the tray from starting.
    let eq_preset = equalizer::load_active_preset().unwrap_or_else(|| cfg.eq_preset.clone());
    if cfg.apply_on_startup && equalizer::is_ready() {
        if let Err(e) = equalizer::apply_preset(&eq_preset, &cfg.eq_device) {
            eprintln!("EQ startup apply failed: {e:#}");
        }
    }

    // Enforce a single instance: double-clicking the shortcut again while the
    // tray is already running must not stack a second icon.
    {
        use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let name: Vec<u16> = "Local\\razer-tray-single-instance"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            return Ok(()); // existing instance owns the tray icon
        }
        let _hold = mutex; // never CloseHandle: holds the single-instance lock for the process lifetime
    }

    let status = if connected && cfg.apply_on_startup {
        "settings applied on startup".to_string()
    } else if connected {
        "ready".to_string()
    } else {
        "no device connected — plug in a Razer device".to_string()
    };

    // Capability snapshot for menu gating — sections only appear for options
    // the connected devices actually support.
    let caps = bus.action_caps();

    let state = tray::AppState {
        device_name: bus.device_name(),
        active_dpi: if connected && cfg.apply_on_startup {
            Some(cfg.dpi_preset_default)
        } else {
            None
        },
        active_poll: if connected && cfg.apply_on_startup {
            Some(cfg.polling_rate_hz)
        } else {
            None
        },
        active_rgb: if connected && cfg.apply_on_startup {
            Some(cfg.rgb_mode)
        } else {
            None
        },
        supported_fx: None, // queried in tray::run once the bus is live
        snap_tap: cfg.snap_tap,
        dpi_caps: caps.dpi,
        poll_caps: caps.polling,
        snap_caps: caps.snap,
        battery: None,
        batteries: Vec::new(),
        startup: config::startup_enabled(),
        keep_awake: false, // tray::run starts the stream when config says so
        keepalive: None,
        active_eq: eq_preset,
        eq_ready: equalizer::is_ready(),
        status,
        bus,
        cfg,
    };

    // Detach from the console so the tray runs with no visible window.
    unsafe { windows_sys::Win32::System::Console::FreeConsole() };

    // Low-level mouse hook for the side-button remap, installed once here so it
    // also works when the GUI is off (tray-only mode). The GUI no longer
    // installs its own copy.
    let _ = remap::install();

    tray::run(state)
}