//! Native Windows system tray (tray-icon / muda). No window, no WebView,
//! no background services — just a notify icon + context menu on a Win32
//! message loop.

use anyhow::Result;
use std::time::{Duration, Instant};
use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::UI::Controls::Dialogs::{
    ChooseColorW, CHOOSECOLORW, CC_FULLOPEN, CC_RGBINIT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, WM_QUIT,
};

use crate::caps::DeviceCaps;
use crate::config::{self, Config, RgbMode};
use crate::equalizer;
use crate::remap;
use crate::protocol::{apply_all, DeviceBattery, RazerBus};
use crate::uidlg;

pub const DPI_PRESETS: [u32; 5] = [800, 1200, 1550, 1600, 3200];
pub const POLL_RATES: [u32; 6] = [125, 500, 1000, 2000, 4000, 8000];

/// Menu item ids (muda 0.22 uses string ids). DPI/polling ids embed the value
/// ("dpi-1600", "poll-4000") — sections shrink to only what the connected
/// device supports, and handlers parse the value back out of the id.
const ID_DPI_PREFIX: &str = "dpi-";
const ID_DPI_CUSTOM: &str = "dpi-custom";
const ID_POLL_PREFIX: &str = "poll-";
/// RGB effect menu items in display order. The effect id (firmware 0F:02
/// code) drives the "unsupported effect" greying-out from the firmware's
/// supported-effects list.
pub(crate) const RGB_MODES: [RgbMode; 9] = [
    RgbMode::Static,
    RgbMode::Breathing,
    RgbMode::Spectrum,
    RgbMode::Wave,
    RgbMode::Reactive,
    RgbMode::Ripple,
    RgbMode::Starlight,
    RgbMode::Fire,
    RgbMode::Off,
];
pub(crate) const ID_RGB: [&str; 9] = [
    "rgb-static",
    "rgb-breathing",
    "rgb-spectrum",
    "rgb-wave",
    "rgb-reactive",
    "rgb-ripple",
    "rgb-starlight",
    "rgb-fire",
    "rgb-off",
];
/// Static-colour picker item inside the Lighting submenu.
const ID_RGB_COLOR: &str = "rgb-color";
const ID_SNAP: &str = "snap-tap";
/// Equalizer preset menu items are ids "eq-<preset-id>" (see equalizer::PRESETS).
const ID_EQ_PREFIX: &str = "eq-";
const ID_REAPPLY: &str = "reapply";
/// "Refresh device": drop stale HID handles and re-enumerate — the fix for
/// sleep/wake (or surprise removal) leaving the old handles dead, which used
/// to require an app restart.
const ID_REFRESH: &str = "refresh";
const ID_STARTUP: &str = "startup";
/// "Keep speakers awake": dither stream that holds the default output (and
/// the speakers' standby detector) active — see src/keepalive.rs.
const ID_KEEPALIVE: &str = "keepalive";
const ID_EXIT: &str = "exit";

pub struct AppState {
    pub bus: RazerBus,
    pub cfg: Config,
    pub device_name: String,
    pub active_dpi: Option<u32>,
    pub active_poll: Option<u32>,
    pub active_rgb: Option<RgbMode>,
    /// Effect ids the keyboard firmware reports as supported (0F:80/0F:81
    /// query). None = query unanswered; every menu item stays enabled.
    pub supported_fx: Option<Vec<u8>>,
    /// Snap Tap toggle state (session — the command writes RAM only).
    pub snap_tap: bool,
    /// Capabilities of the connected device that would handle each action
    /// (refreshed at startup + on "Re-apply"). `None` = no connected device
    /// supports it, so the menu hides that whole section — an option is never
    /// offered if it would fail.
    pub dpi_caps: Option<DeviceCaps>,
    pub poll_caps: Option<DeviceCaps>,
    pub snap_caps: Option<DeviceCaps>,
    pub battery: Option<u8>,
    /// Per-device battery readings from the last pass (menu readout).
    /// Empty until the first successful poll.
    pub batteries: Vec<DeviceBattery>,
    /// "Start with Windows" registry state (shown as a check in the menu).
    pub startup: bool,
    /// "Keep speakers awake" toggle state (persisted in config.toml).
    pub keep_awake: bool,
    /// Running keep-alive stream; `Some` while the toggle is on.
    pub keepalive: Option<crate::keepalive::KeepAlive>,
    /// Active Equalizer APO preset id (mirrors `cfg.eq_preset`).
    pub active_eq: String,
    /// Whether the Equalizer APO base config is in place (engine installed and
    /// `config.txt` written, so the live-reload watch is armed). Gates the EQ
    /// submenu: presets stay greyed out until EQ can actually apply.
    pub eq_ready: bool,
    /// Last action result, shown in the menu's Status line so a click that
    /// failed is never silent.
    pub status: String,
}

