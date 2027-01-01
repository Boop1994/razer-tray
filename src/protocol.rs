//! Direct USB HID protocol for Razer peripherals (VID `0x1532`).
//!
//! Frame layout (90 bytes, feature reports — compiled from the OpenRazer /
//! razercfg reverse-engineering effort, see README):
//!
//! ```text
//! [0]    status      (0x00 in requests; response code in replies)
//! [1]    transaction / routing id (device-generation specific)
//! [2..3] remaining packets (big-endian, 0 = single packet)
//! [4]    protocol type (0x00)
//! [5]    data size (argument byte count)
//! [6]    command class
//! [7]    command id
//! [8..88]  arguments (80 bytes, zero-padded)
//! [88]   CRC — XOR over bytes 2..=87 (config `crc_from`, default 2)
//! [89]   reserved (0x00)
//! ```
//!
//! NOTE: some device generations document the CRC over bytes 1..=86 instead;
//! `config.crc_from` lets you flip that without a rebuild.
//!
//! All reads/writes are serialised behind a `Mutex` and paced ≥7 ms apart so
//! concurrent requests never collide on the wireless dongle.
//!
//! Windows HID layer (published by hidapi / OpenRGB / LibreHardwareMonitor,
//! confirmed against bus captures):
//!   * `HidD_SetFeature`/`HidD_GetFeature` take a **91-byte** buffer:
//!     buffer[0] = report id (0x00), buffer[1..91] = the 90-byte frame.
//!   * The control collection is the one whose `FeatureReportByteLength` is
//!     91 (for the Viper V3 Pro that's the *mouse* collection, which Windows
//!     holds exclusively — open with zero access rights; feature reports
//!     still work through such a handle).
//!   * Devices answer 0x01 (BUSY) while they think — right after enumeration
//!     a mouse can stay busy for ~0.4 s — so BUSY is polled, not an error.
//!   * Virtual mirror devices (RZVIRTUAL/RZCONTROL nodes left by Razer
//!     drivers) share the VID/PID and are skipped.

use anyhow::{bail, Context, Result};
use std::ffi::{c_void, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};

use crate::caps::{self, ActionCaps, DeviceCaps, DeviceKind};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HidD_FlushQueue, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature,
    HidD_GetHidGuid, HidD_GetPreparsedData, HidD_GetProductString, HidD_SetFeature,
    HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS, PHIDP_PREPARSED_DATA,
};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use crate::config::Config;

pub const RAZER_VID: u16 = 0x1532;
pub const FRAME_LEN: usize = 90;

/// Response status codes (byte 0 of a reply).
pub const STATUS_UNKNOWN: u8 = 0x00; // pending / no data
pub const STATUS_BUSY: u8 = 0x01;
pub const STATUS_OK: u8 = 0x02;
pub const STATUS_FAIL: u8 = 0x03;
pub const STATUS_UNSUPPORTED: u8 = 0x05;

// ---------------------------------------------------------------------------
// Frame
// ---------------------------------------------------------------------------

/// 90-byte Razer HID report frame. All fields are `u8` so `#[repr(C)]`
/// gives exactly the byte layout above with no padding.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RazerFrame {
    pub status: u8,
    pub transaction_id: u8,
    pub remaining: [u8; 2],
    pub protocol_type: u8,
    pub data_size: u8,
    pub cmd_class: u8,
    pub cmd_id: u8,
    pub args: [u8; 80],
    pub crc: u8,
    pub reserved: u8,
}

impl RazerFrame {
    pub fn zeroed() -> Self {
        Self {
            status: 0,
            transaction_id: 0,
            remaining: [0, 0],
            protocol_type: 0,
            data_size: 0,
            cmd_class: 0,
            cmd_id: 0,
            args: [0; 80],
            crc: 0,
            reserved: 0,
        }
    }

    /// Build a request frame: header + up to 80 argument bytes + CRC.
    pub fn build(txn: u8, class: u8, cmd: u8, args: &[u8], crc_from: u8) -> Self {
        let mut f = Self::zeroed();
        f.transaction_id = txn;
        f.data_size = args.len().min(80) as u8;
        f.cmd_class = class;
        f.cmd_id = cmd;
        let n = args.len().min(80);
        f.args[..n].copy_from_slice(&args[..n]);
        f.crc = f.compute_crc(crc_from);
        f
    }

    /// XOR CRC. `from` is the first byte index included (default 2, i.e.
    /// bytes `2..=87` inclusive, stored in byte 88).
    pub fn compute_crc(&self, from: u8) -> u8 {
        let bytes = unsafe {
            std::slice::from_raw_parts(
                self as *const Self as *const u8,
                FRAME_LEN,
            )
        };
        let start = (from as usize).clamp(1, 87);
        bytes[start..=87].iter().fold(0u8, |acc, b| acc ^ *b)
    }

    pub fn as_bytes(&self) -> &[u8; FRAME_LEN] {
        unsafe { &*(self as *const Self as *const [u8; FRAME_LEN]) }
    }

    pub fn as_mut_bytes(&mut self) -> &mut [u8; FRAME_LEN] {
        unsafe { &mut *(self as *mut Self as *mut [u8; FRAME_LEN]) }
    }
}

// ---------------------------------------------------------------------------
// Device quirk table
// ---------------------------------------------------------------------------

/// Everything model-specific lives here. Adding a device = one entry below
/// (or a 2-line `[device_overrides."key"]` block in config.toml).
#[derive(Debug, Clone)]
pub struct DeviceProfile {
    pub key: &'static str,
    pub name: &'static str,
    pub pid: u16,
    /// false = placeholder PID, confirm with `--probe` and override in TOML.
    pub pid_confirmed: bool,
    /// Routing byte 1 of the frame (device-generation specific).
    pub transaction_id: u8,
    /// HyperPolling (class 0x00 id 0x40/0xC0) instead of classic polling.
    pub hyper_polling: bool,
    /// Legacy FX frame format flag (superseded by the 0x0F family).
    #[allow(dead_code)]
    pub extended_fx: bool,
    /// LED target id for effects/brightness. 0x00 = whole device (what
    /// Synapse drives on mouse and keyboard alike).
    pub led_type: u8,
    pub supports_dpi: bool,
    pub supports_polling: bool,
    pub supports_rgb: bool,
    pub supports_battery: bool,
    /// Device class — drives which menu sections appear + probe report labels.
    pub kind: DeviceKind,
    /// Sensor ceiling in DPI for this model (0 = no DPI control). Menu presets
    /// above this are hidden; "Custom DPI…" caps at it.
    pub max_dpi: u32,
    /// Polling rates the firmware accepts, Hz ascending (empty = no control).
    pub polling_rates: &'static [u32],
    /// Snap Tap (SOCD) support — Huntsman V3 Pro family only so far.
    pub snap_tap: bool,
}

/// Built-in table. PIDs marked `UNCONFIRMED` are placeholders — run
/// `snake --probe`, then pin the real PID via
/// `[device_overrides."<key>"] pid = 0x....` in config.toml.
pub const BUILT_IN_DEVICES: &[DeviceProfile] = &[
    DeviceProfile {
        key: "viper-v3-pro-wireless",
        name: "Razer Viper V3 Pro",
        pid: 0x00C1, // observed on this machine (USB\VID_1532&PID_00C1)
        pid_confirmed: true,
        transaction_id: 0x1F, // modern 2021+ generation
        hyper_polling: true,  // HyperPolling / HyperSpeed
        extended_fx: true,
        led_type: 0x00, // whole device
        supports_dpi: true,
        supports_polling: true,
        // V3 Pro mouse firmware rejects the ENTIRE 0x0F lighting family
        // (verified with --fxtest: every variant answers UNSUPPORTED, all
        // LED ids, all txn ids). Mouse logo lighting is gated behind
        // Synapse firmware — no HID path exists.
        supports_rgb: false,
        supports_battery: true,
        kind: DeviceKind::Mouse,
        max_dpi: 30_000, // Focus Pro 30K sensor
        polling_rates: caps::RATES_HYPER,
        snap_tap: false,
    },
    DeviceProfile {
        key: "viper-v3-pro-wired",
        name: "Razer Viper V3 Pro (wired)",
        pid: 0x00C0, // alternate connection PID
        pid_confirmed: true,
        transaction_id: 0x1F,
        hyper_polling: false,
        extended_fx: true,
        led_type: 0x00,
        supports_dpi: true,
        supports_polling: true,
        supports_rgb: false, // same firmware gating as the wireless variant
        supports_battery: true,
        kind: DeviceKind::Mouse,
        max_dpi: 30_000, // same mouse as the wireless variant
        // User-verified: the USB link caps at 1 kHz even though the wireless
        // (dongle) link reaches 8 kHz — never offer rates this link can't do.
        polling_rates: caps::RATES_CLASSIC,
        snap_tap: false,
    },
    DeviceProfile {
        key: "huntsman-v3-pro-tkl",
        name: "Razer Huntsman V3 Pro Tenkeyless",
        pid: 0x02A7, // observed on this machine (USB\VID_1532&PID_02A7)
        pid_confirmed: true,
        transaction_id: 0x1F, // modern generation (openrazer uses 0x1F for Huntsman V2/V3)
        hyper_polling: true,  // 8000 Hz HyperPolling keyboard
        extended_fx: true,
        led_type: 0x00, // whole device (backlight is 0x05, but 0x00 covers all)
        supports_dpi: false,
        supports_polling: true,
        supports_rgb: true,
        supports_battery: false,
        kind: DeviceKind::Keyboard,
        max_dpi: 0, // keyboards have no DPI sensor
        polling_rates: caps::RATES_HYPER, // 8 kHz HyperPolling keyboard
        snap_tap: true,                   // the SOCD family this profile exists for
    },
    DeviceProfile {
        key: "mako-x-speakers",
        name: "Razer Mako X speakers",
        pid: 0x05AD, // observed on this machine — Actions-based
                     // (USB\VID_1532&PID_05AD "ACTIONS-DEV-SN0"); likely exposes
                     // no Razer control surface — the scan will confirm.
        pid_confirmed: true,
        transaction_id: 0xFF,
        hyper_polling: false,
        extended_fx: true,
        led_type: 0x00,
        supports_dpi: false,
        supports_polling: false,
        supports_rgb: true,
        supports_battery: false,
        kind: DeviceKind::Speaker,
        max_dpi: 0,
        polling_rates: &[],
        snap_tap: false,
    },
];

