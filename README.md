# Snake

** Download the installer: [`snake-setup.exe`](https://github.com/Boop1994/snake/releases/latest/download/snake-setup.exe)** — this link always fetches the newest build, no clicking through the repo.

![Snake demo — DPI slider, theme wave, Snap Tap, lighting](media/demo.gif)

A single-binary Windows 11 system-tray utility that controls **Razer peripherals
directly over USB HID** — no Synapse, no Razer services, no drivers. The tray
itself is plain native Win32; the settings window is an embedded Edge WebView2
page (real dark/light themes with an animated wave reveal, ~1.5 MB binary, no
Electron). Talks the same 90-byte feature-report protocol OpenRazer / razercfg
reverse-engineered, over plain `HidD_SetFeature`/`HidD_GetFeature`.

> **Renamed:** this project was called *razer-tray* until v1.5 — the name risked
> trademark trouble, so it is now **Snake**. Your settings migrate automatically
> on first run, and the old autostart entry is cleaned up. You can uninstall the
> leftover "razer-tray" entry from *Settings → Apps* at any time.

![Snake control window](media/gui.png)

Supported (built-in table; PIDs verified on real hardware — probe any other
device and pin it via `[device_overrides]`):

| Device | Status |
|---|---|
| Razer Viper V3 Pro (wired, PID `0x00C0`) | PID confirmed |
| Razer Viper V3 Pro (wireless dongle, PID `0x00C1`) | PID confirmed |
| Razer Huntsman V3 Pro TKL (PID `0x02A7`) | PID confirmed (Snap Tap keyboard) |
| Razer speakers (Mako X verified) | EQ via Equalizer APO (bundled; optional in the installer) |

## What it does

- **Mouse:** DPI slider + custom values (50–30000), polling rate up to 8000 Hz
  (HyperPolling), back/forward buttons remappable to 15 actions (copy, paste,
  media keys, volume…), battery readout, live status line.
- **Keyboard:** Snap Tap, lighting effects (nine firmware modes), colour picker,
  brightness.
- **Speakers:** EQ presets (Flat / Bass Boost / Bright / V-Shape / Vocal / Deep
  Bass) through a bundled Equalizer APO, plus a keep-awake dither so Razer
  speakers never drop into standby.
- **System:** start with Windows, single instance, settings in a plain TOML file
  you can edit and version.

## Install (normal Windows setup wizard)

Download **[`snake-setup.exe`](https://github.com/Boop1994/snake/releases/latest/download/snake-setup.exe)**
(direct link — always the latest; or browse this repo's Releases page) or build
it yourself, below. It's a standard Windows installer wizard — one file that
contains everything (the tray app *and* the Equalizer APO audio engine), so
there's nothing else to download. It asks for administrator permission once
(UAC), then you click through:

**Welcome → Next → (choose a folder, optional) → Optional components → Install → Finish.**

The wizard:

1. Installs `snake.exe` to `%LOCALAPPDATA%\Programs\snake\` and puts shortcuts
   on your **Desktop** and in the **Start menu**.
2. On an **Optional components** screen, asks whether to install the bundled
   **Equalizer APO** — the free, open-source audio engine the EQ rides on (no
   Peace GUI, no Synapse). Ticked by default; untick it if you don't want the
   equalizer presets (everything else still installs). If an Equalizer APO is
   already present it's reused, not reinstalled.
3. Writes the EQ base config + the Flat preset, wires a live-reload registry
   watch, grants your user write access to it, enables "start with Windows",
   and restarts the audio service.
4. Adds an entry to **Settings → Apps → Installed apps** ("Snake") so you can
   uninstall cleanly later, and removes the old "razer-tray" autostart entry
   and shortcuts if you upgrade from the old name.

The **one manual step** (only when you installed Equalizer APO): a *Device
Selector* window opens near the end, listing every playback device on the
machine. Tick the one your audio actually plays through — **any speaker or
headphones, any brand** ("Speakers (Mako X)" is just the wizard's example;
"Speakers (Realtek…)" or a USB DAC count just as well), close it, then click
**OK**. That attaches Equalizer APO to that device; Windows won't do that click
for you, and it stays attached across reboots. If your speakers aren't Razer
Mako X, also set `eq_device` (config reference below) to a substring of their
Windows name.

Afterwards the snake emblem sits in the tray (check the `^` overflow flyout if
Windows hides it). Right-click menu:

- **Equalizer** — Flat / Bass Boost / Bright / V-Shape / Vocal / Deep Bass.
  Clicking a preset writes it and applies within a moment — no reboot.
- **Refresh device** — re-detects the mouse/keyboard after sleep/wake or an
  unplug, so the app recovers without restarting.
- **Start with Windows** — toggles the HKCU Run entry (no Task Scheduler).
- **Keep speakers awake** — Razer speakers (Mako X included) drop into standby
  after a few minutes of silence. This toggle plays a near-inaudible dither on
  the default output so they never sleep (and Windows never idles the USB audio
  device). On by default; off if you ever hear a faint hiss.
- **Re-apply settings now** — reconnects after a replug and applies config.
- **Exit** — removes the icon and releases the HID handle.

The wizard is **idempotent** — run it again any time to upgrade after a rebuild,
or to repair if a Windows update detaches the EQ. It stops the running tray,
replaces the files, and re-wires everything; you can't stack icons (single
instance).

> **Note:** a Windows or driver update can detach Equalizer APO from your
> speakers. If the EQ ever goes quiet, run `snake-setup.exe` again (or just
> tick the box again in the Device Selector) — it's safe to re-run.

## Build

Requires a Rust toolchain (this project was built with
`stable-x86_64-pc-windows-gnu`, rustc 1.100).

```powershell
cd snake   # repo root
cargo build --release --target x86_64-pc-windows-gnu
# binary: target\x86_64-pc-windows-gnu\release\snake.exe   (~1.5 MB, LTO)
```

### Build the installer

`installer\build.ps1` rebuilds everything into one `dist\snake-setup.exe`:
the tray app (`cargo build --release`), the small windowless install helper
(`helper.cs` → `assets\helper.exe` via `csc`), and the NSIS wizard (`setup.nsi`).
It bundles `installer\assets\EqualizerAPO-x64-1.4.2.exe` (staged once from
`Downloads`). It looks for NSIS 2.51 in `%TEMP%\nsis\tools` and the usual
Program Files locations.

```powershell
powershell -ExecutionPolicy Bypass -File installer\build.ps1
# output: dist\snake-setup.exe  (~12.4 MB, includes Equalizer APO)
```

## Usage

```powershell
# 1. Read-only discovery: lists every 0x1532 HID interface, probes the
#    working transaction id, and prints battery / DPI / polling / firmware.
#    NOTE THIS DOWN — you need the real PID and txn id.
.\target\x86_64-pc-windows-gnu\release\snake.exe --probe

# 2. Edit the config (created with defaults on first run):
#    %APPDATA%\snake\config.toml
notepad $env:APPDATA\snake\config.toml
#    Under [device_overrides."<profile-key>"] pin what --probe showed, e.g.:
#      [device_overrides."viper-v3-pro-wireless"]
#      pid = 0x00C1
#      transaction_id = 0x1F
#      hyper_polling = true

# 3. One-shot apply (connects, writes DPI/polling/RGB/brightness, exits):
.\snake.exe --apply

# 4. Run the tray (applies config on startup, then lives in the tray):
.\snake.exe
```

Tray menu: DPI presets (800 / 1200 / **1550** / 1600 / 3200) plus **Custom
DPI…** (type any value 50–30000 in a small dialog — applied at once and saved
as the startup default, so it survives restarts), polling rate
(1000 / 2000 / 4000 / 8000 Hz), a **Lighting** submenu (nine firmware effects —
static, breathing, spectrum, wave, reactive, ripple, starlight, fire, off —
with a **Static color…** item that opens the native Windows colour picker;
effects a device doesn't support are greyed out), an **Equalizer**
submenu (Flat / Bass Boost / Bright / V-Shape / Vocal / Deep Bass — applies
live, no reboot), battery % (reconnects and self-heals after unplug/replug),
a live **Status** line (every click reports
success or the exact failure — nothing fails silently any more), "Re-apply
settings now", "Refresh device", "Start with Windows", "Keep speakers awake"
(holds the speakers out of standby with a near-inaudible dither), and "Exit"
(releases the HID handle and removes the icon cleanly).

## GUI window (WebView2)

The demo GIF at the top is the real window, driven by the real page: DPI
slider, **Snap Tap**, lighting effect + brightness, and the **theme wave** —
toggling dark mode sends a single splash wave across the UI (the old theme is
cloned into the wavefront and hands over in one frame), because the tray icon
and the whole app share the snake theme.

Since v1.5 the window is an embedded **Edge WebView2** page (wry + tao) instead
of raw Win32 controls, so the dark mode is real CSS: every control — sliders,
dropdowns, checkboxes, colour swatch — follows the theme with no owner-drawing
tricks. The tray, HID layer and all logic stay native Rust; the page talks to
it through a small JSON command channel. `WebView2Loader.dll` ships next to
the exe; the Edge runtime itself is preinstalled on Windows 11.

- Left-click the tray icon to open (or raise) the window; right-click gives
  the classic quick menu. Set `gui = false` in config.toml — or pick
  "Tray only" in the installer — for menu-on-left-click behaviour instead.
- Closing the window only hides it: reopening is instant and the mouse
  remap keeps working while it is hidden.
- The window also shows the **Windows default output device name** (the
  speakers card), the detected devices with live DPI / polling / battery, and
  Snap Tap state.

## Config reference (`%APPDATA%\snake\config.toml`)

| Key | Default | Meaning |
|---|---|---|
| `apply_on_startup` | `true` | apply settings when the tray starts |
| `eq_device` | `"Mako"` | substring that must appear in your speaker's Windows device name (the Equalizer APO `Device:` match) — the default only fits Razer Mako X; use e.g. `"Realtek"` or `"Speakers"` for anything else |
| `eq_preset` | `"flat"` | EQ preset applied on startup: `flat` / `bass-boost` / `bright` / `v-shape` / `vocal` / `deep-bass` |
| `dpi_preset_default` | `1550` | DPI applied on startup / re-apply — the GUI slider / tray "Custom DPI…" rewrites this key in place (comments preserved) |
| `polling_rate_hz` | `1000` | 1000/2000/4000/8000 (4000/8000 need HyperPolling) |
| `rgb_mode` | `"wave"` | `"static"` \| `"breathing"` \| `"spectrum"` \| `"wave"` \| `"reactive"` \| `"ripple"` \| `"starlight"` \| `"fire"` \| `"off"` |
| `rgb_color` | `"#00FF66"` | static colour, `#RRGGBB` |
| `rgb_brightness` | `80` | 0..=100 |
| `battery_poll_secs` | `60` | battery readout interval; `0` disables |
| `keep_speakers_awake` | `true` | hold the default output (your speakers) out of standby with a near-inaudible dither stream; `false` disables it (also a tray toggle) |
| `keepalive_dither` | `2` | dither level for that stream, in 16-bit units; `2` = ±1 LSB (~-96 dBFS, inaudible). Raise (e.g. `16`) only if the speakers still sleep at the silent floor |
| `gui` | `true` | `true` = left-click the tray icon opens the control window; `false` = left-click shows the quick menu (the installer asks which you want) |
| `mouse_back_action` | `"none"` | what the mouse back button does: `none`, `left`, `right`, `middle`, `double-left`, `copy`, `paste`, `cut`, `undo`, `select-all`, `play`, `next`, `prev`, `vol-up`, `vol-down`, `mute` |
| `mouse_forward_action` | `"none"` | same list of actions for the mouse forward button |
| `crc_from` | `2` | first byte of the XOR CRC range; set `1` only if `--probe` shows BAD_CRC everywhere |
| `[device_overrides."<key>"]` | — | per-device `name`, `pid`, `transaction_id`, `hyper_polling`, `extended_fx`, `led_type`, `supports_*` |

## Troubleshooting

**No device found / stale state after uninstalling Synapse 4.**
Synapse leaves background services (`RzService.exe`, "Razer Chroma Service",
etc.) that can hold the HID device or fight your writes. Check:

```powershell
Get-Process | Where-Object { $_.Name -like "*Razer*" -or $_.Name -like "Rz*" }
Get-Service  | Where-Object { $_.DisplayName -like "*Razer*" }
```

If anything shows up and you intend to stay Synapse-free:

```powershell
Stop-Process -Name RzService -Force -ErrorAction SilentlyContinue
Stop-Service  -Name "RzService" -Force -ErrorAction SilentlyContinue
```

(For permanent removal of the services, `sc.exe delete RzService` — but only
if you're sure Synapse is gone.) Unplug/replug the dongle afterwards so the
HID stack re-enumerates cleanly.

**`--probe` shows responses but `BAD_CRC`/wrong statuses on every command.**
Flip `crc_from = 1` in config.toml (some device generations CRC bytes 1..=86
instead of 2..=87) and re-probe.

**A setting "doesn't stick".**
Some Viper models need the DPI command sent twice, or only accept one DPI
stage at a time; the raw arg bytes are printed by `--probe` so you can adjust
`src/protocol.rs` (`set_dpi`) against the real device. The wireless dongle
path sends HyperPolling commands twice (txn 0x00 then 0x01) per the reference
implementation — keep that if you edit.

**Tray icon missing.**
Windows hides icons when the notification-area overflow is full; check the
`^` overflow menu in the taskbar tray.

**Upgrading from the old "razer-tray" name.**
Snake reads the old `%APPDATA%\razer-tray\config.toml` once and copies it to
`%APPDATA%\snake\config.toml`; the old autostart (Run) entry and shortcuts are
removed automatically. The leftover old install folder can be removed from
*Settings → Apps → Installed apps → razer-tray → Uninstall*.

## Layout

```
src/
  main.rs       CLI flags, config load, startup apply, tray hand-off
  caps.rs       per-device capability detection — hides unsupported options
  config.rs     TOML config (%APPDATA%\snake\config.toml) + old-name migration
  equalizer.rs  Equalizer APO config writer + live-reload (no Peace GUI)
  audio.rs      Core Audio: Windows default output device name
  protocol.rs   90-byte frame, CRC, Windows HID API, command set, --probe
  tray.rs       native tray icon + context menu (tray-icon/muda)
  gui.rs        WebView2 window (wry + tao) + JSON command channel
  gui.html      the control page (dark/light themes, wave reveal)
  uidlg.rs      tiny native Win32 modal dialogs (Custom DPI number input)

installer/
  setup.nsi     NSIS wizard script (the whole install, one package)
  helper.cs     windowless helper: ACLs, kill tray, DeviceSelector, audio restart
  build.ps1     builds cargo exe + helper + setup.exe -> dist\
  assets/       config.txt, preset.txt, EqualizerAPO installer, helper.exe

media/
  demo.gif      animated demo (real page, real interactions)
  gui.png       static hero screenshot

tools/gif/      headless-Chrome frame capture + GIF encoder for the demo

dist/
  snake-setup.exe   the packaged installer (run this)
```