/// The Razer-snake tray icon baked into the binary (32x32 RGBA, produced from
/// assets/razer-snake-256.png). Static, like the official Razer apps: battery
/// levels live in the menu + tooltip, keeping the tray slot clean.
const TRAY_ICON_RGBA: &[u8] = include_bytes!("../assets/tray_icon.rgba");

fn tray_icon() -> Icon {
    Icon::from_rgba(TRAY_ICON_RGBA.to_vec(), 32, 32).expect("valid tray icon")
}

fn device_label(state: &AppState) -> String {
    if state.device_name == "no device" {
        "Device: NONE CONNECTED".to_string()
    } else {
        format!("Device: {}", state.device_name)
    }
}

pub(crate) fn battery_label(state: &AppState) -> String {
    // Prefer the per-device pass: one entry per device that answered the
    // battery query ("Battery: Viper V3 Pro 97% · Huntsman V3 Pro TKL 85%").
    let readouts: Vec<String> = state
        .batteries
        .iter()
        .filter_map(|b| b.pct.map(|p| format!("{} {p}%", short_name(b.name))))
        .collect();
    if !readouts.is_empty() {
        return format!("Battery: {}", readouts.join(" · "));
    }
    match state.battery {
        Some(p) => format!("Battery: {p}%"),
        None => "Battery: n/a".to_string(),
    }
}

/// "Razer Viper V3 Pro" → "Viper V3 Pro" for the compact menu line.
fn short_name(name: &str) -> &str {
    name.strip_prefix("Razer ").unwrap_or(name)
}

/// Item label inside the Lighting submenu (the submenu title already says
/// "Lighting", so no "RGB: " prefix). Firmware-unsupported effects are marked.
fn rgb_mode_label(state: &AppState, mode: RgbMode) -> String {
    let name = match mode {
        RgbMode::Static => format!("Static ({})", state.cfg.rgb_color),
        RgbMode::Breathing => "Breathing".to_string(),
        RgbMode::Spectrum => "Spectrum Cycle".to_string(),
        RgbMode::Wave => "Wave".to_string(),
        RgbMode::Reactive => "Reactive (key press)".to_string(),
        RgbMode::Ripple => "Ripple (key press)".to_string(),
        RgbMode::Starlight => "Starlight".to_string(),
        RgbMode::Fire => "Fire".to_string(),
        RgbMode::Off => "Off".to_string(),
    };
    match &state.supported_fx {
        Some(list) if !list.contains(&mode.fx_id()) && mode != RgbMode::Off => {
            format!("{name}  [not supported]")
        }
        _ => name,
    }
}

/// Disabled header line at the top of the Lighting submenu: what is lit right
/// now, so the submenu tells the whole story on its own.
fn rgb_header_label(state: &AppState) -> String {
    let mode = state.active_rgb.unwrap_or(state.cfg.rgb_mode);
    format!("Effect: {}", rgb_mode_label(state, mode))
}

/// Native Win32 colour picker (comdlg32 `ChooseColorW`); returns "#RRGGBB".
/// `CC_FULLOPEN` opens the full dialog (basic swatches + custom area),
/// `CC_RGBINIT` seeds it with the current colour.
fn pick_color(r: u8, g: u8, b: u8) -> Option<String> {
    let mut cust = [0u32; 16]; // custom-colour slots the dialog may write to
    let mut cc: CHOOSECOLORW = unsafe { std::mem::zeroed() };
    cc.lStructSize = std::mem::size_of::<CHOOSECOLORW>() as u32;
    cc.rgbResult = (b as u32) << 16 | (g as u32) << 8 | r as u32; // COLORREF = 0x00BBGGRR
    cc.lpCustColors = cust.as_mut_ptr();
    cc.Flags = CC_RGBINIT | CC_FULLOPEN;
    if unsafe { ChooseColorW(&mut cc) } == 0 {
        return None; // dialog cancelled
    }
    let rgb = cc.rgbResult;
    Some(format!(
        "#{:02X}{:02X}{:02X}",
        rgb & 0xFF,
        (rgb >> 8) & 0xFF,
        (rgb >> 16) & 0xFF
    ))
}

/// Read-only status line shown at the top of the Equalizer submenu.
fn eq_status_label(state: &AppState) -> String {
    if state.eq_ready {
        match equalizer::preset_by_id(&state.active_eq) {
            Some(p) => format!("Equalizer APO ready — active: {}", p.label),
            None => "Equalizer APO ready".to_string(),
        }
    } else {
        "Equalizer APO not set up — run the Snake installer".to_string()
    }
}

