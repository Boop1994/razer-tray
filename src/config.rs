//! Persistent TOML config stored at `%APPDATA%\snake\config.toml`.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

/// RGB effect selection. The set mirrors the firmware effect ids of the
/// extended-matrix (class 0x0F) lighting family — the same enum OpenRGB uses.
/// Devices answer UNSUPPORTED for effects they don't implement; the tray
/// menu greys those out using the firmware's own supported-effects list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RgbMode {
    #[default]
    Static,
    Breathing,
    Spectrum,
    Wave,
    Reactive,
    Ripple,
    Starlight,
    Fire,
    Off,
}

impl RgbMode {
    pub fn as_str(self) -> &'static str {
        match self {
            RgbMode::Static => "static",
            RgbMode::Breathing => "breathing",
            RgbMode::Spectrum => "spectrum",
            RgbMode::Wave => "wave",
            RgbMode::Reactive => "reactive",
            RgbMode::Ripple => "ripple",
            RgbMode::Starlight => "starlight",
            RgbMode::Fire => "fire",
            RgbMode::Off => "off",
        }
    }

    /// Firmware effect id (0F:02) for this mode, or None for "off" handling
    /// done elsewhere. Used to grey out unsupported menu entries.
    pub fn fx_id(self) -> u8 {
        match self {
            RgbMode::Off => 0x00,
            RgbMode::Static => 0x01,
            RgbMode::Breathing => 0x02,
            RgbMode::Spectrum => 0x03,
            RgbMode::Wave => 0x04,
            RgbMode::Reactive => 0x05,
            RgbMode::Ripple => 0x06,
            RgbMode::Starlight => 0x07,
            RgbMode::Fire => 0x09,
        }
    }
}