/// Built-in table merged with TOML overrides, keyed by profile key.
pub fn effective_profiles(cfg: &Config) -> Vec<DeviceProfile> {
    BUILT_IN_DEVICES
        .iter()
        .map(|p| {
            let mut p = p.clone();
            if let Some(o) = cfg.device_overrides.get(p.key) {
                if let Some(v) = o.name.as_deref() {
                    // leak-free: names come from a &'static-ish box; keep as leaked static
                    p.name = Box::leak(v.to_string().into_boxed_str());
                }
                if let Some(v) = o.pid {
                    p.pid = v;
                    p.pid_confirmed = true;
                }
                if let Some(v) = o.transaction_id {
                    p.transaction_id = v;
                }
                if let Some(v) = o.hyper_polling {
                    p.hyper_polling = v;
                }
                if let Some(v) = o.extended_fx {
                    p.extended_fx = v;
                }
                if let Some(v) = o.led_type {
                    p.led_type = v;
                }
                if let Some(v) = o.supports_dpi {
                    p.supports_dpi = v;
                }
                if let Some(v) = o.supports_polling {
                    p.supports_polling = v;
                }
                if let Some(v) = o.supports_rgb {
                    p.supports_rgb = v;
                }
                if let Some(v) = o.supports_battery {
                    p.supports_battery = v;
                }
                if let Some(v) = o.max_dpi {
                    p.max_dpi = v;
                }
                if let Some(v) = o.snap_tap {
                    p.snap_tap = v;
                }
                if let Some(v) = &o.polling_rates {
                    let mut rates = v.clone();
                    rates.sort_unstable();
                    rates.dedup();
                    p.polling_rates = Box::leak(rates.into_boxed_slice());
                }
            }
            p
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Raw HID plumbing (windows-sys)
// ---------------------------------------------------------------------------

/// `HANDLE` is not `Send`; this wrapper makes the bus shareable across the
/// tray + battery threads while the `Mutex` guarantees exclusive access.
struct HidHandle(HANDLE);

/// Close the OS handle when the connection is dropped. `reconnect()` discards
/// stale `Conn` handles on purpose, so a re-enumeration must not leak them.
impl Drop for HidHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}
unsafe impl Send for HidHandle {}
unsafe impl Sync for HidHandle {}

/// One enumerated HID interface belonging to a Razer device.
#[derive(Debug, Clone)]
pub struct HidInterface {
    pub vid: u16,
    pub pid: u16,
    pub usage_page: u16,
    pub usage: u16,
    /// `FeatureReportByteLength` from HidP caps (91 = carries the control
    /// protocol's feature reports; 0 = no feature reports).
    pub feature_len: u32,
    /// Enumeration order index (HID collection order).
    pub interface_index: usize,
    pub product: String,
    pub path: OsString,
    /// Diagnostic note (e.g. caps query failure) — empty when healthy.
    pub note: String,
}

/// True for device paths belonging to Razer's *virtual* bus mirrors
/// (RZVIRTUAL/RZCONTROL nodes created by Razer drivers — they may persist
/// after uninstalling Synapse). They share the real device's VID/PID and
/// must never be used for control.
fn is_virtual_path(path: &OsString) -> bool {
    let s = path.to_string_lossy().to_lowercase();
    s.contains("rzvirtual") || s.contains("rzcontrol")
}

/// The control collection of a device: the collection whose feature report
/// is 91 bytes (report id + 90-byte frame), and which is not a virtual mirror.
fn is_control_collection(i: &HidInterface) -> bool {
    i.feature_len == (FRAME_LEN + 1) as u32 && !is_virtual_path(&i.path)
}

fn wide(path: &OsString) -> Vec<u16> {
    path.encode_wide().chain(std::iter::once(0)).collect()
}

fn open_hid(path: &OsString) -> Result<HidHandle> {
    let w = wide(path);
    // Open with ZERO access rights + share read/write: Windows holds the
    // mouse/keyboard collections exclusively, and a GENERIC_READ|WRITE open
    // would fail. Feature reports (HidD_SetFeature/GetFeature) still work
    // through a zero-access handle — this is exactly what hidapi does.
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        bail!(
            "CreateFile failed for {:?} (Win32 error {})",
            path,
            unsafe { GetLastError() }
        );
    }
    Ok(HidHandle(h))
}

fn product_string(handle: HANDLE) -> String {
    let mut buf = [0u16; 256];
    let ok = unsafe {
        HidD_GetProductString(handle, buf.as_mut_ptr() as *mut c_void, (buf.len() * 2) as u32)
    };
    if ok == 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf)
        .trim_matches('\0')
        .to_string()
}

/// Enumerate every HID interface on the system (no VID filter). Returns the
/// interfaces plus per-interface diagnostics (detail/open failures) so the
/// scan can explain *why* nothing was found instead of failing silently.
fn enumerate_all_hid_interfaces() -> (Vec<HidInterface>, Vec<String>) {
    let mut hid_guid = GUID {
        data1: 0,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };
    unsafe { HidD_GetHidGuid(&mut hid_guid) };

    let set: HDEVINFO = unsafe {
        SetupDiGetClassDevsW(&hid_guid, std::ptr::null(), std::ptr::null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE)
    };
    if set as isize == -1 {
        return (
            Vec::new(),
            vec![format!(
                "SetupDiGetClassDevs failed (Win32 error {})",
                unsafe { GetLastError() }
            )],
        );
    }

    let mut out = Vec::new();
    let mut errors = Vec::new();
    let mut idx: u32 = 0;
    loop {
        let mut did = SP_DEVICE_INTERFACE_DATA {
            cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            InterfaceClassGuid: hid_guid,
            Flags: 0,
            Reserved: 0,
        };
        let ok = unsafe {
            SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &hid_guid, idx, &mut did)
        };
        if ok == 0 {
            break; // no more interfaces (or transient error — treat as end)
        }
        idx += 1;

        // Variable-length detail record; use an oversized buffer. The cbSize
        // *parameter* must be the size of the allocated buffer (not 0, not
        // just the struct size) — otherwise SetupDiGetDeviceInterfaceDetailW
        // fails and every interface is silently skipped.
        #[repr(C)]
        #[allow(non_snake_case)]
        struct DetailBuf {
            cbSize: u32,
            DevicePath: [u16; 512],
        }
        let mut detail = DetailBuf {
            cbSize: 8, // struct size on 64-bit (FIELD_OFFSET(DevicePath) + 1 wchar)
            DevicePath: [0; 512],
        };
        let ok = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                set,
                &did,
                &mut detail as *mut DetailBuf as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W,
                std::mem::size_of::<DetailBuf>() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            errors.push(format!(
                "interface #{idx}: detail query failed (Win32 error {})",
                unsafe { GetLastError() }
            ));
            continue;
        }
        let end = detail
            .DevicePath
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(detail.DevicePath.len());
        let path = OsString::from_wide(&detail.DevicePath[..end]);

        // Open briefly to read attributes + caps.
        let handle = match open_hid(&path) {
            Ok(h) => h,
            Err(e) => {
                errors.push(format!("interface #{idx}: open failed — {e}"));
                continue;
            }
        };
        let mut attrs = HIDD_ATTRIBUTES {
            Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
            VendorID: 0,
            ProductID: 0,
            VersionNumber: 0,
        };
        let attr_ok =
            unsafe { HidD_GetAttributes(handle.0, &mut attrs) } != 0;
        let (vid, pid) = if attr_ok {
            (attrs.VendorID, attrs.ProductID)
        } else {
            (0, 0)
        };

        let mut usage_page = 0u16;
        let mut usage = 0u16;
        let mut feature_len = 0u32;
        let mut note = String::new();
        let mut preparsed: PHIDP_PREPARSED_DATA = 0;
        let preparsed_ok = unsafe { HidD_GetPreparsedData(handle.0, &mut preparsed) } != 0;
        if !preparsed_ok {
            note = format!(
                "HidD_GetPreparsedData failed (Win32 error {})",
                unsafe { GetLastError() }
            );
        } else {
            let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
            if unsafe { HidP_GetCaps(preparsed, &mut caps) } == 0 {
                note = format!(
                    "HidP_GetCaps failed (Win32 error {})",
                    unsafe { GetLastError() }
                );
            } else {
                usage_page = caps.UsagePage;
                usage = caps.Usage;
                feature_len = caps.FeatureReportByteLength as u32;
            }
            unsafe { HidD_FreePreparsedData(preparsed) };
        }
        let product = product_string(handle.0);
        // handle closed by HidHandle::Drop

        out.push(HidInterface {
            vid,
            pid,
            usage_page,
            usage,
            feature_len,
            interface_index: out.len(),
            product,
            path,
            note,
        });
    }
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    (out, errors)
}

/// Enumerate every HID interface, returning only Razer (VID 0x1532) ones.
pub fn enumerate_razer_interfaces() -> Result<Vec<HidInterface>> {
    let (all, errors) = enumerate_all_hid_interfaces();
    if all.is_empty() && !errors.is_empty() {
        bail!("enumeration failed: {}", errors.join("; "));
    }
    Ok(all.into_iter().filter(|i| i.vid == RAZER_VID).collect())
}

/// Diagnostic listing of every HID interface Windows exposes (any VID) —
/// appended to the scan report when no Razer device is found.
pub fn enumerate_diag() -> Vec<String> {
    let (all, errors) = enumerate_all_hid_interfaces();
    let mut out = vec![format!(
        "DIAGNOSTIC — all HID interfaces Windows exposes ({} found):",
        all.len()
    )];
    for i in &all {
        out.push(format!(
            "  {:#06X}:{:#06X}  feature {}B  usage {:#04X}/{:#04X}  {:<28}  {}",
            i.vid,
            i.pid,
            i.feature_len,
            i.usage_page,
            i.usage,
            if i.product.is_empty() { "?" } else { &i.product },
            i.path.to_string_lossy()
        ));
    }
    for e in &errors {
        out.push(format!("  !! {e}"));
    }
    out
}