/// Live handles to the menu items, so updates edit items in place instead of
/// replacing the whole menu (replacing it re-subclasses the tray window and
/// was the source of flaky menu behaviour).
struct MenuHandles {
    device: MenuItem,
    battery: MenuItem,
    status: MenuItem,
    /// (value, item) pairs — the menu only contains values the device supports.
    dpi: Vec<(u32, CheckMenuItem)>,
    poll: Vec<(u32, CheckMenuItem)>,
    /// Disabled header line inside the Lighting submenu (active effect).
    rgb_header: MenuItem,
    rgb: [CheckMenuItem; 9],
    /// None when no connected keyboard supports Snap Tap (item not shown).
    snap: Option<CheckMenuItem>,
    /// Disabled status line inside the Equalizer submenu (engine readiness).
    eq_status: MenuItem,
    /// One check item per equalizer preset, in `equalizer::PRESETS` order.
    eq: Vec<CheckMenuItem>,
    startup: CheckMenuItem,
    keepalive: CheckMenuItem,
}

fn build_menu(state: &AppState) -> (Menu, MenuHandles) {
    let menu = Menu::new();

    // Status lines (disabled, read-only)
    let device = MenuItem::new(device_label(state), false, None);
    menu.append(&device).ok();

    let battery = MenuItem::new(battery_label(state), false, None);
    menu.append(&battery).ok();

    let status = MenuItem::new(format!("Status: {}", state.status), false, None);
    menu.append(&status).ok();

    // DPI section — only for devices with a sensor. Presets above the sensor
    // ceiling are hidden, never offered-and-failed; "Custom DPI…" remembers
    // the value as the startup default.
    let mut dpi: Vec<(u32, CheckMenuItem)> = Vec::new();
    if let Some(c) = state.dpi_caps {
        menu.append(&PredefinedMenuItem::separator()).ok();
        for &preset in DPI_PRESETS.iter().filter(|d| **d <= c.max_dpi) {
            let item = CheckMenuItem::with_id(
                format!("{ID_DPI_PREFIX}{preset}"),
                format!("{preset} DPI"),
                true,
                state.active_dpi == Some(preset),
                None,
            );
            menu.append(&item).ok();
            dpi.push((preset, item));
        }
        let dpi_custom = MenuItem::with_id(ID_DPI_CUSTOM, "Custom DPI…", true, None);
        menu.append(&dpi_custom).ok();
    }

    // Polling section — only rates this device's firmware actually accepts.
    let mut poll: Vec<(u32, CheckMenuItem)> = Vec::new();
    if let Some(c) = state.poll_caps {
        let rates: Vec<u32> = POLL_RATES
            .iter()
            .copied()
            .filter(|hz| c.polling.contains(hz))
            .collect();
        if !rates.is_empty() {
            menu.append(&PredefinedMenuItem::separator()).ok();
            for hz in rates {
                let item = CheckMenuItem::with_id(
                    format!("{ID_POLL_PREFIX}{hz}"),
                    format!("{hz} Hz"),
                    true,
                    state.active_poll == Some(hz),
                    None,
                );
                menu.append(&item).ok();
                poll.push((hz, item));
            }
        }
    }

    // Lighting submenu — the nine effect toggles plus the static-colour picker,
    // tucked away like the Equalizer presets so the top level stays short.
    // Firmware-unsupported effects are disabled inside.
    menu.append(&PredefinedMenuItem::separator()).ok();
    let rgb_header = MenuItem::new(rgb_header_label(state), false, None);
    let rgb_submenu = Submenu::new("Lighting", true);
    rgb_submenu.append(&rgb_header).ok();
    let rgb: [CheckMenuItem; 9] = std::array::from_fn(|i| {
        CheckMenuItem::with_id(
            ID_RGB[i],
            rgb_mode_label(state, RGB_MODES[i]),
            true,
            state.active_rgb == Some(RGB_MODES[i]),
            None,
        )
    });
    for (i, item) in rgb.iter().enumerate() {
        if let Some(list) = &state.supported_fx {
            if RGB_MODES[i] != RgbMode::Off && !list.contains(&RGB_MODES[i].fx_id()) {
                item.set_enabled(false);
            }
        }
        rgb_submenu.append(item).ok();
    }
    rgb_submenu.append(&PredefinedMenuItem::separator()).ok();
    let rgb_color = MenuItem::with_id(ID_RGB_COLOR, "Static color…", true, None);
    rgb_submenu.append(&rgb_color).ok();
    menu.append(&rgb_submenu).ok();

    // Snap Tap — only shown when a connected keyboard's firmware supports it
    // (Huntsman V3 Pro family). Community command, RAM-only.
    let mut snap: Option<CheckMenuItem> = None;
    if state.snap_caps.is_some() {
        menu.append(&PredefinedMenuItem::separator()).ok();
        let item = CheckMenuItem::with_id(
            ID_SNAP,
            "Snap Tap (A/D last input wins)",
            true,
            state.snap_tap,
            None,
        );
        menu.append(&item).ok();
        snap = Some(item);
    }

    menu.append(&PredefinedMenuItem::separator()).ok();

    // Equalizer APO submenu — real system-wide EQ for the Razer speaker (no
    // Synapse). Presets grey out until the audio engine is installed.
    let eq_status = MenuItem::new(eq_status_label(state), false, None);
    let eq_submenu = Submenu::new("Equalizer", true);
    eq_submenu.append(&eq_status).ok();
    let eq: Vec<CheckMenuItem> = equalizer::PRESETS
        .iter()
        .map(|p| {
            CheckMenuItem::with_id(
                format!("{ID_EQ_PREFIX}{}", p.id),
                p.label,
                true,
                state.active_eq == p.id,
                None,
            )
        })
        .collect();
    for item in eq.iter() {
        if !state.eq_ready {
            item.set_enabled(false);
        }
        eq_submenu.append(item).ok();
    }
    menu.append(&eq_submenu).ok();

    menu.append(&PredefinedMenuItem::separator()).ok();

    let reapply = MenuItem::with_id(ID_REAPPLY, "Re-apply settings now", true, None);
    menu.append(&reapply).ok();
    let refresh = MenuItem::with_id(ID_REFRESH, "Refresh device", true, None);
    menu.append(&refresh).ok();
    let startup = CheckMenuItem::with_id(ID_STARTUP, "Start with Windows", true, state.startup, None);
    menu.append(&startup).ok();
    let keepalive = CheckMenuItem::with_id(
        ID_KEEPALIVE,
        "Keep speakers awake",
        true,
        state.keep_awake,
        None,
    );
    menu.append(&keepalive).ok();

    menu.append(&PredefinedMenuItem::separator()).ok();
    let exit = MenuItem::with_id(ID_EXIT, "Exit", true, None);
    menu.append(&exit).ok();

    (
        menu,
        MenuHandles {
            device,
            battery,
            status,
            dpi,
            poll,
            rgb_header,
            rgb,
            snap,
            eq_status,
            eq,
            startup,
            keepalive,
        },
    )
}

