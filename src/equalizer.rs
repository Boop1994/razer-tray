//! Equalizer APO integration — real, system-wide EQ for Razer speakers /
//! headphones (e.g. the Mako X) without Synapse.
//!
//! Windows does equalisation inside its audio engine via an *APO* (Audio
//! Processing Object) component; it cannot live inside a normal tray exe.
//! [Equalizer APO](https://sourceforge.net/projects/equalizerapo/) is a free,
//! open-source APO that any program can configure through a plain-text config.
//!
//! How this module drives it (no Peace GUI, no extra install beyond the APO):
//!
//! 1. A stable `config.txt` in Equalizer APO's config directory targets the
//!    speaker, includes `preset.txt`, and — crucially — sets up a registry
//!    watch with `Eval: readRegDWORD(...)`. That watch is Equalizer APO's
//!    documented live-reload mechanism: when the watched value changes it
//!    re-reads its whole configuration immediately.
//! 2. This module rewrites `preset.txt` (the active preset) and bumps the
//!    watched registry counter, so the change applies within a moment — no
//!    reboot, no GUI, no re-plugging.
//!
//! Config reference (Filter / Preamp / Device / readReg* syntax):
//! https://sourceforge.net/p/equalizerapo/wiki/Configuration%20reference/
//!
//! The base `config.txt` and the config-directory write permission are set up
//! once by the installer (`dist\razer-tray-setup.exe`); `apply_preset` below
//! also self-heals the base file if it is missing and the directory happens to
//! be writable.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Preset model
// ---------------------------------------------------------------------------

/// Biquad filter types supported by Equalizer APO (Configuration reference).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    Peaking,
    LowShelf,
    HighShelf,
}

impl FilterKind {
    /// Equalizer APO type token used in a `Filter:` line.
    fn token(self) -> &'static str {
        match self {
            FilterKind::Peaking => "PK",
            FilterKind::LowShelf => "LS",
            FilterKind::HighShelf => "HS",
        }
    }
}

/// One EQ band.
#[derive(Debug, Clone, Copy)]
pub struct EqFilter {
    pub kind: FilterKind,
    /// Corner / centre frequency in Hz.
    pub freq: f32,
    /// Gain in dB (ignored for Low/High-pass).
    pub gain: f32,
    /// Q factor; `None` lets the filter use its default slope.
    pub q: Option<f32>,
}

/// A named EQ preset.
#[derive(Debug, Clone, Copy)]
pub struct EqPreset {
    /// Stable id stored in `config.toml` (`eq_preset`).
    pub id: &'static str,
    /// Menu label.
    pub label: &'static str,
    /// Preamp in dB. Negative values leave headroom so boosts don't clip.
    pub preamp_db: f32,
    pub filters: &'static [EqFilter],
}

/// Built-in presets. Gains are deliberately modest: the Mako X is a small
/// desktop speaker, and large boosts clip or distort. Preamps compensate.
pub const PRESETS: &[EqPreset] = &[
    EqPreset {
        id: "flat",
        label: "Flat (bypass)",
        preamp_db: 0.0,
        filters: &[],
    },
    EqPreset {
        id: "bass-boost",
        label: "Bass Boost",
        preamp_db: -3.0,
        filters: &[EqFilter {
            kind: FilterKind::LowShelf,
            freq: 100.0,
            gain: 5.0,
            q: None,
        }],
    },
    EqPreset {
        id: "bright",
        label: "Treble Brightness",
        preamp_db: -2.0,
        filters: &[EqFilter {
            kind: FilterKind::HighShelf,
            freq: 8000.0,
            gain: 4.0,
            q: None,
        }],
    },
    EqPreset {
        id: "v-shape",
        label: "V-Shape",
        preamp_db: -4.0,
        filters: &[
            EqFilter {
                kind: FilterKind::LowShelf,
                freq: 90.0,
                gain: 4.0,
                q: None,
            },
            EqFilter {
                kind: FilterKind::HighShelf,
                freq: 8000.0,
                gain: 4.0,
                q: None,
            },
        ],
    },
    EqPreset {
        id: "vocal",
        label: "Vocal Presence",
        preamp_db: -2.0,
        filters: &[EqFilter {
            kind: FilterKind::Peaking,
            freq: 2500.0,
            gain: 4.0,
            q: Some(1.0),
        }],
    },
    EqPreset {
        id: "deep-bass",
        label: "Deep Bass",
        preamp_db: -4.0,
        filters: &[EqFilter {
            kind: FilterKind::LowShelf,
            freq: 70.0,
            gain: 6.0,
            q: None,
        }],
    },
];