/// Raw feature-report exchange: SetFeature → poll GetFeature until the
/// device answers or `budget` elapses.
/// No profile/Mutex knowledge — used by the bus and by `--probe`.
///
/// Windows buffer quirk: feature reports carry a report-id byte, so the
/// buffer is 91 bytes — `buffer[0] = 0x00` (report id) and the 90-byte frame
/// lives at `buffer[1..91]`. The old code passed 90 bytes, which shifted the
/// whole frame by one and made every reply look like garbage.
///
/// BUSY (0x01) is not an error: devices answer it while they think (right
/// after enumeration a mouse can stay busy for ~0.4 s), so it is polled.
/// Only the final reply gets CRC-validated (busy replies carry stale CRCs).
fn raw_transact(
    handle: &HidHandle,
    frame: &RazerFrame,
    crc_from: u8,
    budget: Duration,
) -> Result<RazerFrame> {
    let mut buf = [0u8; FRAME_LEN + 1];
    buf[0] = 0; // report id
    buf[1..].copy_from_slice(frame.as_bytes());

    unsafe {
        HidD_FlushQueue(handle.0);
        if HidD_SetFeature(
            handle.0,
            buf.as_ptr() as *const c_void,
            buf.len() as u32,
        ) == 0
        {
            bail!(
                "HidD_SetFeature failed (Win32 error {})",
                GetLastError()
            );
        }
    }

    let mut resp = [0u8; FRAME_LEN + 1];
    let deadline = Instant::now() + budget;
    loop {
        let got = unsafe {
            HidD_GetFeature(
                handle.0,
                resp.as_mut_ptr() as *mut c_void,
                resp.len() as u32,
            )
        };
        if got == 0 {
            if Instant::now() >= deadline {
                bail!(
                    "device did not answer (HidD_GetFeature failed, Win32 error {})",
                    unsafe { GetLastError() }
                );
            }
            sleep(Duration::from_millis(10));
            continue;
        }
        let mut f = RazerFrame::zeroed();
        f.as_mut_bytes().copy_from_slice(&resp[1..]);
        if f.status == STATUS_BUSY {
            if Instant::now() >= deadline {
                bail!(
                    "device BUSY after {} ms (command {:02X}:{:02X})",
                    budget.as_millis(),
                    frame.cmd_class,
                    frame.cmd_id
                );
            }
            sleep(Duration::from_millis(10));
            continue;
        }
        // Lenient CRC validation: OK responses from some 2021+ devices carry
        // CRC=0; only hard-fail on a mismatched non-OK reply.
        if f.status != STATUS_OK && f.compute_crc(crc_from) != f.crc {
            bail!(
                "BAD_CRC in response (status {:#04X}, computed {:#04X}, frame {:#04X})",
                f.status,
                f.compute_crc(crc_from),
                f.crc
            );
        }
        return Ok(f);
    }
}

/// Standard transaction budget: generous enough for a device that wakes from
/// a slow idle/busy period.
const TX_BUDGET: Duration = Duration::from_millis(1200);

fn status_err(class: u8, cmd: u8, status: u8) -> anyhow::Error {
    match status {
        STATUS_BUSY => anyhow::anyhow!("device BUSY (command {class:02X}:{cmd:02X}) — retry"),
        STATUS_FAIL => anyhow::anyhow!("device reported FAIL (command {class:02X}:{cmd:02X})"),
        STATUS_UNSUPPORTED => anyhow::anyhow!(
            "command {class:02X}:{cmd:02X} UNSUPPORTED on this device"
        ),
        _ => anyhow::anyhow!(
            "unexpected response status {status:#04X} (command {class:02X}:{cmd:02X})"
        ),
    }
}

// ---------------------------------------------------------------------------
// Bus: Mutex-serialised access to one opened device
// ---------------------------------------------------------------------------

/// One opened control collection (a device that speaks the Razer protocol).
struct Conn {
    handle: HidHandle,
    profile: DeviceProfile,
    /// Set by the liveness probe after connect: the V3 Pro exposes TWO mouse
    /// interfaces when the dongle is plugged in and the cable is connected —
    /// the interface that is NOT the active link answers every query with
    /// "no data" (status 0x04). Routing and capability gating prefer live
    /// connections so a dead twin can never silently swallow a command.
    live: bool,
    #[allow(dead_code)] // kept for diagnostics
    path: OsString,
}

struct BusInner {
    /// All opened control collections, in profile-table order (mouse first).
    /// Every action routes to the first connection whose profile supports it
    /// — e.g. DPI/polling go to the mouse, lighting goes to the keyboard,
    /// because the V3 Pro mouse firmware rejects lighting commands entirely.
    conns: Vec<Conn>,
    /// Effective built-in + TOML-override table, built once at startup.
    profiles: Vec<DeviceProfile>,
    crc_from: u8,
    last_cmd: Instant,
}

/// One status-checked protocol exchange on a specific connection.
fn raw_xchg(
    conn: &Conn,
    inner: &BusInner,
    class: u8,
    cmd: u8,
    args: &[u8],
    txn_override: Option<u8>,
) -> Result<RazerFrame> {
    let txn = txn_override.unwrap_or(conn.profile.transaction_id);
    let frame = RazerFrame::build(txn, class, cmd, args, inner.crc_from);
    let resp = raw_transact(&conn.handle, &frame, inner.crc_from, TX_BUDGET)
        .with_context(|| format!("HID exchange {class:02X}:{cmd:02X}"))?;
    // Only STATUS_OK counts as success. A dongle interface whose mouse link
    // is dead answers every query with status 0x04 ("no data") — treating
    // that as success silently swallows commands meant for the real device
    // (the "selected 8 kHz but the mouse stayed at 1 kHz" bug).
    if resp.status != STATUS_OK {
        return Err(status_err(class, cmd, resp.status));
    }
    Ok(resp)
}

/// Mark each connection live or dead by issuing its natural read query.
/// The V3 Pro exposes two mouse interfaces when the dongle is plugged in and
/// the cable is connected; the interface that is NOT the active link answers
/// every query with "no data" (status 0x04). A dead twin must never swallow
/// commands, so routing and capability gating prefer live connections.
fn probe_liveness(conns: &mut [Conn], crc_from: u8) {
    for c in conns.iter_mut() {
        let (class, id) = if c.profile.supports_polling {
            (0x00, if c.profile.hyper_polling { 0xC0 } else { 0x85 })
        } else {
            (0x00, 0x81) // firmware query — every Razer control surface answers it
        };
        let frame = RazerFrame::build(c.profile.transaction_id, class, id, &[], crc_from);
        let ok = matches!(
            raw_transact(&c.handle, &frame, crc_from, TX_BUDGET),
            Ok(f) if f.status == STATUS_OK
        );
        c.live = ok;
    }
}

fn names_locked(inner: &BusInner) -> String {
    if inner.conns.is_empty() {
        "no device".into()
    } else {
        inner
            .conns
            .iter()
            .map(|c| c.profile.name)
            .collect::<Vec<_>>()
            .join(" + ")
    }
}

/// Serialises every HID read/write behind a single `Mutex` so concurrent
/// requests (tray click + battery poll) never collide on wireless dongles.
pub struct RazerBus {
    inner: Mutex<BusInner>,
}

/// One entry of the multi-device battery pass (see [`RazerBus::batteries`]).
#[derive(Debug, Clone)]
pub struct DeviceBattery {
    /// Profile name ("Razer Viper V3 Pro").
    pub name: &'static str,
    pub kind: DeviceKind,
    /// `None` = the device did not answer the battery query (wired-only
    /// model, deep sleep, or no battery surface at all) — callers hide it
    /// rather than show a bogus number.
    pub pct: Option<u8>,
}

impl RazerBus {
    pub fn new(cfg: &Config) -> Self {
        Self {
            inner: Mutex::new(BusInner {
                conns: Vec::new(),
                profiles: effective_profiles(cfg),
                crc_from: cfg.crc_from,
                last_cmd: Instant::now() - Duration::from_secs(60),
            }),
        }
    }

    pub fn device_name(&self) -> String {
        names_locked(&self.inner.lock().unwrap())
    }

    /// Display names of the connected mouse and keyboard (first of each kind),
    /// for the GUI's "Detected devices" panel. `None` = nothing of that kind.
    pub fn names_by_kind(&self) -> (Option<String>, Option<String>) {
        let inner = self.inner.lock().unwrap();
        let mut mouse: Option<&str> = None;
        let mut kb: Option<&str> = None;
        for c in &inner.conns {
            match c.profile.kind {
                DeviceKind::Mouse if mouse.is_none() => mouse = Some(c.profile.name),
                DeviceKind::Keyboard if kb.is_none() => kb = Some(c.profile.name),
                _ => {}
            }
        }
        (mouse.map(str::to_string), kb.map(str::to_string))
    }

    pub fn connected(&self) -> bool {
        !self.inner.lock().unwrap().conns.is_empty()
    }

    /// Capability snapshot for tray gating: which connected device would
    /// handle the DPI / polling / Snap Tap actions, and what it supports.
    /// `None` = no connected device handles that action → the menu hides the
    /// whole section instead of offering options that would fail.
    pub fn action_caps(&self) -> ActionCaps {
        let inner = self.inner.lock().unwrap();
        let of = |p: &DeviceProfile| DeviceCaps {
            kind: p.kind,
            max_dpi: p.max_dpi,
            polling: p.polling_rates,
            snap_tap: p.snap_tap,
        };
        let cap = |c: &Conn| of(&c.profile);
        // Live connections win: with the dongle AND cable both plugged in, the
        // caps must describe the link the mouse is actually running on — the
        // wired link caps at 1 kHz, the wireless link exposes the full ladder.
        ActionCaps {
            dpi: inner
                .conns
                .iter()
                .filter(|c| c.profile.supports_dpi && c.profile.max_dpi >= 50)
                .min_by_key(|c| !c.live)
                .map(cap),
            polling: inner
                .conns
                .iter()
                .filter(|c| c.profile.supports_polling && !c.profile.polling_rates.is_empty())
                .min_by_key(|c| !c.live)
                .map(cap),
            snap: inner
                .conns
                .iter()
                .filter(|c| c.profile.snap_tap)
                .min_by_key(|c| !c.live)
                .map(cap),
        }
    }

    /// Enumerate 0x1532 interfaces and open EVERY control collection
    /// (91-byte feature report, virtual RZVIRTUAL/RZCONTROL mirrors skipped)
    /// against the profile table; unmatched control collections get a generic
    /// profile. Returns a summary of the connected device names.
    pub fn connect_first(&self) -> Result<String> {
        {
            let mut inner = self.inner.lock().unwrap();
            if !inner.conns.is_empty() {
                // Hotplug: the user may have plugged/unplugged the cable since the
                // last scan — which mouse link is live (and its polling caps) can
                // flip. Re-probe so routing and capability gating stay truthful.
                let crc_from = inner.crc_from;
                probe_liveness(&mut inner.conns, crc_from);
                return Ok(names_locked(&inner));
            }
        }
        self.connect_fresh()
    }