fn update_menu(h: &MenuHandles, state: &AppState) {
    h.device.set_text(device_label(state));
    h.battery.set_text(battery_label(state));
    h.status.set_text(format!("Status: {}", state.status));
    for (v, item) in &h.dpi {
        item.set_checked(state.active_dpi == Some(*v));
    }
    for (v, item) in &h.poll {
        item.set_checked(state.active_poll == Some(*v));
    }
    h.rgb_header.set_text(rgb_header_label(state));
    for (i, mode) in RGB_MODES.iter().enumerate() {
        h.rgb[i].set_text(rgb_mode_label(state, *mode));
        h.rgb[i].set_checked(state.active_rgb == Some(*mode));
        // Grey out effects the firmware says it doesn't implement.
        let supported = match &state.supported_fx {
            Some(list) => *mode == RgbMode::Off || list.contains(&mode.fx_id()),
            None => true,
        };
        h.rgb[i].set_enabled(supported);
    }
    if let Some(s) = &h.snap {
        s.set_checked(state.snap_tap);
    }
    // Equalizer submenu: readiness line, per-preset enabled state + check.
    h.eq_status.set_text(eq_status_label(state));
    for (i, p) in equalizer::PRESETS.iter().enumerate() {
        if let Some(item) = h.eq.get(i) {
            item.set_enabled(state.eq_ready);
            item.set_checked(state.active_eq == p.id);
        }
    }
    h.keepalive.set_checked(state.keep_awake);
}

/// Hover tooltip: the full readout (battery, DPI, polling) — the icon itself
/// only carries the battery % so it stays readable at taskbar size.
fn refresh_tooltip(tray: &TrayIcon, state: &AppState) {
    let name = if state.device_name == "no device" {
        "no device".to_string()
    } else {
        state.device_name.clone()
    };
    let bat = state.battery.map_or("n/a".to_string(), |b| format!("{b}%"));
    let dpi = state.active_dpi.map_or("n/a".to_string(), |d| format!("{d}"));
    let poll = state
        .active_poll
        .map_or("n/a".to_string(), |h| format!("{h} Hz"));
    let tip = format!(
        "Snake — {name}\nBattery {bat}  ·  DPI {dpi}  ·  Polling {poll}"
    );
    let _ = tray.set_tooltip(Some(tip));
}

/// Refresh the capability snapshot after the connected device set may have
/// changed (startup + "Re-apply settings now").
fn refresh_caps(state: &mut AppState) {
    let caps = state.bus.action_caps();
    state.dpi_caps = caps.dpi;
    state.poll_caps = caps.polling;
    state.snap_caps = caps.snap;
}