/// Per-device overrides merged on top of the built-in quirk table
/// (see `protocol::BUILT_IN_DEVICES`). Keyed by profile key, e.g.
/// `[device_overrides."viper-v3-pro-wireless"]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceOverride {
    pub name: Option<String>,
    /// Override the USB PID (use after `--probe` for UNCONFIRMED entries).
    pub pid: Option<u16>,
    /// Override the transaction / routing ID byte.
    pub transaction_id: Option<u8>,
    /// Device uses HyperPolling polling commands (class 0x00, id 0x40/0xC0).
    pub hyper_polling: Option<bool>,
    /// Use extended FX frame format `[varstore, led, effect, params]`.
    pub extended_fx: Option<bool>,
    /// LED target id (0x01 scroll wheel, 0x02 misc, 0x04 logo, 0x05 backlight...).
    pub led_type: Option<u8>,
    pub supports_dpi: Option<bool>,
    pub supports_polling: Option<bool>,
    pub supports_rgb: Option<bool>,
    pub supports_battery: Option<bool>,
    /// Sensor ceiling in DPI — presets above this are hidden from the menu
    /// and "Custom DPI…" caps here (0 hides the DPI section entirely).
    pub max_dpi: Option<u32>,
    /// Polling rates the device accepts, Hz (e.g. [125, 500, 1000, 2000, 4000, 8000]).
    pub polling_rates: Option<Vec<u32>>,
    /// Snap Tap (SOCD) support — true only for the Huntsman V3 Pro family.
    pub snap_tap: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Re-apply DPI/polling/RGB automatically when the tray starts.
    pub apply_on_startup: bool,
    /// DPI value applied on startup / "Re-apply settings now".
    pub dpi_preset_default: u32,
    /// Polling rate applied on startup. Rates the connected device doesn't
    /// support are capped to the highest one it does (see device_overrides).
    pub polling_rate_hz: u32,
    /// RGB effect: "static" | "breathing" | "spectrum" | "wave" | "reactive"
    /// | "ripple" | "starlight" | "fire" | "off".
    pub rgb_mode: RgbMode,
    /// Re-apply Snap Tap (SOCD) on Huntsman V3 Pro keyboards at startup.
    /// Community-reverse-engineered command, written to RAM only (profile 0):
    /// it reverts when the keyboard loses power. Onboard toggle: FN+Left Shift.
    pub snap_tap: bool,
    /// Static RGB colour as "#RRGGBB".
    pub rgb_color: String,
    /// RGB brightness 0..=100.
    pub rgb_brightness: u8,
    /// Battery polling interval in seconds; 0 disables the readout.
    pub battery_poll_secs: u32,
    /// Equalizer APO preset id applied to the speaker (see src/equalizer.rs).
    /// One of: flat | bass-boost | bright | v-shape | vocal | deep-bass.
    pub eq_preset: String,
    /// Substring of the speaker's Windows device name that Equalizer APO's
    /// `Device:` line matches on. "Mako" matches "Speakers (Mako X)".
    pub eq_device: String,
    /// Keep the default output device (your speakers) awake with a
    /// near-inaudible dither stream, so Razer speakers don't drop into
    /// standby during silence. See src/keepalive.rs.
    pub keep_speakers_awake: bool,
    /// Dither level for the keep-awake stream, in 16-bit units. 2 = ±1 LSB
    /// (~-96 dBFS, the inaudible quantization floor). Raise only if the
    /// speakers still sleep at the floor; lower is always quieter.
    pub keepalive_dither: u16,
    /// GUI window mode: `true` = left-click on the tray icon opens the GUI
    /// window (right-click still shows the quick menu); `false` = tray-only,
    /// left-click shows the menu like before. Set by the installer's choice.
    pub gui: bool,
    /// GUI dark mode: Windows-dark-grey theme for the control window
    /// (dark title bar + dark controls + light text). Toggled from the GUI.
    pub dark_mode: bool,
    /// Mouse side-button remap targets; ids from src/remap.rs `ACTIONS`
    /// ("none" = leave the button's Windows default alone).
    pub mouse_back_action: String,
    pub mouse_forward_action: String,
    /// First byte included in the XOR CRC. 2 = spec default (bytes 2..=87).
    /// Some devices (openrazer-documented) expect 1 — flip to 1 if every
    /// command is rejected with BAD_CRC.
    pub crc_from: u8,
    /// Device quirks / PID overrides, keyed by profile key.
    pub device_overrides: HashMap<String, DeviceOverride>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            apply_on_startup: true,
            dpi_preset_default: 1550,
            polling_rate_hz: 1000,
            rgb_mode: RgbMode::Wave,
            snap_tap: false,
            rgb_color: "#00FF66".to_string(),
            rgb_brightness: 80,
            battery_poll_secs: 60,
            eq_preset: "flat".to_string(),
            eq_device: "Mako".to_string(),
            keep_speakers_awake: true,
            keepalive_dither: 2,
            gui: true,
            dark_mode: true,
            mouse_back_action: "none".to_string(),
            mouse_forward_action: "none".to_string(),
            crc_from: 2,
            device_overrides: HashMap::new(),
        }
    }
}

const DEFAULT_TOML: &str = r##"# snake configuration
# Re-apply these settings automatically when the tray app starts.
apply_on_startup = true

# DPI applied on startup / "Re-apply settings now".
dpi_preset_default = 1550

# Polling rate in Hz: 125 / 500 / 1000 / 2000 / 4000 / 8000.
# (2000+ require a HyperPolling-capable device or dongle; rates the device
#  doesn't support are capped automatically at startup.)
polling_rate_hz = 1000

# RGB effect: "static" | "breathing" | "spectrum" | "wave" | "reactive"
# | "ripple" | "starlight" | "fire" | "off"
# (effects the keyboard firmware doesn't implement are refused — the tray
#  menu greys them out automatically)
rgb_mode = "wave"

# Re-apply Snap Tap (A/D last-input-wins) on Huntsman V3 Pro keyboards at
# startup. Community-reverse-engineered; RAM-only (reverts on power loss).
# Onboard toggle without any software: FN + Left Shift.
snap_tap = false

# Static colour, "#RRGGBB".
rgb_color = "#00FF66"

# Brightness 0..=100.
rgb_brightness = 80

# Battery readout interval in seconds; 0 disables it.
battery_poll_secs = 60

# Equalizer APO preset applied to your speaker (real system-wide EQ).
# One of: flat | bass-boost | bright | v-shape | vocal | deep-bass
# Requires Equalizer APO to be installed (the snake installer sets it up).
eq_preset = "flat"

# Substring of the speaker's Windows device name that the EQ targets.
# "Mako" matches "Speakers (Mako X)". Change if your speaker is named otherwise.
eq_device = "Mako"