/// Look up a preset by its stable id.
pub fn preset_by_id(id: &str) -> Option<&'static EqPreset> {
    PRESETS.iter().find(|p| p.id == id)
}

// ---------------------------------------------------------------------------
// Config text generation
// ---------------------------------------------------------------------------

/// Render a preset as the contents of Equalizer APO's `preset.txt`.
pub fn preset_config_text(preset: &EqPreset) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# razer-tray equalizer — active preset: {}\n\
         # Written automatically by razer-tray; change it from the tray menu.\n",
        preset.label
    ));
    if preset.preamp_db != 0.0 {
        out.push_str(&format!("Preamp: {} dB\n", preset.preamp_db));
    }
    // Unnumbered `Filter:` is Equalizer APO's "append a new filter" form; each
    // line adds one band, so a preset's bands are applied in file order.
    for f in preset.filters.iter() {
        let line = match f.kind {
            FilterKind::Peaking => format!(
                "Filter: ON {} Fc {} Hz Gain {} dB Q {}\n",
                f.kind.token(),
                f.freq,
                f.gain,
                f.q.unwrap_or(1.0)
            ),
            FilterKind::LowShelf | FilterKind::HighShelf => format!(
                "Filter: ON {} Fc {} Hz Gain {} dB\n",
                f.kind.token(),
                f.freq,
                f.gain
            ),
        };
        out.push_str(&line);
    }
    out
}

/// The stable base `config.txt`. Written once (by the installer, or
/// self-healed by `apply_preset`). `device_pattern` matches the speaker by a
/// substring of its device / connection / GUID string — `Mako` matches
/// "Speakers (Mako X)". The `readRegDWORD` line is Equalizer APO's documented
/// live-reload watch; backslashes are escaped (`\\`) per its string rules.
pub fn base_config_text(device_pattern: &str) -> String {
    format!(
        "# razer-tray equalizer — base configuration (managed by razer-tray).\n\
         # The active preset lives in preset.txt and is rewritten by the tray app.\n\
         # If your speaker has a different name, change the word after 'Device:'\n\
         # to something that appears in its Windows device name.\n\
         #\n\
         # Live-reload watch: the tray bumps this registry value and Equalizer APO\n\
         # re-reads this config immediately (no reboot).\n\
         Eval: readRegDWORD(\"HKEY_LOCAL_MACHINE\\\\SOFTWARE\\\\RazerTray\\\\Equalizer\", \"Reload\")\n\
         \n\
         Device: {device_pattern}\n\
         Include: preset.txt\n"
    )
}

// ---------------------------------------------------------------------------
// Paths / detection
// ---------------------------------------------------------------------------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Read a `REG_SZ` value; `None` when the key / value / type is absent.
fn read_reg_sz(
    root: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
    value: &str,
) -> Option<String> {
    use windows_sys::Win32::System::Registry::*;
    unsafe {
        let mut hkey = std::ptr::null_mut();
        let sk = wide(subkey);
        if RegOpenKeyExW(root, sk.as_ptr(), 0, KEY_READ, &mut hkey) != 0 || hkey.is_null() {
            return None;
        }
        let name = wide(value);
        let mut buf = [0u16; 520];
        let mut len = (buf.len() * 2) as u32;
        let mut typ = 0u32;
        let ok = RegQueryValueExW(
            hkey,
            name.as_ptr(),
            std::ptr::null(),
            &mut typ,
            buf.as_mut_ptr() as *mut u8,
            &mut len,
        );
        RegCloseKey(hkey);
        if ok != 0 || typ != REG_SZ {
            return None;
        }
        let n = (len as usize) / 2;
        Some(
            String::from_utf16_lossy(&buf[..n])
                .trim_end_matches('\0')
                .to_string(),
        )
    }
}

/// Equalizer APO's config directory. Prefers the `ConfigPath` recorded in the
/// registry (set by its installer); falls back to the default install path.
pub fn config_dir() -> Option<PathBuf> {
    use windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    if let Some(p) = read_reg_sz(HKEY_LOCAL_MACHINE, "SOFTWARE\\EqualizerAPO", "ConfigPath") {
        let pb = PathBuf::from(p);
        if pb.is_dir() {
            return Some(pb);
        }
    }
    let default = PathBuf::from("C:\\Program Files\\EqualizerAPO\\config");
    if default.is_dir() {
        return Some(default);
    }
    None
}

/// Path of the base config file inside a config directory.
pub fn base_config_path(dir: &Path) -> PathBuf {
    dir.join("config.txt")
}