    /// Drop every handle and re-enumerate from scratch.
    ///
    /// Handles opened at startup go stale when a device is surprise-removed
    /// (USB selective suspend, dongle re-pairing, sleep/wake): the HID node
    /// survives, enumeration keeps finding it, but every exchange on the old
    /// handle then fails at `HidD_SetFeature` forever — which is what pinned
    /// the battery readout at N/A. The tray self-heal and "Re-apply settings
    /// now" call this instead of `connect_first`, whose early return would
    /// otherwise keep the dead handles alive.
    pub fn reconnect(&self) -> Result<String> {
        self.inner.lock().unwrap().conns.clear();
        self.connect_fresh()
    }

    /// Full scan + open + transaction/liveness pass. Caller must NOT hold the
    /// bus lock (the trailing driver-mode guard re-locks it).
    fn connect_fresh(&self) -> Result<String> {
        let mut inner = self.inner.lock().unwrap();

        let ifaces = enumerate_razer_interfaces()
            .context("enumerating 0x1532 HID interfaces")?;
        if ifaces.is_empty() {
            bail!("no Razer (0x1532) HID device found — is it plugged in / paired?");
        }

        // Control collections in profile-table order (deterministic).
        let mut conns: Vec<Conn> = Vec::new();
        for p in &inner.profiles {
            let Some(iface) = ifaces.iter().find(|i| {
                is_control_collection(i) && !is_virtual_path(&i.path) && i.pid == p.pid
            }) else {
                continue;
            };
            if let Ok(handle) = open_hid(&iface.path) {
                conns.push(Conn {
                    handle,
                    profile: p.clone(),
                    live: true, // refined by probe_liveness below
                    path: iface.path.clone(),
                });
            }
        }

        // Unmatched control collections: generic profile (all features on,
        // best effort) so unknown Razer devices still work.
        let matched: Vec<u16> = conns.iter().map(|c| c.profile.pid).collect();
        for i in &ifaces {
            if !is_control_collection(i) || is_virtual_path(&i.path) || matched.contains(&i.pid) {
                continue;
            }
            let name: &'static str = if i.product.is_empty() {
                "Razer device (generic)"
            } else {
                Box::leak(i.product.clone().into_boxed_str())
            };
            // Capability-aware defaults: classify the device from its product
            // name and only enable the sections it actually has (a headset gets
            // no DPI menu, an unknown device gets the conservative classic
            // ladder — never dead options).
            let inferred = caps::infer(name);
            let profile = DeviceProfile {
                key: "generic",
                name,
                pid: i.pid,
                pid_confirmed: false,
                transaction_id: 0x1F,
                hyper_polling: false,
                extended_fx: true,
                led_type: 0x00,
                supports_dpi: inferred.max_dpi >= 50,
                supports_polling: !inferred.polling.is_empty(),
                supports_rgb: true,
                supports_battery: inferred.kind != DeviceKind::Speaker,
                kind: inferred.kind,
                max_dpi: inferred.max_dpi,
                polling_rates: inferred.polling,
                snap_tap: inferred.snap_tap,
            };
            if let Ok(handle) = open_hid(&i.path) {
                conns.push(Conn {
                    handle,
                    profile,
                    live: true, // refined by probe_liveness below
                    path: i.path.clone(),
                });
            }
        }

        if conns.is_empty() {
            bail!(
                "found Razer interfaces but none expose a 91-byte control collection \
                 (feature report) — run --probe for details"
            );
        }

        // Devices can stay BUSY for ~0.4 s right after enumeration; one
        // settle sleep covers all opens (they happen within microseconds).
        sleep(Duration::from_millis(450));

        // Verify the transaction id on every connection: known profiles are
        // usually right, but generic/unknown devices get the same candidate
        // walk --probe uses (safe serial reads only, no writes). If nothing
        // answers, the profile default stays in place.
        for c in &mut conns {
            for &t in &PROBE_TXN_CANDIDATES {
                if let Some(f) =
                    probe_raw(&c.handle, t, 0x00, 0x82, &[], inner.crc_from, PROBE_DISCOVER_BUDGET)
                {
                    if f.status == STATUS_OK {
                        c.profile.transaction_id = t;
                        break;
                    }
                }
            }
        }

        // Liveness pass (see probe_liveness): with the dongle AND the cable
        // both plugged in, exactly one mouse link is real — mark the rest dead
        // so routing and caps prefer the live one.
        probe_liveness(&mut conns, inner.crc_from);

