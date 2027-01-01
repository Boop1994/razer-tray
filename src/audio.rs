//! Name of the Windows default output device — the speaker the user actually
//! hears ("Speakers (Realtek(R) Audio)") — read through the Core Audio device
//! enumerator (MMDeviceEnumerator -> GetDefaultAudioEndpoint -> property store).
//!
//! The tray publishes a snapshot every ~100 ms, so results are cached for a
//! few seconds; a name change only shows up after the cache expires (or an
//! app restart), which is fine for a settings panel.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{ERole, EDataFlow, IMMDeviceEnumerator};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::GUID;

/// CLSID_MMDeviceEnumerator (mmdeviceapi.h)
const CLSID_MMDEVICEENUMERATOR: GUID = GUID {
    data1: 0xBCDE0395,
    data2: 0xE52F,
    data3: 0x467C,
    data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};

/// PKEY_Device_FriendlyName (devprop.h): {a45c254e-df1c-4efd-8020-67d146a850e0}, 2
fn is_friendly_key(k: &PROPERTYKEY) -> bool {
    k.pid == 2
        && k.fmtid.data1 == 0xA45C254E
        && k.fmtid.data2 == 0xDF1C
        && k.fmtid.data3 == 0x4EFD
        && k.fmtid.data4 == [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0]
}

const CACHE_TTL: Duration = Duration::from_secs(10);

static CACHE: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);

/// Cached friendly name of the default render endpoint, or None if audio is
/// unavailable (no endpoint, COM failure, etc.).
pub fn default_output_name() -> Option<String> {
    {
        let guard = CACHE.lock().unwrap();
        if let Some((at, name)) = guard.as_ref() {
            if at.elapsed() < CACHE_TTL {
                return name.clone();
            }
        }
    }
    let name = query();
    *CACHE.lock().unwrap() = Some((Instant::now(), name.clone()));
    name
}

fn query() -> Option<String> {
    match query_inner() {
        Ok(name) => Some(name),
        Err((stage, hr)) => {
            debug_log(&format!("{stage}: hr=0x{hr:08X}"));
            None
        }
    }
}

fn debug_log(line: &str) {
    if std::env::var_os("RT_GUI_LOG").is_none() {
        return;
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join("rt-audio-debug.log"))
    {
        let _ = writeln!(f, "{line}");
    }
}

fn query_inner() -> Result<String, (&'static str, i32)> {
    unsafe {
        // Idempotent on threads that already have an apartment; ignored result
        // means "already initialised", which is fine.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&CLSID_MMDEVICEENUMERATOR, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| ("create", e.code().0))?;
        // eRender = 0, eMultimedia = 0
        let device = enumerator
            .GetDefaultAudioEndpoint(EDataFlow(0), ERole(0))
            .map_err(|e| ("endpoint", e.code().0))?;
        // STGM_READ = 0
        let store: IPropertyStore = device
            .OpenPropertyStore(STGM(0))
            .map_err(|e| ("store", e.code().0))?;
        dump_store(&store);
        // Use the store's own key object for PKEY_Device_FriendlyName instead
        // of a locally constructed GUID literal: scanning also proves the key
        // exists before we ask for it.
        let count = store.GetCount().map_err(|e| ("count", e.code().0))?;
        for i in 0..count {
            let mut k: PROPERTYKEY = Default::default();
            if store.GetAt(i, &mut k).is_err() {
                continue;
            }
            if is_friendly_key(&k) {
                let pv = store
                    .GetValue(&k)
                    .map_err(|e| ("getvalue", e.code().0))?;
                return propvar_wide_string(&pv).ok_or(("string", 0));
            }
        }
        Err(("nokey", 0))
    }
}

/// RT_GUI_LOG-only: list every property in the store so a missing/renamed key
/// is obvious instead of a silent VT_EMPTY.
fn dump_store(store: &IPropertyStore) {
    if std::env::var_os("RT_GUI_LOG").is_none() {
        return;
    }
    unsafe {
        let Ok(count) = store.GetCount() else {
            debug_log("store: GetCount failed");
            return;
        };
        debug_log(&format!("store count={count}"));
        for i in 0..count.min(60) {
            let mut k: PROPERTYKEY = Default::default();
            if store.GetAt(i, &mut k).is_err() {
                continue;
            }
            let vt = match store.GetValue(&k) {
                Ok(pv) => {
                    let b = std::slice::from_raw_parts(
                        (&pv as *const PROPVARIANT).cast::<u8>(),
                        std::mem::size_of::<PROPVARIANT>(),
                    );
                    u16::from_le_bytes([b[0], b[1]])
                }
                Err(_) => 0xFFFF,
            };
            debug_log(&format!(
                "  prop[{i}] fmtid={:?} pid={} vt={vt}",
                (k.fmtid.data1, k.fmtid.data2, k.fmtid.data3, k.fmtid.data4),
                k.pid
            ));
        }
    }
}

/// Pull the wide string out of a PROPVARIANT without depending on the union
/// field naming: the C layout is { VARTYPE vt; 6 bytes reserved; pointer }.
/// VT_LPWSTR (31) and VT_BSTR (8) both store a wide pointer at offset 8.
/// (A VT_BSTR would normally be freed with SysFreeString; we leak it instead —
/// one short string per 10 s cache expiry is nothing.)
unsafe fn propvar_wide_string(pv: &PROPVARIANT) -> Option<String> {
    let size = std::mem::size_of::<PROPVARIANT>();
    if size < 16 {
        debug_log(&format!("propvar: size={size}"));
        return None;
    }
    let bytes = std::slice::from_raw_parts((pv as *const PROPVARIANT).cast::<u8>(), size);
    let vt = u16::from_le_bytes([bytes[0], bytes[1]]);
    if vt != 31 && vt != 8 {
        debug_log(&format!("propvar: vt={vt}"));
        return None;
    }
    let ptr = u64::from_le_bytes(bytes[8..16].try_into().ok()?) as *const u16;
    if ptr.is_null() {
        debug_log("propvar: null ptr");
        return None;
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
        if len > 4096 {
            return None;
        }
    }
    let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
    let s = s.trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}