# Keep the default output (your speakers) awake. Razer speakers drop into
# standby after a few minutes of silence; this plays a near-inaudible dither
# so they (and Windows' USB audio power management) stay active.
keep_speakers_awake = true

# Dither level for that stream, in 16-bit units. 2 = ±1 LSB (~-96 dBFS,
# inaudible quantization floor). Raise (e.g. to 16) only if the speakers
# still sleep at the silent floor; the tray reports when it can't open audio.
keepalive_dither = 2

# GUI window: left-click on the tray icon opens the settings window
# (right-click always shows the quick menu). false = tray-only mode.
gui = true

# Dark grey theme for the GUI window (Windows-dark style). true = dark.
dark_mode = true

# Mouse side-button remap — what Back / Forward do instead of the default
# "back" / "forward" navigation. Values: none | left | right | middle |
# double-left | copy | paste | cut | undo | select-all | play | next |
# prev | vol-up | vol-down | mute
mouse_back_action = "none"
mouse_forward_action = "none"

# First byte of the XOR CRC range. 2 = standard (bytes 2..=87).
# Set to 1 only if --probe shows BAD_CRC on every response.
crc_from = 2

# --- Device overrides -------------------------------------------------------
# After running `--probe`, copy the working VID:PID / transaction id into an
# override for the matching profile key. Example:
#
# [device_overrides."viper-v3-pro-wireless"]
# pid = 0x00C8            # confirmed PID from --probe
# transaction_id = 0x1F   # routing byte that actually worked
# hyper_polling = true
# max_dpi = 30000         # sensor ceiling — menu hides DPI presets above it
# polling_rates = [125, 500, 1000, 2000, 4000, 8000]
# snap_tap = true         # only Huntsman V3 Pro keyboards have SOCD
#
# Known profile keys (built-in table in src/protocol.rs):
#   viper-v3-pro-wired        (PID 0x00C0)
#   viper-v3-pro-wireless     (PID 0x00C1)
#   huntsman-v3-pro-tkl       (PID 0x02A7)
#   mako-x-speakers           (PID 0x05AD — audio-only, no HID control surface)
"##;

/// v1.5 rebrand: the config dir moved from `%APPDATA%\razer-tray` to
/// `%APPDATA%\snake`. Carry the user's settings over once, and drop the
/// stale startup entry left behind by the old name.
fn migrate_from_razer_tray() {
    let appdata = match std::env::var_os("APPDATA") {
        Some(a) => a,
        None => return,
    };
    let old = PathBuf::from(&appdata).join("razer-tray").join("config.toml");
    if let Ok(new) = Config::path() {
        if old.exists() && !new.exists() {
            if let Some(parent) = new.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::copy(&old, &new);
        }
    }
    // Remove the old Run-key entry so only the renamed exe autostarts.
    use windows_sys::Win32::System::Registry::*;
    unsafe {
        let mut hkey = std::ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            wide(RUN_SUBKEY).as_ptr(),
            0,
            KEY_WRITE,
            &mut hkey,
        ) == 0
            && !hkey.is_null()
        {
            RegDeleteValueW(hkey, wide("razer-tray").as_ptr());
            RegCloseKey(hkey);
        }
    }
}

impl Config {
    pub fn path() -> Result<PathBuf> {
        let appdata = std::env::var_os("APPDATA")
            .context("APPDATA environment variable not set")?;
        Ok(PathBuf::from(appdata).join("snake").join("config.toml"))
    }

    /// Directory holding config.toml (and probe reports).
    pub fn dir() -> Result<PathBuf> {
        Ok(Self::path()?
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_path_buf())
    }

    /// Load config, writing a commented default file on first run.
    pub fn load() -> Result<Self> {
        migrate_from_razer_tray();
        let path = Self::path()?;
        if !path.exists() {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            fs::write(&path, DEFAULT_TOML)
                .with_context(|| format!("writing default config to {}", path.display()))?;
            eprintln!("created default config: {}", path.display());
        }
        let text = fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let cfg: Config = toml::from_str(&text)
            .with_context(|| format!("parsing {} — fix the syntax or delete the file to restore defaults", path.display()))?;
        Ok(cfg)
    }