        inner.conns = conns;
        inner.last_cmd = Instant::now() - Duration::from_secs(60);
        let name = names_locked(&inner);
        drop(inner);
        // Driver-mode guard (docs section 4.6) — runs after the lock is
        // released because the exchanges re-lock the bus.
        self.ensure_normal_modes();
        Ok(name)
    }

    /// Run `f` against connected devices whose profile satisfies `pred`,
    /// live connections first, with command pacing applied. A dead twin (the
    /// dongle interface while the mouse runs on its cable, say) answers "no
    /// data" and is skipped in favour of the live link. Errors from a live
    /// device win the error report, so the user sees the real refusal instead
    /// of a dead interface's noise.
    fn with_device<R>(
        &self,
        pred: impl Fn(&DeviceProfile) -> bool,
        what: &str,
        f: impl Fn(&Conn, &BusInner) -> Result<R>,
    ) -> Result<R> {
        let mut inner = self.inner.lock().unwrap();
        let mut order: Vec<usize> = (0..inner.conns.len())
            .filter(|i| pred(&inner.conns[*i].profile))
            .collect();
        if order.is_empty() {
            bail!("no connected device supports {what}");
        }
        order.sort_by_key(|i| !inner.conns[*i].live); // stable: live conns first

        let mut last_err = anyhow::anyhow!("no connected device supports {what}");
        let mut live_err: Option<anyhow::Error> = None;
        for i in order {
            // Pace commands: ≥7 ms apart (standard inter-command timing).
            let elapsed = inner.last_cmd.elapsed();
            let wait = Duration::from_millis(7).saturating_sub(elapsed);
            if !wait.is_zero() {
                sleep(wait);
            }
            match f(&inner.conns[i], &inner) {
                Ok(r) => {
                    inner.last_cmd = Instant::now();
                    return Ok(r);
                }
                Err(e) => {
                    if inner.conns[i].live && live_err.is_none() {
                        live_err = Some(e);
                    } else {
                        last_err = e;
                    }
                }
            }
        }
        Err(live_err.unwrap_or(last_err))
    }

    /// Single status-checked exchange on the first connection supporting `pred`.
    fn transact_on(
        &self,
        pred: impl Fn(&DeviceProfile) -> bool,
        what: &str,
        class: u8,
        cmd: u8,
        args: &[u8],
        txn_override: Option<u8>,
    ) -> Result<RazerFrame> {
        self.with_device(pred, what, |conn, inner| {
            raw_xchg(conn, inner, class, cmd, args, txn_override)
        })
    }

    // -- queries ------------------------------------------------------------

    /// Battery percent (0..=100). Class 0x07 id 0x80.
    /// Confirmed on Viper V3 Pro: big-endian u16 at args[0..2] on a 0..=255
    /// scale (e.g. 0x00D7 → 84%).
    pub fn get_battery(&self) -> Result<u8> {
        let f = self.transact_on(|p| p.supports_battery, "battery reports", 0x07, 0x80, &[], None)?;
        let raw = u16::from_be_bytes([f.args[0], f.args[1]]);
        Ok(percent_from_raw(raw))
    }

    /// Query every connected device's battery in ONE pass (tray menu readout).
    /// Class 0x07 id 0x80 on every connection regardless of
    /// the profile's `supports_battery` flag: the Huntsman V3 Pro TKL profile
    /// ships wired-only, but the wireless variant does answer, and probing is
    /// cheap (a wired board refuses the query with a status error in one
    /// round-trip). Duplicate interfaces of the same model (the V3 Pro's
    /// wired/wireless twin pair) collapse to one entry, live link preferred.
    /// Devices that do not answer come back with `pct: None`.
    pub fn batteries(&self) -> Vec<DeviceBattery> {
        let mut inner = self.inner.lock().unwrap();
        let mut order: Vec<usize> = (0..inner.conns.len()).collect();
        order.sort_by_key(|i| !inner.conns[*i].live); // stable: live twins first
        let mut seen: Vec<&'static str> = Vec::new();
        let mut out: Vec<DeviceBattery> = Vec::new();
        for i in order {
            if seen.contains(&inner.conns[i].profile.key) {
                continue;
            }
            seen.push(inner.conns[i].profile.key);
            // Pace commands: ≥7 ms apart (standard inter-command timing).
            let wait = Duration::from_millis(7).saturating_sub(inner.last_cmd.elapsed());
            if !wait.is_zero() {
                sleep(wait);
            }
            let frame = RazerFrame::build(
                inner.conns[i].profile.transaction_id,
                0x07,
                0x80,
                &[],
                inner.crc_from,
            );
            let pct = match raw_transact(&inner.conns[i].handle, &frame, inner.crc_from, TX_BUDGET)
            {
                Ok(f) if f.status == STATUS_OK && f.args.len() >= 2 => {
                    Some(percent_from_raw(u16::from_be_bytes([f.args[0], f.args[1]])))
                }
                _ => None, // asleep, wired-only, or status error — no readout
            };
            inner.last_cmd = Instant::now();
            out.push(DeviceBattery {
                name: inner.conns[i].profile.name,
                kind: inner.conns[i].profile.kind,
                pct,
            });
        }
        out
    }

    /// Current DPI (X, Y). Class 0x04 id 0x85 — response layout UNCONFIRMED;
    /// parsed as big-endian u16 pairs at args[1..3] / args[3..5].
    #[allow(dead_code)] // read-side API; tray currently trusts applied values
    pub fn get_dpi(&self) -> Result<(u32, u32)> {
        let f = self.transact_on(|p| p.supports_dpi, "DPI", 0x04, 0x85, &[], None)?;
        let x = u16::from_be_bytes([f.args[1], f.args[2]]) as u32;
        let y = u16::from_be_bytes([f.args[3], f.args[4]]) as u32;
        if x == 0 && y == 0 {
            bail!(
                "GET_DPI returned zeros — layout may differ; raw args: {}",
                hex_args(&f.args)
            );
        }
        Ok((x, y))
    }

    /// Current polling rate in Hz. Class 0x00 id 0x85 (0xC0 for HyperPolling).
    /// Response layout (verified against a live V3 Pro): the HyperPolling 0xC0
    /// read answers `[00, code, ...]` — the rate code sits at args[1]; the
    /// classic 0x85 read answers `[code, ...]` at args[0].
    pub fn get_polling(&self) -> Result<u32> {
        self.with_device(|p| p.supports_polling, "polling rate", |conn, inner| {
            let hyper = conn.profile.hyper_polling;
            let (class, id) = if hyper { (0x00, 0xC0) } else { (0x00, 0x85) };
            let f = raw_xchg(conn, inner, class, id, &[], None)?;
            let code = if hyper { f.args[1] } else { f.args[0] };
            Ok(poll_rate_from_code(code, hyper))
        })
    }

    // -- writes ---------------------------------------------------------------

    /// Set X/Y DPI to the same value. Class 0x04 id 0x05 (7-byte form).
    /// Byte layout confirmed on Viper V3 Pro: [storage, x_hi, x_lo, y_hi,
    /// y_lo, 0, 0]; storage 0x01 persists (Synapse stores every user change).
    pub fn set_dpi(&self, dpi: u32) -> Result<()> {
        let v = dpi.clamp(50, 30_000) as u16;
        let args = [0x01, (v >> 8) as u8, v as u8, (v >> 8) as u8, v as u8, 0x00, 0x00];
        self.transact_on(|p| p.supports_dpi, "DPI", 0x04, 0x05, &args, None)?;
        Ok(())
    }

    /// Set polling rate. Classic: class 0x00 id 0x05. HyperPolling: id 0x40.
    /// Payload form VERIFIED on a live Viper V3 Pro (--polltest sweep): the
    /// HyperPolling write must be `[storage, code]` — a bare `[code]` is
    /// ACKed with status 0x02 but silently dropped (the 0xC0 readback never
    /// moves). Storage 0x01 persists the rate, exactly like the DPI write.
    pub fn set_polling(&self, hz: u32) -> Result<()> {
        self.with_device(|p| p.supports_polling, "polling rate", |conn, inner| {
            let hyper = conn.profile.hyper_polling;
            let code = poll_code_from_rate(hz, hyper)?;
            if hyper {
                raw_xchg(conn, inner, 0x00, 0x40, &[0x01, code], None)?;
            } else {
                raw_xchg(conn, inner, 0x00, 0x05, &[code], None)?;
            }
            Ok(())
        })
    }

    /// Polling-rate code sweep (`snake --polltest [pid]`).
    ///
    /// Writes each candidate rate code in turn, then reads the device back and
    /// dumps the raw response — this settles the true set/get code map on the
    /// real hardware instead of guessing from protocol docs. Default target:
    /// the first live mouse; a PID argument restricts the sweep to one device.
    /// Restores the device to 1 kHz at the end so the sweep is self-cleaning.
    pub fn poll_sweep_lines(&self, pid_filter: Option<u16>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        out.push("snake polling-rate code sweep".into());
        out.push("------------------------------------".into());
        if let Err(e) = self.connect_first() {
            out.push(format!("connect failed: {e}"));
            return out;
        }
        let inner = self.inner.lock().unwrap();

        // Target: explicit PID, else the first live mouse, else any live device
        // with polling control.
        let idx = pid_filter
            .and_then(|pid| inner.conns.iter().position(|c| c.profile.pid == pid))
            .or_else(|| {
                inner.conns.iter().position(|c| {
                    c.live
                        && c.profile.kind == caps::DeviceKind::Mouse
                        && c.profile.supports_polling
                })
            })
            .or_else(|| {
                inner
                    .conns
                    .iter()
                    .position(|c| c.live && c.profile.supports_polling)
            });
        let Some(i) = idx else {
            out.push("no connected device with polling control found".into());
            return out;
        };

        let conn = &inner.conns[i];
        let hyper = conn.profile.hyper_polling;
        let (set_id, get_id) = if hyper { (0x40u8, 0xC0u8) } else { (0x05, 0x85) };
        out.push(format!(
            "target: {}  PID {:#06X}  hyper={hyper}  live={}",
            conn.profile.name, conn.profile.pid, conn.live
        ));
        out.push(format!(
            "set command: 00:{set_id:02X}   read command: 00:{get_id:02X}   (txn {:#04X})",
            conn.profile.transaction_id
        ));

        // Read helper: dump whatever the get command answers, right now.
        let rd = |tag: &str| -> String {
            match raw_xchg(conn, &inner, 0x00, get_id, &[], None) {
                Ok(f) => format!("{tag}: status {:#04X} args [{}]", f.status, hex_args(&f.args)),
                Err(e) => format!("{tag}: NO RESPONSE ({e})"),
            }
        };

        if !hyper {
            // Classic devices: their code map is well established — simple sweep.
            for &code in &[0x08u8, 0x02, 0x01] {
                let w = match raw_xchg(conn, &inner, 0x00, set_id, &[code], None) {
                    Ok(f) => format!("status {:#04X}", f.status),
                    Err(e) => format!("ERR ({e})"),
                };
                sleep(Duration::from_millis(80));
                out.push(format!("  write {code:#04X} -> {w:<20}  {}", rd("readback")));
            }
            let _ = raw_xchg(conn, &inner, 0x00, set_id, &[0x01], None);
            sleep(Duration::from_millis(80));
            out.push(rd("  restore 1 kHz (0x01)"));
            return out;
        }

        // HyperPolling: every write ACKs (status 0x02) yet the 0xC0 readback
        // never moved — so run the decisive experiment: does the state settle
        // later, does the double-send protocol commit, does the payload need a
        // storage byte, and what does the classic 0x85 query say?
        out.push(rd("  baseline read         "));
        sleep(Duration::from_millis(300));
        out.push(rd("  baseline read #2      "));
        match raw_xchg(conn, &inner, 0x00, 0x85, &[], None) {
            Ok(f) => out.push(format!(
                "  classic 00:85 read     -> status {:#04X} args [{}]",
                f.status,
                hex_args(&f.args)
            )),
            Err(e) => out.push(format!("  classic 00:85 read     -> NO RESPONSE ({e})")),
        }

        for &(label, code) in &[("1k", 0x08u8), ("8k", 0x01u8)] {
            // A: plain single send; watch the readback settle over time.
            let w = match raw_xchg(conn, &inner, 0x00, set_id, &[code], None) {
                Ok(f) => format!("status {:#04X}", f.status),
                Err(e) => format!("ERR {e}"),
            };
            out.push(format!("  {label} A single-send    write -> {w}"));
            sleep(Duration::from_millis(100));
            out.push(rd(&format!("  {label} A   read @100ms")));
            sleep(Duration::from_millis(300));
            out.push(rd(&format!("  {label} A   read @400ms")));
            sleep(Duration::from_millis(800));
            out.push(rd(&format!("  {label} A   read @1.2s")));

            // B: double-send protocol (txn 0x00 then 0x01) — some HyperPolling
            // firmware only commits the rate on the second transaction.
            let _ = raw_xchg(conn, &inner, 0x00, set_id, &[code], Some(0x00));
            sleep(Duration::from_millis(8));
            let wb = raw_xchg(conn, &inner, 0x00, set_id, &[code], Some(0x01));
            match &wb {
                Ok(f) => out.push(format!(
                    "  {label} B double-send    write -> status {:#04X}",
                    f.status
                )),
                Err(e) => out.push(format!("  {label} B double-send    write -> ERR {e}")),
            }
            sleep(Duration::from_millis(100));
            out.push(rd(&format!("  {label} B   read @100ms")));
            sleep(Duration::from_millis(1100));
            out.push(rd(&format!("  {label} B   read @1.2s")));

            // C: storage-byte payload [0x01, code].
            let wc = raw_xchg(conn, &inner, 0x00, set_id, &[0x01, code], None);
            match &wc {
                Ok(f) => out.push(format!("  {label} C [01,code]      write -> status {:#04X}", f.status)),
                Err(e) => out.push(format!("  {label} C [01,code]      write -> ERR {e}")),
            }
            sleep(Duration::from_millis(1200));
            out.push(rd(&format!("  {label} C   read @1.2s")));
        }

        // Restore to 1 kHz with the proven [storage, code] payload (a bare
        // [code] would be ACKed but dropped — the config would stay stale).
        let _ = raw_xchg(conn, &inner, 0x00, set_id, &[0x01, 0x08], None);
        sleep(Duration::from_millis(200));
        out.push(rd("  restore 1 kHz ([01,08])  "));
        out
    }

    // -- lighting (class 0x0F, "extended matrix" family) -----------------------
    //
    // Confirmed for the Viper V3 Pro / Huntsman V3 Pro generation (immortalbob
    // Synapse USB capture + OpenRGB RazerController.cpp):
    //   effect      0F:02  [storage, led, effect, flags, rate, count, rgb...]
    //   brightness  0F:04  [storage, led, 0..255]     read back: 0F:84
    // Effect codes: 0x00 off, 0x01 static, 0x02 breathing, 0x03 spectrum,
    // 0x04 wave, 0x05 reactive, 0x08 custom-frame apply.
    // Class 0x03 effect ids (03:0A..03:0D) belong to the OLDER device family
    // and answer UNSUPPORTED here — the two families must never be mixed.
    //
    // The V3 Pro MOUSE firmware rejects the whole 0x0F family (verified with
    // --fxtest: every variant answers UNSUPPORTED on every LED id and txn id),
    // so those profiles set supports_rgb = false and lighting routes to the
    // first device that answers it (the Huntsman keyboard on this machine).
    // Mouse logo lighting stays behind Synapse firmware — no HID path exists.

    /// Send effect 0F:02. Storage 0x01 persists the setting (Synapse stores
    /// every user-initiated change the same way).
    fn fx_xchg(
        conn: &Conn,
        inner: &BusInner,
        effect: u8,
        flags: u8,
        rate: u8,
        colors: &[[u8; 3]],
    ) -> Result<()> {
        let mut args = vec![0x01, conn.profile.led_type, effect, flags, rate, colors.len() as u8];
        for c in colors {
            args.extend_from_slice(c);
        }
        raw_xchg(conn, inner, 0x0F, 0x02, &args, None)?;
        Ok(())
    }

    /// Apply one lighting effect (0F:02) on the first RGB-capable device.
    /// Parameter sets follow OpenRGB's extended-matrix builders exactly.
    pub fn set_fx(&self, effect: u8, flags: u8, rate: u8, colors: &[[u8; 3]]) -> Result<()> {
        self.with_device(
            |p| p.supports_rgb,
            "RGB lighting (that device's firmware doesn't expose lighting over \
             HID — use Synapse for it)",
            |conn, inner| Self::fx_xchg(conn, inner, effect, flags, rate, colors),
        )
    }

    /// Map a user-facing mode onto the firmware effect payload and apply it.
    /// Payload shapes follow OpenRGB's extended-matrix builders; the rate and
    /// flag values are the ones VERIFIED accepted by the Huntsman V3 Pro TKL
    /// firmware (0F:81 lists 00/01/02/03/04/05/06/07/0A/0B, but the payload
    /// scan shows each effect validates its parameters strictly):
    ///   wave      needs direction 0x01 (dir 0 is rejected) and no colours
    ///   reactive  rate must be 1..=4 (0x05+ rejected)
    ///   starlight rate must be <=4, sub-mode flags 0x01 = one colour
    ///   ripple    rate 0x28 (OpenRGB's 0x1E also plausible, 0x28 proven)
    /// Spectrum is colourless by design; off/static/breathing/fire as usual.
    pub fn set_rgb_mode(&self, mode: crate::config::RgbMode, color: [u8; 3]) -> Result<()> {
        let (effect, flags, rate, colors): (u8, u8, u8, Vec<[u8; 3]>) = match mode {
            crate::config::RgbMode::Off => (0x00, 0x00, 0x00, vec![]),
            crate::config::RgbMode::Static => (0x01, 0x00, 0x00, vec![color]),
            crate::config::RgbMode::Breathing => (0x02, 0x00, 0x28, vec![color]),
            crate::config::RgbMode::Spectrum => (0x03, 0x00, 0x28, vec![]),
            crate::config::RgbMode::Wave => (0x04, 0x01, 0x28, vec![]),
            crate::config::RgbMode::Reactive => (0x05, 0x00, 0x01, vec![color]),
            crate::config::RgbMode::Ripple => (0x06, 0x00, 0x28, vec![color]),
            crate::config::RgbMode::Starlight => (0x07, 0x01, 0x01, vec![color]),
            crate::config::RgbMode::Fire => (0x09, 0x00, 0x00, vec![color]),
        };
        self.set_fx(effect, flags, rate, &colors)
    }

    /// Ask the firmware which lighting effects it supports (OpenRGB's
    /// approach): 0F:80 lists the device's lighting regions, then 0F:81
    /// returns the effect ids each region accepts. The result is the
    /// intersection across regions. Returns None when the device doesn't
    /// answer (older firmware) — callers then keep every menu item enabled.
    pub fn supported_fx(&self) -> Option<Vec<u8>> {
        self.with_device(|p| p.supports_rgb, "RGB lighting", |conn, inner| {
            // Query frames carry a full-size (0x50) argument block, exactly
            // like OpenRGB's razer_create_report(0x0F, 0x80/0x81, 0x50).
            let mut regions: Vec<u8> = Vec::new();
            if let Ok(f) = raw_xchg(conn, inner, 0x0F, 0x80, &[0u8; 80], None) {
                let mut off = 0usize;
                while off + 4 < 80 && regions.len() < 16 {
                    let r = f.args[off];
                    if r == 0 {
                        break;
                    }
                    regions.push(r);
                    off += 5;
                }
            }
            if regions.is_empty() {
                regions.push(conn.profile.led_type);
            }
            let mut supported: Option<Vec<u8>> = None;
            for r in &regions {
                let mut req = [0u8; 80];
                req[0] = *r;
                let f = match raw_xchg(conn, inner, 0x0F, 0x81, &req, None) {
                    Ok(f) => f,
                    Err(_) => return Ok(None), // device doesn't implement the query
                };
                let n = (f.data_size as usize).min(f.args.len()).min(80);
                let eff: Vec<u8> = if n > 1 { f.args[1..n].to_vec() } else { Vec::new() };
                supported = Some(match supported {
                    None => eff,
                    Some(prev) => prev.into_iter().filter(|e| eff.contains(e)).collect(),
                });
            }
            // Empty list = device answered but claims no effects; treat as
            // "unknown" so the menu stays fully usable.
            Ok(supported.filter(|v| !v.is_empty()))
        })
        .ok()
        .flatten()
    }

    /// Snap Tap (SOCD: last input wins for a paired key group) toggle for the
    /// Huntsman V3 Pro family. Community-reverse-engineered command set
    /// (huntsman-v3-linux: class 0x02 id 0x21, args [profile, enabled, keyA,
    /// keyB], custom key ids A=31 D=33) — verified on the 8KHz variant, NOT
    /// officially documented for this PID. Written to profile 0 (RAM only):
    /// no flash wear, reverts when the keyboard loses power. The hardware
    /// fallback toggle is FN + Left Shift.
    pub fn set_snap_tap(&self, enabled: bool) -> Result<()> {
        self.with_device(
            |p| {
                p.pid == 0x02A7
                    || p.pid == 0x02A6
                    || p.pid == 0x02B0
                    || p.pid == 0x02D0
                    || p.pid == 0x02CF
            },
            "Snap Tap (Huntsman V3 Pro keyboards only)",
            |conn, inner| {
                raw_xchg(conn, inner, 0x02, 0x21, &[0x00, enabled as u8, 31, 33], None)?;
                Ok(())
            },
        )
    }

    /// Brightness 0..=100 percent -> device scale 0..255. Class 0x0F id 0x04,
    /// stored so it survives reconnects.
    pub fn set_brightness(&self, pct: u8) -> Result<()> {
        let v = (u32::from(pct.min(100)) * 255 / 100) as u8;
        self.with_device(
            |p| p.supports_rgb,
            "lighting brightness",
            |conn, inner| {
                raw_xchg(conn, inner, 0x0F, 0x04, &[0x01, conn.profile.led_type, v], None)?;
                Ok(())
            },
        )
    }

    /// Read the stored brightness back (0F:84). Diagnostics only.
    #[allow(dead_code)] // kept as typed API; the probe reads it via raw frames
    pub fn get_brightness(&self) -> Result<u8> {
        self.with_device(
            |p| p.supports_rgb,
            "lighting",
            |conn, inner| {
                let f = raw_xchg(conn, inner, 0x0F, 0x84, &[0x01, conn.profile.led_type], None)?;
                Ok(f.args[2])
            },
        )
    }

    /// Driver-mode guard (docs section 4.6): if a device was left in mode 0x03
    /// by a killed vendor process it waits for host software; switch it back
    /// to normal. Best-effort, runs once right after connect on every device.
    fn ensure_normal_modes(&self) {
        let mut inner = self.inner.lock().unwrap();
        for conn in &inner.conns {
            if let Ok(f) = raw_xchg(conn, &inner, 0x00, 0x84, &[], None) {
                if f.args[0] == 0x03 {
                    let _ = raw_xchg(conn, &inner, 0x00, 0x04, &[0x00, 0x00], None);
                }
            }
        }
        inner.last_cmd = Instant::now();
    }

    // -- info ------------------------------------------------------------------

    #[allow(dead_code)] // used by --probe via raw frames; kept as typed API
    pub fn get_serial(&self) -> Result<String> {
        let f = self.transact_on(|_| true, "serial", 0x00, 0x82, &[], None)?;
        let s: String = f
            .args
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| b as char)
            .collect();
        Ok(s)
    }

    #[allow(dead_code)] // used by --probe via raw frames; kept as typed API
    pub fn get_firmware(&self) -> Result<[u8; 2]> {
        let f = self.transact_on(|_| true, "firmware query", 0x00, 0x81, &[], None)?;
        Ok([f.args[0], f.args[1]])
    }
}