/// Retry gap for the silent-link self-heal in [`battery_tick`]: long enough
/// to never storm a sleeping device, short enough that a mouse which wakes a
/// few seconds after the PC comes back is picked up without a manual action.
const HEAL_RETRY: Duration = Duration::from_secs(10);

fn battery_tick(state: &mut AppState, last_heal: &mut Instant) {
    if state.cfg.battery_poll_secs == 0 {
        return;
    }
    if state.bus.connected() {
        // One pass queries every connected device (RazerBus::batteries).
        let list = state.bus.batteries();
        if let Some(p) = list.iter().find_map(|b| b.pct) {
            state.batteries = list;
            state.battery = Some(p);
            return;
        }
        // Connected but silent (sleeping, or dead handles after sleep/wake):
        // fall through to the n/a readout + heal pass.
        state.batteries = list;
    } else {
        // Unplugged, or nothing was connected at startup: the readout must
        // show n/a, never a stale percentage.
        state.batteries = Vec::new();
    }
    state.battery = None;
    // Sleep/wake, USB selective suspend or a dongle re-pair can leave handles
    // that fail forever; drop them and re-enumerate on a throttle. The old
    // one-shot attempt fired only on a readings→silence transition, so a
    // device still asleep at that moment was never re-healed afterwards —
    // which is exactly the "dead until restart" case after waking the PC.
    if last_heal.elapsed() >= HEAL_RETRY {
        *last_heal = Instant::now();
        if state.bus.reconnect().is_ok() {
            let list = state.bus.batteries();
            if let Some(p) = list.iter().find_map(|b| b.pct) {
                state.batteries = list;
                state.battery = Some(p);
            }
        }
    }
}

