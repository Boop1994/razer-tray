//! Per-device capability detection — the "never offer what isn't supported" gate.
//!
//! Every option the tray menu exposes maps to a real firmware feature: DPI
//! presets must stay within the sensor's ceiling, polling rates must exist in
//! the device's command table, and Snap Tap exists only on Huntsman V3 Pro
//! keyboards. This module classifies each connected device (curated model
//! table first, product-name heuristics second) and reports what it actually
//! supports.
//!
//! Known models carry verified numbers; unknown devices fall back to
//! conservative defaults (classic 125/500/1000 Hz, 16k DPI ceiling for mice,
//! no Snap Tap), so unsupported options are hidden instead of shown-and-failed.
//! Exact capabilities can always be pinned per profile key via
//! `[device_overrides]` in config.toml.

/// What kind of device this is — drives which menu sections make sense and
/// the labels in the device-scan report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Mouse,
    Keyboard,
    Speaker,
    Headset,
    Other,
}

impl DeviceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceKind::Mouse => "mouse",
            DeviceKind::Keyboard => "keyboard",
            DeviceKind::Speaker => "speaker",
            DeviceKind::Headset => "headset",
            DeviceKind::Other => "other",
        }
    }
}

/// What one connected device actually supports.
#[derive(Debug, Clone, Copy)]
pub struct DeviceCaps {
    pub kind: DeviceKind,
    /// Sensor ceiling in DPI. 0 = no DPI control at all.
    pub max_dpi: u32,
    /// Polling rates the firmware accepts (Hz, ascending). Empty = no control.
    pub polling: &'static [u32],
    /// Snap Tap (SOCD) — Huntsman V3 Pro family only so far.
    pub snap_tap: bool,
}

const fn caps(
    kind: DeviceKind,
    max_dpi: u32,
    polling: &'static [u32],
    snap_tap: bool,
) -> DeviceCaps {
    DeviceCaps {
        kind,
        max_dpi,
        polling,
        snap_tap,
    }
}

/// Classic polling rates — every Razer mouse/keyboard generation accepts these.
pub const RATES_CLASSIC: &[u32] = &[125, 500, 1000];
/// Full HyperPolling ladder — verified on the Viper V3 Pro + Huntsman V3 Pro
/// TKL on this machine (2026-12): all six rates accepted by the firmware.
pub const RATES_HYPER: &[u32] = &[125, 500, 1000, 2000, 4000, 8000];
/// HyperPolling generations whose dongle tops out at 4 kHz.
pub const RATES_HYPER4: &[u32] = &[125, 500, 1000, 2000, 4000];

/// Curated models, matched by lowercased product-name substring. Order
/// matters: more specific entries first ("deathadder v3 pro" before
/// "deathadder v3"). DPI figures from Razer spec sheets; polling ladders from
/// HyperPolling support (the V3 Pro entries are hardware-verified).
const BY_NAME: &[(&str, DeviceCaps)] = &[
    ("viper v3 pro", caps(DeviceKind::Mouse, 30_000, RATES_HYPER, false)),
    (
        "huntsman v3 pro",
        caps(DeviceKind::Keyboard, 0, RATES_HYPER, true),
    ),
    (
        "deathadder v3 pro",
        caps(DeviceKind::Mouse, 30_000, RATES_HYPER4, false),
    ),
    (
        "deathadder v3",
        caps(DeviceKind::Mouse, 30_000, RATES_CLASSIC, false),
    ),
    (
        "deathadder v2",
        caps(DeviceKind::Mouse, 20_000, RATES_CLASSIC, false),
    ),
    (
        "deathadder elite",
        caps(DeviceKind::Mouse, 16_000, RATES_CLASSIC, false),
    ),
    (
        "viper 8khz",
        caps(DeviceKind::Mouse, 20_000, RATES_HYPER, false),
    ),
    (
        "viper ultimate",
        caps(DeviceKind::Mouse, 20_000, RATES_HYPER4, false),
    ),
    ("viper v2 pro", caps(DeviceKind::Mouse, 18_000, RATES_HYPER4, false)),
    // Keyboards without the SOCD firmware — still 8 kHz HyperPolling-free.
    ("huntsman", caps(DeviceKind::Keyboard, 0, RATES_CLASSIC, false)),
    ("blackwidow", caps(DeviceKind::Keyboard, 0, RATES_CLASSIC, false)),
    (
        "deathstalker",
        caps(DeviceKind::Keyboard, 0, RATES_CLASSIC, false),
    ),
    ("ornata", caps(DeviceKind::Keyboard, 0, RATES_CLASSIC, false)),
    ("cynosa", caps(DeviceKind::Keyboard, 0, RATES_CLASSIC, false)),
    // Audio gear — no DPI / polling / Snap Tap control surface.
    ("mako", caps(DeviceKind::Speaker, 0, &[], false)),
    ("nommo", caps(DeviceKind::Speaker, 0, &[], false)),
    ("kraken", caps(DeviceKind::Headset, 0, &[], false)),
    (
        "blackshark",
        caps(DeviceKind::Headset, 0, &[], false),
    ),
    ("barracuda", caps(DeviceKind::Headset, 0, &[], false)),
    ("nari", caps(DeviceKind::Headset, 0, &[], false)),
    ("seiren", caps(DeviceKind::Headset, 0, &[], false)),
];