// ---------------------------------------------------------------------------
// Polling-rate code maps
// ---------------------------------------------------------------------------

fn poll_code_from_rate(hz: u32, hyper: bool) -> Result<u8> {
    if hyper {
        Ok(match hz {
            125 => 0x40,
            500 => 0x10,
            1000 => 0x08,
            2000 => 0x04,
            4000 => 0x02,
            // Halving pattern (0x40/0x10/0x08/0x04/0x02/0x01). The old
            // "8000 folds onto 0x02" guess made the mouse ignore 8 kHz and
            // stay at 1 kHz — 0x01 is the real code; the tray now reads the
            // rate back so any firmware refusal is visible instead of silent.
            8000 => 0x01,
            other => bail!("{other} Hz not supported on HyperPolling devices"),
        })
    } else {
        Ok(match hz {
            125 => 0x08,
            500 => 0x02,
            1000 => 0x01,
            other => bail!("{other} Hz not supported on classic polling devices"),
        })
    }
}

fn poll_rate_from_code(code: u8, hyper: bool) -> u32 {
    if hyper {
        match code {
            0x40 => 125,
            0x10 => 500,
            0x08 => 1000,
            0x04 => 2000,
            0x02 => 4000,
            0x01 => 8000,
            other => other as u32 * 100, // best-effort guess
        }
    } else {
        match code {
            0x08 => 125,
            0x02 => 500,
            0x01 => 1000,
            other => other as u32 * 100,
        }
    }
}

/// Battery raw (0..=255 scale, or already a percentage when ≤100) → percent.
/// Clamped at 100: a bogus raw above the 0..=255 scale would otherwise wrap
/// through `as u8` and show a nonsense number.
fn percent_from_raw(raw: u16) -> u8 {
    match raw {
        0 => 0,
        r if r <= 100 => r as u8,
        r => ((r as u32 * 100 / 255).min(100)) as u8,
    }
}