    #[allow(dead_code)] // used once the tray exposes "save settings"
    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        fs::write(&path, toml::to_string_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    /// Replace the first line whose trimmed start matches `key` with
    /// `replacement`, appending the key at the end if the user deleted it.
    /// Keeps the rest of config.toml (and its comments) byte-for-byte, which
    /// a full `save()` re-serialization would not.
    fn edit_line(text: &str, key: &str, replacement: &str) -> String {
        let mut replaced = false;
        let out: Vec<String> = text
            .lines()
            .map(|line| {
                if !replaced && line.trim_start().starts_with(key) {
                    replaced = true;
                    replacement.to_string()
                } else {
                    line.to_string()
                }
            })
            .collect();
        let mut new_text = out.join("\n");
        if !replaced {
            if !new_text.is_empty() && !new_text.ends_with('\n') {
                new_text.push('\n');
            }
            new_text.push_str(replacement);
            new_text.push('\n');
        }
        new_text
    }

    /// Rewrite config.toml in place with just the changed line(s).
    fn write_lines(&self, edits: &[(&str, String)]) -> Result<()> {
        let path = Self::path()?;
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let mut new_text = text;
        for (key, replacement) in edits {
            new_text = Self::edit_line(&new_text, key, replacement);
        }
        fs::write(&path, new_text).with_context(|| format!("writing {}", path.display()))
    }

    /// Persist a new startup DPI by editing the `dpi_preset_default = N` line
    /// **in place**, so the user's comments in config.toml survive. Used by the
    /// tray's "Custom DPI…" item.
    pub fn save_dpi_default(&mut self, dpi: u32) -> Result<()> {
        self.dpi_preset_default = dpi;
        self.write_lines(&[("dpi_preset_default", format!("dpi_preset_default = {dpi}"))])
    }

    /// Persist a new static RGB colour the same in-place way, so picking a
    /// colour in the tray never clobbers the user's config comments.
    pub fn save_rgb_color(&mut self, hex: &str) -> Result<()> {
        self.rgb_color = hex.to_string();
        self.write_lines(&[("rgb_color", format!("rgb_color = \"{hex}\""))])
    }

    /// Persist the "Keep speakers awake" toggle the same in-place way, so the
    /// tray menu never clobbers the user's config comments.
    pub fn save_keep_speakers_awake(&mut self, on: bool) -> Result<()> {
        self.keep_speakers_awake = on;
        self.write_lines(&[(
            "keep_speakers_awake",
            format!("keep_speakers_awake = {on}"),
        )])
    }

    /// Persist the GUI-mode choice the same in-place way.
    pub fn save_gui(&mut self, on: bool) -> Result<()> {
        self.gui = on;
        self.write_lines(&[("gui", format!("gui = {on}"))])
    }

    /// Persist the GUI dark-mode choice the same in-place way.
    pub fn save_dark(&mut self, on: bool) -> Result<()> {
        self.dark_mode = on;
        self.write_lines(&[("dark_mode", format!("dark_mode = {on}"))])
    }

    /// Persist the mouse side-button remap choices in place.
    pub fn save_remap(&mut self, back: &str, forward: &str) -> Result<()> {
        self.mouse_back_action = back.to_string();
        self.mouse_forward_action = forward.to_string();
        self.write_lines(&[
            ("mouse_back_action", format!("mouse_back_action = \"{back}\"")),
            (
                "mouse_forward_action",
                format!("mouse_forward_action = \"{forward}\""),
            ),
        ])
    }

    /// Persist the chosen RGB effect in place (same comment-preserving way as
    /// colour and brightness), so the tray/GUI selection is remembered across
    /// restarts instead of falling back to the file default.
    pub fn save_rgb_mode(&mut self, mode: RgbMode) -> Result<()> {
        self.rgb_mode = mode;
        self.write_lines(&[(
            "rgb_mode",
            format!("rgb_mode = \"{}\"", mode.as_str()),
        )])
    }

    /// Persist the RGB brightness in place (the GUI's brightness slider).
    pub fn save_rgb_brightness(&mut self, pct: u8) -> Result<()> {
        self.rgb_brightness = pct;
        self.write_lines(&[("rgb_brightness", format!("rgb_brightness = {pct}"))])
    }

    /// Ensure the file exists, then open it for editing. Returns its path so
    /// the caller can report what it opened.
    ///
    /// Deliberately does **not** parse the file: the whole point of the menu
    /// item is to let the user fix a config.toml they just hand-edited, so a
    /// syntax error in it must not block opening it. Notepad first
    /// (predictable), with `explorer.exe` as fallback — explorer hands the
    /// file to the default editor and activates its window, which a
    /// background-spawned Notepad does not always do.
    pub fn open_in_editor() -> Result<PathBuf> {
        let path = Self::path()?;
        if !path.exists() {
            // writes the commented default file on first run
            let _ = Self::load()?;
        }
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let notepad = format!("{root}\\System32\\notepad.exe");
        match std::process::Command::new(notepad).arg(&path).spawn() {
            Ok(_) => Ok(path),
            Err(e) => {
                std::process::Command::new("explorer.exe")
                    .arg(&path)
                    .spawn()
                    .with_context(|| {
                        format!("launching editor for {} (notepad: {e})", path.display())
                    })?;
                Ok(path)
            }
        }
    }

    /// Parse "#RRGGBB" into (r, g, b).
    pub fn rgb_color_bytes(&self) -> (u8, u8, u8) {
        let s = self.rgb_color.trim().trim_start_matches('#');
        if s.len() != 6 {
            return (0, 255, 102);
        }
        let r = u8::from_str_radix(&s[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&s[2..4], 16).unwrap_or(255);
        let b = u8::from_str_radix(&s[4..6], 16).unwrap_or(102);
        (r, g, b)
    }
}

// ---------------------------------------------------------------------------
// "Start with Windows" — toggled from the tray menu via the HKCU Run key.
// No PowerShell, no Task Scheduler: just a registry value pointing at the exe.
// ---------------------------------------------------------------------------

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE: &str = "snake";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// True if a Run-key entry for this exe exists.
pub fn startup_enabled() -> bool {
    use windows_sys::Win32::System::Registry::*;
    unsafe {
        let mut hkey = std::ptr::null_mut();
        let key = wide(RUN_SUBKEY);
        if RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let name = wide(RUN_VALUE);
        let mut buf = [0u8; 520];
        let mut len = buf.len() as u32;
        let ok = RegQueryValueExW(
            hkey,
            name.as_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            &mut len,
        );
        RegCloseKey(hkey);
        ok == 0
    }
}

/// Add or remove the Run-key entry for the current executable.
pub fn set_startup_enabled(on: bool) -> Result<()> {
    use anyhow::bail;
    use windows_sys::Win32::System::Registry::*;
    let exe = std::env::current_exe().context("locating current executable")?;
    unsafe {
        let mut hkey = std::ptr::null_mut();
        let key = wide(RUN_SUBKEY);
        if RegOpenKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, KEY_WRITE, &mut hkey) != 0
            || hkey.is_null()
        {
            bail!("cannot open HKCU Run key");
        }
        let name = wide(RUN_VALUE);
        let res = if on {
            let path = wide(&exe.to_string_lossy());
            RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                REG_SZ,
                path.as_ptr() as *const u8,
                (path.len() * 2) as u32,
            )
        } else {
            RegDeleteValueW(hkey, name.as_ptr())
        };
        RegCloseKey(hkey);
        if res != 0 {
            bail!("registry operation failed (code {res})");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tray/GUI lighting choice must persist: `save_rgb_mode` rewrites the
    /// `rgb_mode` line in place so comments (and every other key) survive.
    #[test]
    fn save_rgb_mode_rewrites_in_place_and_keeps_comments() {
        let dir = std::env::temp_dir().join("snake-config-test");
        let _ = std::fs::create_dir_all(&dir);
        std::env::set_var("APPDATA", &dir); // point the config at a scratch dir
        let path = Config::path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "# my comments\nrgb_mode = \"wave\"\nrgb_color = \"#FF0000\"\n",
        )
        .unwrap();
        let mut cfg = Config::load().unwrap();
        cfg.save_rgb_mode(RgbMode::Reactive).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("rgb_mode = \"reactive\""), "{text}");
        assert!(text.contains("# my comments"), "{text}");
        assert!(text.contains("rgb_color = \"#FF0000\""), "{text}");
        assert_eq!(cfg.rgb_mode, RgbMode::Reactive);
    }
}