/// Name fragments that classify an otherwise-unknown product string.
const MOUSE_WORDS: &[&str] = &[
    "viper",
    "deathadder",
    "basilisk",
    "cobra",
    "naga",
    "mamba",
    "orochi",
    "lancehead",
    "ateris",
    "diamondback",
    "abyssus",
    "krait",
];
const KEYBOARD_WORDS: &[&str] = &[
    "keyboard",
    "huntsman",
    "blackwidow",
    "deathstalker",
    "ornata",
    "cynosa",
];
const SPEAKER_WORDS: &[&str] = &["speaker", "mako", "nommo", "leviathan"];
const HEADSET_WORDS: &[&str] = &[
    "headset",
    "kraken",
    "blackshark",
    "barracuda",
    "nari",
    "seiren",
    "kaira",
];

/// Conservative fallback when nothing matched: never offer more than every
/// generation can handle (classic rates, 16k ceiling for mice, no Snap Tap),
/// so an unknown device gets a safe menu instead of dead options.
fn conservative(kind: DeviceKind) -> DeviceCaps {
    match kind {
        DeviceKind::Mouse => caps(DeviceKind::Mouse, 16_000, RATES_CLASSIC, false),
        DeviceKind::Keyboard => caps(DeviceKind::Keyboard, 0, RATES_CLASSIC, false),
        DeviceKind::Speaker | DeviceKind::Headset => caps(kind, 0, &[], false),
        DeviceKind::Other => caps(DeviceKind::Other, 0, RATES_CLASSIC, false),
    }
}

/// Classify + describe a device from its HID product string alone. Used for
/// PIDs missing from the curated tables (generic profiles + the scan report).
pub fn infer(name: &str) -> DeviceCaps {
    let lower = name.to_lowercase();
    if let Some((_, c)) = BY_NAME.iter().find(|(needle, _)| lower.contains(needle)) {
        return *c;
    }
    let kind = if MOUSE_WORDS.iter().any(|w| lower.contains(*w)) {
        DeviceKind::Mouse
    } else if KEYBOARD_WORDS.iter().any(|w| lower.contains(*w)) {
        DeviceKind::Keyboard
    } else if SPEAKER_WORDS.iter().any(|w| lower.contains(*w)) {
        DeviceKind::Speaker
    } else if HEADSET_WORDS.iter().any(|w| lower.contains(*w)) {
        DeviceKind::Headset
    } else {
        DeviceKind::Other
    };
    conservative(kind)
}

/// Capability snapshot for the tray menu: which connected device would handle
/// each action, and what it supports. `None` = no connected device handles
/// that action → the tray hides the whole section instead of offering options
/// that would fail.
#[derive(Debug, Clone, Copy, Default)]
pub struct ActionCaps {
    pub dpi: Option<DeviceCaps>,
    pub polling: Option<DeviceCaps>,
    pub snap: Option<DeviceCaps>,
}