fn hex_args(args: &[u8]) -> String {
    args.iter()
        .take(16)
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// Apply-all
// ---------------------------------------------------------------------------

/// Apply DPI + polling + RGB + brightness from config. Each setting routes to
/// the first connected device whose profile supports it (mouse takes DPI and
/// polling, keyboard takes lighting). Returns a log of what succeeded/failed
/// (partial success is fine — devices differ).
pub fn apply_all(bus: &RazerBus, cfg: &Config) -> Vec<String> {
    let mut log = Vec::new();
    if !bus.connected() {
        log.push("no device connected — nothing applied".into());
        return log;
    }
    log.push(format!("devices: {}", bus.device_name()));

    // Clamp config to what the connected devices actually support — an
    // out-of-range default becomes a logged cap, not a silent firmware refusal.
    let caps = bus.action_caps();

    let dpi = match caps.dpi {
        Some(c) if cfg.dpi_preset_default > c.max_dpi => {
            log.push(format!(
                "DPI default {} exceeds sensor max {} — capping",
                cfg.dpi_preset_default, c.max_dpi
            ));
            c.max_dpi
        }
        _ => cfg.dpi_preset_default,
    };
    match bus.set_dpi(dpi) {
        Ok(()) => log.push(format!("DPI set to {dpi}")),
        Err(e) => log.push(format!("DPI failed: {e}")),
    }

    let hz = match caps.polling {
        Some(c) if !c.polling.contains(&cfg.polling_rate_hz) => {
            let best = c.polling[c.polling.len() - 1]; // ascending order
            log.push(format!(
                "{} Hz not supported by this device — using {best} Hz",
                cfg.polling_rate_hz
            ));
            best
        }
        _ => cfg.polling_rate_hz,
    };
    match bus.set_polling(hz) {
        Ok(()) => match bus.get_polling() {
            // Read-back: firmware can silently ignore rates the active link
            // can't carry (wired/charging caps at 1 kHz) — log the truth.
            Ok(actual) if actual != hz => log.push(format!(
                "polling: requested {hz} Hz — device reports {actual} Hz (firmware or link did not apply it)"
            )),
            Ok(actual) => log.push(format!("polling rate set to {actual} Hz (verified)")),
            Err(_) => log.push(format!("polling rate set to {hz} Hz (readback unavailable)")),
        },
        Err(e) => log.push(format!("polling failed: {e}")),
    }

    let (r, g, b) = cfg.rgb_color_bytes();
    match bus.set_rgb_mode(cfg.rgb_mode, [r, g, b]) {
        Ok(()) => log.push(format!("RGB mode: {}", cfg.rgb_mode.as_str())),
        Err(e) => log.push(format!("RGB failed: {e}")),
    }
    match bus.set_brightness(cfg.rgb_brightness) {
        Ok(()) => log.push(format!("RGB brightness: {}", cfg.rgb_brightness)),
        Err(e) => log.push(format!("brightness failed: {e}")),
    }
    if cfg.snap_tap {
        match caps.snap {
            None => log.push("Snap Tap: no Snap Tap-capable keyboard connected — skipped".into()),
            Some(_) => match bus.set_snap_tap(true) {
                Ok(()) => log.push("Snap Tap: re-applied (A+D, RAM)".into()),
                Err(e) => {
                    log.push(format!("Snap Tap failed: {e} (onboard: FN + Left Shift)"))
                }
            },
        }
    }

    log
}

// ---------------------------------------------------------------------------
// --probe
// ---------------------------------------------------------------------------

/// Candidate transaction ids to try when discovering a device's routing byte.
const PROBE_TXN_CANDIDATES: [u8; 8] = [0x1F, 0xFF, 0x3F, 0x9F, 0x00, 0x01, 0x80, 0x08];

fn probe_raw(
    handle: &HidHandle,
    txn: u8,
    class: u8,
    cmd: u8,
    args: &[u8],
    crc_from: u8,
    budget: Duration,
) -> Option<RazerFrame> {
    let frame = RazerFrame::build(txn, class, cmd, args, crc_from);
    // Pace like the bus does.
    sleep(Duration::from_millis(8));
    raw_transact(handle, &frame, crc_from, budget).ok()
}

/// Short budget for transaction-id discovery (8 candidates × 1.2 s would be
/// far too slow); generous budget for the actual reads.
const PROBE_DISCOVER_BUDGET: Duration = Duration::from_millis(500);

/// Enumerate all 0x1532 HID interfaces and run SAFE READ commands only
/// (serial, firmware, battery, DPI, polling, LED brightness). No writes.
/// Protocol reads run only on control collections (91-byte feature report);
/// everything else is listed for diagnostics.
/// Returns the report as lines so it can be printed (`--probe`) or saved to a
/// file from the tray ("Device scan" menu item).
pub fn probe_lines() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    out.push("snake device scan  (read-only, VID 0x1532)".into());
    out.push("-------------------------------------------".into());
    let ifaces = match enumerate_razer_interfaces() {
        Ok(v) => v,
        Err(e) => {
            out.push(format!("enumeration failed: {e}"));
            return out;
        }
    };
    if ifaces.is_empty() {
        out.push("No Razer (0x1532) HID interfaces found.".into());
        out.push("Check the device is plugged in / paired, then re-run.".into());
        out.push(String::new());
        out.extend(enumerate_diag());
        return out;
    }

    let cfg = Config::load().unwrap_or_default();
    let crc_from = cfg.crc_from;
    let profiles = effective_profiles(&cfg);

    for iface in &ifaces {
        out.push(String::new());
        out.push(format!(
            "interface #{}  VID {:#06X}  PID {:#06X}  usage page {:#06X}  usage {:#04X}  feature report {} bytes",
            iface.interface_index, iface.vid, iface.pid, iface.usage_page, iface.usage, iface.feature_len
        ));
        out.push(format!("  product : {}", iface.product));
        out.push(format!("  path    : {}", iface.path.to_string_lossy()));
        if !iface.note.is_empty() {
            out.push(format!("  note    : {}", iface.note));
        }
        if is_virtual_path(&iface.path) {
            out.push("  !! VIRTUAL mirror (RZVIRTUAL/RZCONTROL node left by Razer drivers) — skipped".into());
            continue;
        }
        if !is_control_collection(iface) {
            out.push("  (not a control collection — no 91-byte feature report; protocol reads skipped)".into());
            continue;
        }
        out.push("  CONTROL collection (this one speaks the Razer protocol)".into());

        let known = profiles.iter().find(|p| p.pid == iface.pid);
        match known {
            Some(p) if p.pid_confirmed => out.push(format!("  table   : {} (PID confirmed)", p.name)),
            Some(p) => out.push(format!(
                "  table   : {} (PID UNCONFIRMED — override via config.toml if wrong)",
                p.name
            )),
            None => out.push(format!(
                "  table   : no built-in entry for {:#06X} — add/override in config.toml",
                iface.pid
            )),
        }

        // Capability summary — exactly what the tray menu will offer for this
        // device (curated table entry, or product-name inference for PIDs it
        // doesn't know).
        let caps = match known {
            Some(p) => DeviceCaps {
                kind: p.kind,
                max_dpi: p.max_dpi,
                polling: p.polling_rates,
                snap_tap: p.snap_tap,
            },
            None => caps::infer(&iface.product),
        };
        let dpi_txt = if caps.max_dpi >= 50 {
            format!("DPI up to {}", caps.max_dpi)
        } else {
            "no DPI control".to_string()
        };
        let poll_txt = if caps.polling.is_empty() {
            "no polling control".to_string()
        } else {
            let rates = caps
                .polling
                .iter()
                .map(|r| r.to_string())
                .collect::<Vec<_>>()
                .join("/");
            format!("polling {rates} Hz")
        };
        let mut caps_txt = format!(
            "  caps    : {} — {dpi_txt} — {poll_txt}",
            caps.kind.as_str()
        );
        if caps.kind == DeviceKind::Keyboard {
            caps_txt.push_str(if caps.snap_tap {
                " — Snap Tap: yes"
            } else {
                " — Snap Tap: no"
            });
        }
        out.push(caps_txt);

        let handle = match open_hid(&iface.path) {
            Ok(h) => h,
            Err(e) => {
                out.push(format!("  !! could not open: {e}"));
                continue;
            }
        };
        // Let the device finish enumerating before the first command.
        sleep(Duration::from_millis(450));

        // Discover the working transaction id with a safe serial read.
        let mut txn_ok: Option<u8> = None;
        for &txn in &PROBE_TXN_CANDIDATES {
            if let Some(f) = probe_raw(&handle, txn, 0x00, 0x82, &[], crc_from, PROBE_DISCOVER_BUDGET) {
                if f.status == STATUS_OK {
                    txn_ok = Some(txn);
                    let serial: String = f
                        .args
                        .iter()
                        .take_while(|&&b| b != 0)
                        .map(|&b| b as char)
                        .collect();
                    out.push(format!("  serial  : {serial:?}  (txn {txn:#04X} works)"));
                    break;
                }
            }
        }
        let txn = txn_ok.unwrap_or(0x1F);
        if txn_ok.is_none() {
            out.push(format!("  serial  : no response to GET_SERIAL on any txn id (using {txn:#04X} for reads anyway)"));
        }

        // Safe reads. HyperPolling devices answer the polling query on 0xC0
        // (classic devices use 0x85).
        let poll_id = if known.map(|p| p.hyper_polling).unwrap_or(false) {
            0xC0
        } else {
            0x85
        };
        let reads: [(&str, u8, u8, &[u8]); 5] = [
            ("firmware", 0x00, 0x81, &[]),
            ("battery ", 0x07, 0x80, &[]),
            ("dpi     ", 0x04, 0x85, &[]),
            ("polling ", 0x00, poll_id, &[]),
            ("led brt ", 0x0F, 0x84, &[0x01, 0x00]),
        ];
        for (label, class, cmd, args) in reads {
            match probe_raw(&handle, txn, class, cmd, args, crc_from, TX_BUDGET) {
                Some(f) if f.status == STATUS_OK || f.status == STATUS_UNKNOWN => {
                    let extra = match (class, cmd) {
                        (0x07, 0x80) => {
                            let raw = u16::from_be_bytes([f.args[0], f.args[1]]);
                            format!("  -> {raw} raw / ~{}%", percent_from_raw(raw))
                        }
                        (0x04, 0x85) => {
                            let x = u16::from_be_bytes([f.args[1], f.args[2]]);
                            let y = u16::from_be_bytes([f.args[3], f.args[4]]);
                            format!("  -> x={x} y={y}")
                        }
                        (0x0F, 0x84) => format!("  -> {} / 255", f.args[2]),
                        _ => String::new(),
                    };
                    out.push(format!("  {label}: status {:#04X}  args [{}]{}", f.status, hex_args(&f.args), extra));
                }
                Some(f) => {
                    out.push(format!("  {label}: status {:#04X} (no data)", f.status));
                }
                None => {
                    out.push(format!("  {label}: no response"));
                }
            }
        }

    }

    out.push(String::new());
    out.push("Done. If a PID was wrong/missing, edit %APPDATA%\\snake\\config.toml:".into());
    out.push("  [device_overrides.\"<profile-key>\"]".into());
    out.push("  pid = 0x....   transaction_id = 0x..".into());
    out
}