/// Run the tray: builds the icon + menu, then pumps Win32 messages on the
/// calling thread (required by tray-icon on Windows). Returns only on Exit.
pub fn run(mut state: AppState) -> Result<()> {
    // Ask the firmware which lighting effects it implements (0F:80/0F:81) so
    // the menu can grey out the rest. Best effort: a failed query leaves all
    // items enabled.
    if state.bus.connected() {
        state.supported_fx = state.bus.supported_fx();
    }

    // Keep speakers awake: start the dither stream when the config has it on,
    // so the menu checkmark is right from the first frame.
    if state.cfg.keep_speakers_awake {
        match crate::keepalive::KeepAlive::start(state.cfg.keepalive_dither as f32) {
            Ok(k) => {
                state.keepalive = Some(k);
                state.keep_awake = true;
            }
            Err(e) => eprintln!("keep-alive not started: {e}"),
        }
    }

    crate::gui::init_channel();
    if state.cfg.gui {
        crate::gui::spawn();
        TrayIconEvent::set_event_handler(Some(|ev| {
            if let TrayIconEvent::Click {
                button,
                button_state,
                ..
            } = ev
            {
                if button == MouseButton::Left && button_state == MouseButtonState::Down {
                    crate::gui::request_show();
                }
            }
        }));
    }
    crate::gui::publish(&state);

    let (menu, mut handles) = build_menu(&state);
    let tray = TrayIconBuilder::new()
        .with_icon(tray_icon())
        .with_tooltip("razer-tray")
        .with_menu_on_left_click(!state.cfg.gui)
        .with_menu(Box::new(menu))
        .build()?;
    refresh_tooltip(&tray, &state);

    let poll_interval = Duration::from_secs(state.cfg.battery_poll_secs.max(1) as u64);
    let mut last_battery = Instant::now() - poll_interval; // read once at start
    // Start "due" so the very first silent tick may self-heal immediately.
    let mut last_heal = Instant::now() - HEAL_RETRY;
    battery_tick(&mut state, &mut last_heal);
    update_menu(&handles, &state);
    refresh_tooltip(&tray, &state);

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    'main: loop {
        // 1) Menu clicks. muda delivers these synchronously while dispatching,
        //    so they are already in the channel by the time we get here.
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            let id: &str = ev.id().as_ref();
            if !handle_action(&mut state, &tray, &mut handles, &mut last_heal, id) {
                break 'main;
            }
            update_menu(&handles, &state);
            refresh_tooltip(&tray, &state);
            crate::gui::publish(&state);
        }
        // Commands from the GUI window reuse the menu's ids.
        for id in crate::gui::take_commands() {
            if !handle_action(&mut state, &tray, &mut handles, &mut last_heal, &id) {
                break 'main;
            }
            update_menu(&handles, &state);
            refresh_tooltip(&tray, &state);
            crate::gui::publish(&state);
        }


        // 2) Pump every pending window message with NO message filter.
        //    (The previous GetMessageW(msg, _, 0, 250) call treated 250 as a
        //    timeout, but those args are actually min/max message filters —
        //    WM_COMMAND (273) and the tray callback (6002) never got
        //    dispatched, so menu clicks were silently dropped.)
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if msg.message == WM_QUIT {
                break 'main;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // 3) Battery polling + a short nap (50 ms wake cost is negligible).
        if last_battery.elapsed() >= poll_interval {
            battery_tick(&mut state, &mut last_heal);
            update_menu(&handles, &state);
            refresh_tooltip(&tray, &state);
            crate::gui::publish(&state);
            last_battery = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Dropping the tray icon removes it from the notification area cleanly;
    // the HID handle is released when AppState (and its Mutex<BusInner>) drops.
    drop(tray);
    Ok(())
}

fn handle_action(
    state: &mut AppState,
    tray: &TrayIcon,
    handles: &mut MenuHandles,
    last_heal: &mut Instant,
    id: &str,
) -> bool {
            if id == ID_EXIT {
                return false;
            } else if let Some(v) = id.strip_prefix(ID_DPI_PREFIX).and_then(|s| s.parse::<u32>().ok()) {
                // Belt-and-braces: the menu already hides presets above the
                // sensor ceiling; refuse anything outside it anyway.
                match state.dpi_caps {
                    Some(c) if v <= c.max_dpi => {
                        state.status = match state.bus.set_dpi(v) {
                            Ok(()) => {
                                state.active_dpi = Some(v);
                                format!("set {v} DPI")
                            }
                            Err(e) => format!("set DPI failed: {e}"),
                        };
                    }
                    _ => state.status = format!("{v} DPI not supported by this device"),
                }
            } else if id == ID_DPI_CUSTOM {
                // Custom DPI: native input dialog, then apply + remember it.
                // Range follows the connected sensor's ceiling (the item only
                // shows for DPI-capable devices).
                let max = state.dpi_caps.map_or(30_000, |c| c.max_dpi);
                let initial = state
                    .active_dpi
                    .unwrap_or(state.cfg.dpi_preset_default)
                    .min(max);
                if let Some(v) = uidlg::prompt_u32(
                    "Custom DPI",
                    &format!("DPI (50-{max}):"),
                    initial,
                    50,
                    max,
                    true,
                ) {
                    state.status = match state.bus.set_dpi(v) {
                        Ok(()) => {
                            state.active_dpi = Some(v);
                            // Persist as the startup default (in-place line edit,
                            // keeps the user's config comments intact).
                            match state.cfg.save_dpi_default(v) {
                                Ok(()) => format!("set {v} DPI (saved as startup default)"),
                                Err(e) => {
                                    format!("set {v} DPI (note: could not save default: {e})")
                                }
                            }
                        }
                        Err(e) => format!("set DPI failed: {e}"),
                    };
                }
            } else if let Some(hz) = id
                .strip_prefix(ID_POLL_PREFIX)
                .and_then(|s| s.parse::<u32>().ok())
            {
                // Belt-and-braces: refuse rates the device firmware doesn't accept.
                match state.poll_caps {
                    Some(c) if c.polling.contains(&hz) => {
                        state.status = match state.bus.set_polling(hz) {
                            Ok(()) => {
                                // Read-back: firmware can silently refuse rates
                                // the active link can't carry (wired or charging
                                // caps at 1 kHz) — report what the device says,
                                // not what was asked.
                                match state.bus.get_polling() {
                                    Ok(actual) if actual != hz => {
                                        state.active_poll = Some(actual);
                                        format!(
                                            "requested {hz} Hz — device reports {actual} Hz (firmware or link did not apply it)"
                                        )
                                    }
                                    Ok(actual) => {
                                        state.active_poll = Some(actual);
                                        if hz >= 8000 {
                                            // The device confirms and stores the 8k
                                            // code, but the radio side can still cap
                                            // the real rate (older dongle firmware
                                            // tops out at 4k, wireless power saving,
                                            // interference). Say so, so a lower
                                            // tester reading isn't read as an app bug.
                                            format!(
                                                "set {hz} Hz (device confirmed) — actual radio rate can still be capped by dongle firmware, power saving or interference"
                                            )
                                        } else {
                                            format!("set {hz} Hz (verified)")
                                        }
                                    }
                                    Err(_) => {
                                        state.active_poll = Some(hz);
                                        format!("set {hz} Hz")
                                    }
                                }
                            }
                            Err(e) => format!("set polling failed: {e}"),
                        };
                    }
                    _ => state.status = format!("{hz} Hz not supported by this device"),
                }
                // Hyper-polling can feel laggy/drift-y in some games and
                // desktop apps; say the safe rate is one click away.
                if hz > 1000
                    && !state.status.contains("failed")
                    && !state.status.contains("not supported")
                {
                    state.status
                        .push_str(" — if the pointer ever feels laggy or drifts, 1000 Hz is the safe choice");
                }
            } else if id == ID_RGB_COLOR {
                // Static colour: native Win32 picker, remembered in the config,
                // and re-lit immediately when Static is the live effect.
                let (r, g, b) = state.cfg.rgb_color_bytes();
                if let Some(hex) = pick_color(r, g, b) {
                    let saved = match state.cfg.save_rgb_color(&hex) {
                        Ok(()) => String::new(),
                        Err(e) => format!(" (config not saved: {e})"),
                    };
                    state.status = if state.active_rgb == Some(RgbMode::Static) {
                        let (r2, g2, b2) = state.cfg.rgb_color_bytes();
                        match state.bus.set_rgb_mode(RgbMode::Static, [r2, g2, b2]) {
                            Ok(()) => format!("static colour {hex}{saved}"),
                            Err(e) => format!("set RGB failed: {e}"),
                        }
                    } else {
                        format!("static colour {hex}{saved} — applies when Static is selected")
                    };
                }
            } else if let Some(idx) = ID_RGB.iter().position(|s| *s == id) {
                let mode = RGB_MODES[idx];
                let (r, g, b) = state.cfg.rgb_color_bytes();
                let res = state.bus.set_rgb_mode(mode, [r, g, b]);
                state.status = match res {
                    Ok(()) => {
                        state.active_rgb = Some(mode);
                        // Remember the effect as the startup default so a
                        // restart doesn't drop back to the file default.
                        let saved = match state.cfg.save_rgb_mode(mode) {
                            Ok(()) => String::new(),
                            Err(e) => format!(" (config not saved: {e})"),
                        };
                        format!("RGB set to {}{saved}", mode.as_str())
                    }
                    Err(e) => format!("set RGB failed: {e}"),
                };
            } else if id == ID_SNAP {
                let want = !state.snap_tap;
                state.status = match state.bus.set_snap_tap(want) {
                    Ok(()) => {
                        state.snap_tap = want;
                        if want {
                            "Snap Tap ON (A/D) — if nothing changes, toggle with FN + Left Shift".into()
                        } else {
                            "Snap Tap OFF".into()
                        }
                    }
                    Err(e) => {
                        format!("Snap Tap change failed: {e} — onboard toggle: FN + Left Shift")
                    }
                };
            } else if let Some(v) = id.strip_prefix("bright-").and_then(|s| s.parse::<u8>().ok()) {
                // Brightness slider from the GUI: apply + remember.
                state.status = match state.bus.set_brightness(v) {
                    Ok(()) => {
                        let _ = state.cfg.save_rgb_brightness(v);
                        format!("brightness {v}%")
                    }
                    Err(e) => format!("set brightness failed: {e}"),
                };
            } else if let Some(hex) = id.strip_prefix("color-") {
                // Colour picked inside the GUI window.
                let saved = match state.cfg.save_rgb_color(hex) {
                    Ok(()) => String::new(),
                    Err(e) => format!(" (config not saved: {e})"),
                };
                state.status = if state.active_rgb == Some(RgbMode::Static) {
                    let (r2, g2, b2) = state.cfg.rgb_color_bytes();
                    match state.bus.set_rgb_mode(RgbMode::Static, [r2, g2, b2]) {
                        Ok(()) => format!("static colour {hex}{saved}"),
                        Err(e) => format!("set RGB failed: {e}"),
                    }
                } else {
                    format!("static colour {hex}{saved} — applies when Static is selected")
                };
            } else if let Some(on) = id.strip_prefix("dark-").map(|s| s == "on") {
                // GUI dark-mode checkbox: the GUI already repainted itself;
                // persist the choice so the next launch matches.
                let saved = match state.cfg.save_dark(on) {
                    Ok(()) => String::new(),
                    Err(e) => format!(" (config not saved: {e})"),
                };
                state.status = format!("dark mode {}", if on { "on" } else { "off" });
                if !saved.is_empty() {
                    state.status.push_str(&saved);
                }
            } else if let Some(a) = id.strip_prefix("remap-back-") {
                eprintln!("remap cmd: back -> {a}");
                if remap::valid(a) {
                    remap::set_settings(a, &state.cfg.mouse_forward_action);
                    let fwd = state.cfg.mouse_forward_action.clone();
                    let res = state.cfg.save_remap(a, &fwd);
                    state.status = match res {
                        Ok(()) => format!("Back button -> {}", remap::label(a)),
                        Err(e) => format!("remap failed: {e}"),
                    };
                }
            } else if let Some(a) = id.strip_prefix("remap-fwd-") {
                eprintln!("remap cmd: forward -> {a}");
                if remap::valid(a) {
                    remap::set_settings(&state.cfg.mouse_back_action, a);
                    let bk = state.cfg.mouse_back_action.clone();
                    let res = state.cfg.save_remap(&bk, a);
                    state.status = match res {
                        Ok(()) => format!("Forward button -> {}", remap::label(a)),
                        Err(e) => format!("remap failed: {e}"),
                    };
                }
            } else if let Some(preset_id) = id.strip_prefix(ID_EQ_PREFIX) {
                // Equalizer preset: write preset.txt + bump the reload watch.
                state.status = match equalizer::apply_preset(preset_id, &state.cfg.eq_device) {
                    Ok(()) => {
                        state.active_eq = preset_id.to_string();
                        let _ = equalizer::save_active_preset(preset_id);
                        match equalizer::preset_by_id(preset_id) {
                            Some(p) => format!("EQ: {} applied to {}", p.label, state.cfg.eq_device),
                            None => format!("EQ preset '{preset_id}' applied"),
                        }
                    }
                    Err(e) => format!("EQ change failed: {e}"),
                };
            } else if id == ID_REAPPLY {
                // Reconnect if the device was unplugged, then apply. The device
                // set may have changed (hotplug), so refresh the capability
                // snapshot and rebuild the menu: sections must match what is
                // connected NOW, not what was connected at startup.
                // reconnect(), not connect_first(): the early return would
                // keep handles that died with an unplug/re-enumeration.
                match state.bus.reconnect() {
                    Ok(name) => {
                        state.device_name = name;
                        state.supported_fx = state.bus.supported_fx();
                        refresh_caps(state);
                        let log = apply_all(&state.bus, &state.cfg);
                        state.status = format!("applied {} step(s)", log.len());
                        state.active_dpi = Some(state.cfg.dpi_preset_default);
                        state.active_poll = Some(state.cfg.polling_rate_hz);
                        state.active_rgb = Some(state.cfg.rgb_mode);
                        let (new_menu, new_handles) = build_menu(&state);
                        tray.set_menu(Some(Box::new(new_menu)));
                        *handles = new_handles;
                    }
                    Err(e) => state.status = format!("reconnect failed: {e}"),
                }
            } else if id == ID_REFRESH {
                // Sleep/wake (or a surprise unplug) can leave the handles this
                // app opened at startup dead: the HID node survives, but every
                // exchange on the old handle fails forever. Drop them and
                // re-enumerate — no app restart needed. Then re-query the
                // battery so the readout shows fresh numbers (or n/a).
                match state.bus.reconnect() {
                    Ok(name) => {
                        state.device_name = name;
                        state.supported_fx = state.bus.supported_fx();
                        refresh_caps(state);
                        state.batteries.clear();
                        state.battery = None;
                        battery_tick(state, last_heal);
                        state.status = format!("device refreshed: {}", state.device_name);
                        // The connected set may have changed (hotplug): menu
                        // sections must match what is connected NOW.
                        let (new_menu, new_handles) = build_menu(&state);
                        tray.set_menu(Some(Box::new(new_menu)));
                        *handles = new_handles;
                    }
                    Err(e) => {
                        state.batteries.clear();
                        state.battery = None;
                        state.status = format!("no device found: {e}");
                    }
                }
            } else if id == ID_KEEPALIVE {
                // Toggle the dither stream that holds the speakers awake.
                let want = !state.keep_awake;
                let mut err = None;
                if want {
                    match crate::keepalive::KeepAlive::start(state.cfg.keepalive_dither as f32) {
                        Ok(k) => {
                            state.keepalive = Some(k);
                            state.keep_awake = true;
                        }
                        Err(e) => err = Some(e),
                    }
                } else {
                    state.keepalive = None; // Drop stops the thread + closes the device
                    state.keep_awake = false;
                }
                match err {
                    Some(e) => state.status = format!("keep speakers awake failed: {e}"),
                    None => {
                        let saved = state.cfg.save_keep_speakers_awake(state.keep_awake);
                        let saved = match saved {
                            Ok(()) => String::new(),
                            Err(e) => format!(" (config not saved: {e})"),
                        };
                        state.status = if state.keep_awake {
                            format!("Keep speakers awake: ON{saved}")
                        } else {
                            format!("Keep speakers awake: OFF{saved}")
                        };
                    }
                }
                handles.keepalive.set_checked(state.keep_awake);
            } else if id == ID_STARTUP {
                let want = !state.startup;
                match config::set_startup_enabled(want) {
                    Ok(()) => {
                        state.startup = want;
                        state.status = if want {
                            "Start with Windows: ON".into()
                        } else {
                            "Start with Windows: OFF".into()
                        };
                    }
                    Err(e) => state.status = format!("startup change failed: {e}"),
                }
                handles.startup.set_checked(state.startup);
            }
    true
}