/// True if Equalizer APO is installed *and* the base config.txt is present,
/// i.e. the live-reload watch is armed and presets will apply.
pub fn is_ready() -> bool {
    match config_dir() {
        Some(dir) => base_config_path(&dir).is_file(),
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Writing / live reload
// ---------------------------------------------------------------------------

/// Write the active preset to `<config dir>\preset.txt`. Returns the path.
fn write_preset_to(dir: &Path, preset_id: &str) -> Result<PathBuf> {
    let preset = preset_by_id(preset_id)
        .with_context(|| format!("unknown EQ preset '{preset_id}'"))?;
    let path = dir.join("preset.txt");
    std::fs::write(&path, preset_config_text(preset)).with_context(|| {
        format!(
            "writing {} — if this is a permissions error, run the razer-tray \
             installer once to grant EQ write access",
            path.display()
        )
    })?;
    Ok(path)
}

/// Write the base config.txt if it is missing (best-effort self-heal).
fn ensure_base_config(dir: &Path, device_pattern: &str) -> Result<()> {
    let path = base_config_path(dir);
    if path.is_file() {
        return Ok(());
    }
    std::fs::write(&path, base_config_text(device_pattern)).with_context(|| {
        format!(
            "EQ base config {} is missing and could not be created — run the \
             razer-tray installer once (it installs Equalizer APO, writes the \
             base config and grants write access)",
            path.display()
        )
    })?;
    Ok(())
}

/// Bump the registry value that `config.txt` watches, so Equalizer APO
/// re-reads its configuration and applies the new preset immediately.
///
/// This mirrors the documented `readRegDWORD` reload mechanism:
/// `Eval: readRegDWORD("HKEY_LOCAL_MACHINE\SOFTWARE\RazerTray\Equalizer", "Reload")`.
/// The counter is incremented so the value genuinely *changes* each time.
pub fn trigger_reload() -> Result<()> {
    use windows_sys::Win32::System::Registry::*;
    const SUBKEY: &str = "SOFTWARE\\RazerTray\\Equalizer";
    const VALUE: &str = "Reload";
    unsafe {
        let mut hkey = std::ptr::null_mut();
        let sk = wide(SUBKEY);
        if RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            sk.as_ptr(),
            0, // Reserved
            std::ptr::null_mut(), // lpClass
            0, // dwOptions
            KEY_SET_VALUE | KEY_READ,
            std::ptr::null(), // security attributes
            &mut hkey,
            std::ptr::null_mut(), // disposition
        ) != 0
            || hkey.is_null()
        {
            bail!("cannot open HKLM\\{SUBKEY} for the EQ reload trigger");
        }
        let name = wide(VALUE);
        let mut val = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        let mut typ = 0u32;
        if RegQueryValueExW(
            hkey,
            name.as_ptr(),
            std::ptr::null(),
            &mut typ,
            &mut val as *mut u32 as *mut u8,
            &mut len,
        ) != 0
            || typ != REG_DWORD
        {
            val = 0;
        }
        let next = val.wrapping_add(1);
        let res = RegSetValueExW(
            hkey,
            name.as_ptr(),
            0,
            REG_DWORD,
            &next as *const u32 as *const u8,
            std::mem::size_of::<u32>() as u32,
        );
        RegCloseKey(hkey);
        if res != 0 {
            bail!("EQ reload trigger failed (registry code {res})");
        }
    }
    Ok(())
}

/// Path of the tiny file that remembers the last preset chosen from the tray
/// menu. Kept out of `config.toml` so remembering a choice never rewrites (and
/// de-comments) the user's config.
pub fn active_preset_path() -> Option<PathBuf> {
    Some(crate::config::Config::dir().ok()?.join("eq-preset.txt"))
}

/// Remember the chosen preset so the tray restores it on the next start.
pub fn save_active_preset(preset_id: &str) -> Result<()> {
    let path = active_preset_path().context("locating the razer-tray config dir")?;
    std::fs::write(&path, preset_id)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Load the remembered preset id, if one was saved and is still valid.
pub fn load_active_preset() -> Option<String> {
    let path = active_preset_path()?;
    let s = std::fs::read_to_string(path).ok()?;
    let s = s.trim().to_string();
    if s.is_empty() || preset_by_id(&s).is_none() {
        return None;
    }
    Some(s)
}

/// Apply a preset end to end: make sure the base config exists, write the
/// preset file, then poke the reload watch so the change takes effect now.
pub fn apply_preset(preset_id: &str, device_pattern: &str) -> Result<()> {
    let dir = config_dir().context(
        "Equalizer APO is not installed. Run the razer-tray installer (or install \
         Equalizer APO from sourceforge.net/projects/equalizerapo) and tick your \
         speaker on its device step.",
    )?;
    ensure_base_config(&dir, device_pattern)?;
    write_preset_to(&dir, preset_id)?;
    trigger_reload()?;
    Ok(())
}