/// Console entry point for `snake --probe`.
pub fn run_probe() -> Result<()> {
    for line in probe_lines() {
        println!("{line}");
    }
    Ok(())
}

/// Lighting-command sweep (`snake --fxtest [pid]`).
///
/// Probes a bounded list of effect/brightness variants on one device and
/// reports exactly what the firmware answers. Every write in this sweep
/// touches lighting only — DPI, polling and storage settings are never
/// probed here. Used to settle which command family a device actually
/// implements (class 0x03 legacy vs 0x0F extended matrix vs neither).
pub fn fx_sweep_lines(pid_filter: Option<u16>, crc_from: u8) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    out.push("snake lighting command sweep".into());
    out.push("-----------------------------------".into());

    let ifaces = match enumerate_razer_interfaces() {
        Ok(v) => v,
        Err(e) => {
            out.push(format!("enumeration failed: {e}"));
            return out;
        }
    };
    let ctrls: Vec<&HidInterface> = ifaces
        .iter()
        .filter(|i| is_control_collection(i) && !is_virtual_path(&i.path))
        .collect();
    let target = pid_filter
        .and_then(|pid| ctrls.iter().find(|i| i.pid == pid).copied())
        .or_else(|| ctrls.first().copied());
    let Some(iface) = target else {
        out.push("no control collections found".into());
        return out;
    };
    out.push(format!(
        "target: {}  PID {:#06X}",
        iface.product, iface.pid
    ));

    let handle = match open_hid(&iface.path) {
        Ok(h) => h,
        Err(e) => {
            out.push(format!("could not open: {e}"));
            return out;
        }
    };
    sleep(Duration::from_millis(450));

    // Discover the working transaction id with a safe serial read.
    let mut txn = PROBE_TXN_CANDIDATES[0];
    let mut txn_found = false;
    for &t in &PROBE_TXN_CANDIDATES {
        if let Some(f) = probe_raw(&handle, t, 0x00, 0x82, &[], crc_from, PROBE_DISCOVER_BUDGET) {
            if f.status == STATUS_OK {
                txn = t;
                txn_found = true;
                break;
            }
        }
    }
    out.push(format!(
        "txn: {txn:#04X}{}",
        if txn_found { "" } else { "  (no serial response; using default)" }
    ));

    // (label, class, cmd, args). Lighting-only payloads throughout.
    let variants: [(&str, u8, u8, &[u8]); 11] = [
        ("0F:02 static  storage0 led00", 0x0F, 0x02, &[0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0xFF, 0x00, 0x00]),
        ("0F:02 static  storage0 led04", 0x0F, 0x02, &[0x00, 0x04, 0x01, 0x00, 0x00, 0x01, 0xFF, 0x00, 0x00]),
        ("0F:02 static  storage1 led00", 0x0F, 0x02, &[0x01, 0x00, 0x01, 0x00, 0x00, 0x01, 0xFF, 0x00, 0x00]),
        ("0F:02 spectrum storage0", 0x0F, 0x02, &[0x00, 0x00, 0x03, 0x00, 0x28, 0x00]),
        ("0F:02 off     storage0", 0x0F, 0x02, &[0x00, 0x00, 0x00, 0x00, 0x00, 0x00]),
        ("0F:04 brightness 50% storage0 led00", 0x0F, 0x04, &[0x00, 0x00, 0x80]),
        ("0F:04 brightness 50% storage0 led04", 0x0F, 0x04, &[0x00, 0x04, 0x80]),
        ("0F:84 read brightness led00", 0x0F, 0x84, &[0x01, 0x00]),
        ("0F:84 read brightness led04", 0x0F, 0x84, &[0x01, 0x04]),
        ("03:0A legacy effect (baseline)", 0x03, 0x0A, &[0x00, 0x04, 0x06, 0xFF, 0x00, 0x00]),
        ("03:03 legacy brightness (baseline)", 0x03, 0x03, &[0x04, 0x50, 0x00]),
    ];
    for (label, class, cmd, args) in variants {
        match probe_raw(&handle, txn, class, cmd, args, crc_from, TX_BUDGET) {
            Some(f) => out.push(format!(
                "  {label:<42} -> status {:#04X}  args [{}]",
                f.status,
                hex_args(&f.args)
            )),
            None => out.push(format!(
                "  {label:<42} -> NO RESPONSE"
            )),
        }
    }

    // Retry the canonical static effect under a few alternate transaction ids
    // in case routing differs per class on this firmware.
    for &alt in &[0x00u8, 0x01, 0x08, 0xFF] {
        if alt == txn {
            continue;
        }
        match probe_raw(&handle, alt, 0x0F, 0x02, &[0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0xFF, 0x00, 0x00], crc_from, TX_BUDGET) {
            Some(f) => out.push(format!(
                "  0F:02 static via txn {alt:#04X}               -> status {:#04X}",
                f.status
            )),
            None => out.push(format!("  0F:02 static via txn {alt:#04X}               -> NO RESPONSE")),
        }
    }

    // Firmware supported-effects query (OpenRGB's 0F:80 + 0F:81 approach):
    // the device lists its lighting regions, then the effects each region
    // accepts. This is authoritative — the payload scan below can misjudge
    // effects whose payload differs from the static-red template.
    out.push("firmware supported-effects query (0F:80 / 0F:81):".into());
    match probe_raw(&handle, txn, 0x0F, 0x80, &[0u8; 80], crc_from, TX_BUDGET) {
        Some(f) if f.status == STATUS_OK => {
            let mut regions: Vec<u8> = Vec::new();
            let mut off = 0usize;
            while off + 4 < 80 && regions.len() < 16 {
                if f.args[off] == 0 {
                    break;
                }
                regions.push(f.args[off]);
                off += 5;
            }
            out.push(format!("  0F:80 -> OK, regions: {regions:?}"));
            for r in regions {
                let mut req = [0u8; 80];
                req[0] = r;
                match probe_raw(&handle, txn, 0x0F, 0x81, &req, crc_from, TX_BUDGET) {
                    Some(g) => {
                        let n = (g.data_size as usize).min(g.args.len()).min(80);
                        let eff = if n > 1 { &g.args[1..n] } else { &[] as &[u8] };
                        let effs: Vec<String> = eff.iter().map(|b| format!("{b:02X}")).collect();
                        out.push(format!(
                            "  0F:81 region {r:#04X} -> status {:#04X}, effects [{}]",
                            g.status,
                            effs.join(" ")
                        ));
                    }
                    None => out.push(format!("  0F:81 region {r:#04X} -> NO RESPONSE")),
                }
            }
        }
        Some(f) => out.push(format!(
            "  0F:80 -> status {:#04X} (query not implemented on this firmware)",
            f.status
        )),
        None => out.push("  0F:80 -> NO RESPONSE".into()),
    }

    // Effect-code scan: which 0F:02 effect ids does this firmware accept?
    // Payload = static red, storage 0 (volatile), rate 0x28 — representative
    // of how effects are driven; effects that ignore the payload still report
    // their accepted/unsupported status here.
    out.push("effect code scan (0F:02, storage 0, rate 0x28, red):".into());
    for effect in 0x00u8..=0x0F {
        let args = [0x00, 0x00, effect, 0x00, 0x28, 0x01, 0xFF, 0x00, 0x00];
        match probe_raw(&handle, txn, 0x0F, 0x02, &args, crc_from, TX_BUDGET) {
            Some(f) => out.push(format!(
                "  effect {effect:#04X} -> status {:#04X}  args [{}]",
                f.status,
                hex_args(&f.args)
            )),
            None => out.push(format!("  effect {effect:#04X} -> NO RESPONSE")),
        }
    }

    // Payload-variant matrix for the firmware-listed effects the generic
    // scan rejected: wave (no colours), reactive (rate/storage/LED sweep),
    // starlight (sub-mode flags), fire (baseline confirmation).
    out.push("payload variants (firmware-listed effects):".into());
    let fx_variants: [(&str, &[u8]); 9] = [
        // Reactive rate range (0x01 passed last round; 0x05+ rejected).
        ("react rate02 storage0 led00", &[0x00, 0x00, 0x05, 0x00, 0x02, 0x01, 0xFF, 0x00, 0x00]),
        ("react rate03 storage0 led00", &[0x00, 0x00, 0x05, 0x00, 0x03, 0x01, 0xFF, 0x00, 0x00]),
        ("react rate04 storage0 led00", &[0x00, 0x00, 0x05, 0x00, 0x04, 0x01, 0xFF, 0x00, 0x00]),
        // Starlight: low-rate hypothesis (reactive also needed rate <= 0x01-0x04).
        ("starl flags1 rate01 led00", &[0x00, 0x00, 0x07, 0x01, 0x01, 0x01, 0xFF, 0x00, 0x00]),
        ("starl flags0 rate01 count0", &[0x00, 0x00, 0x07, 0x00, 0x01, 0x00]),
        ("starl flags0 rate05 count0", &[0x00, 0x00, 0x07, 0x00, 0x05, 0x00]),
        (
            "starl flags2 rate01 2col",
            &[0x00, 0x00, 0x07, 0x02, 0x01, 0x02, 0xFF, 0x00, 0x00, 0x00, 0x00, 0xFF],
        ),
        ("starl flags1 rate05 led00", &[0x00, 0x00, 0x07, 0x01, 0x05, 0x01, 0xFF, 0x00, 0x00]),
        ("starl flags3 rate01 led00", &[0x00, 0x00, 0x07, 0x03, 0x01, 0x01, 0xFF, 0x00, 0x00]),
    ];
    for (label, args) in fx_variants {
        match probe_raw(&handle, txn, 0x0F, 0x02, args, crc_from, TX_BUDGET) {
            Some(f) => out.push(format!(
                "  {label:<38} -> status {:#04X}",
                f.status
            )),
            None => out.push(format!("  {label:<38} -> NO RESPONSE")),
        }
    }

    out
}

