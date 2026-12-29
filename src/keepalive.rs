//! Keeps the default output device — your speakers — awake.
//!
//! Razer desktop speakers (Mako X, Nommo family) drop into standby a few
//! minutes after the audio signal goes silent; digital silence is not
//! enough, because their standby detector watches for signal presence.
//! This module renders dither noise at the 16-bit floor (±1 LSB, ~-96 dBFS)
//! in a loop on the default render device: literally inaudible (below the
//! DAC's own noise), while the open stream alone keeps Windows from idling
//! the USB audio device and may be enough for the speaker's standby circuit.
//! If a speaker still sleeps at that level, DitherAmp can be raised until its
//! standby detector answers — the user calibrates by ear + idle test.
//!
//! Implemented with the plain winmm `waveOut` C API (the same MME path every
//! desktop app uses) rather than WASAPI COM: no extra dependencies, no COM
//! threading rules to get wrong.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Media::Audio::{
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader,
    waveOutWrite, HWAVEOUT, WAVEFORMATEX, WAVEHDR,
};

/// One block of audio: 100 ms @ 48 kHz stereo 16-bit.
const BLOCK_MS: u32 = 100;
const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
/// Buffers in flight; `waveOutWrite` blocks once the queue is full, which
/// paces the loop to real time.
const BLOCKS: usize = 4;
const WHDR_DONE: u32 = 0x0000_0001;

/// A running keep-alive stream. Dropping (or [`KeepAlive::stop`]) releases the
/// device within one block (~100 ms).
pub struct KeepAlive {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl KeepAlive {
    /// Start the render thread with the given dither amplitude (16-bit units;
    /// 2 = ±1 LSB, the inaudible floor). `Err` when the default output device
    /// cannot be opened (e.g. no speakers attached), so the caller can say why.
    pub fn start(dither_amp: f32) -> Result<Self, String> {
        // Probe-open first: gives the menu an immediate, actionable error
        // instead of a thread that dies silently.
        unsafe {
            let hwo = open_default()?;
            waveOutClose(hwo);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let shared = stop.clone();
        let handle = thread::Builder::new()
            .name("keepalive".to_string())
            .spawn(move || run(shared, dither_amp))
            .map_err(|e| format!("cannot spawn keep-alive thread: {e}"))?;
        Ok(KeepAlive {
            stop,
            handle: Some(handle),
        })
    }

    /// Signal the thread to stop; it exits within one block (~100 ms).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for KeepAlive {
    fn drop(&mut self) {
        self.stop();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

unsafe fn open_default() -> Result<HWAVEOUT, String> {
    let fmt = WAVEFORMATEX {
        wFormatTag: 1, // WAVE_FORMAT_PCM — universally accepted
        nChannels: CHANNELS,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(CHANNELS) * 2,
        nBlockAlign: CHANNELS * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let mut hwo: HWAVEOUT = std::ptr::null_mut();
    // WAVE_MAPPER = the default render device; CALLBACK_NULL (0) + blocking
    // waveOutWrite = self-paced loop, no callback thread needed.
    let err = waveOutOpen(&mut hwo, u32::MAX, &fmt, 0, 0, 0);
    if err != 0 || hwo.is_null() {
        return Err(format!("cannot open default output device (winmm error {err})"));
    }
    Ok(hwo)
}

fn run(stop: Arc<AtomicBool>, dither_amp: f32) {
    unsafe {
        let hwo = match open_default() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("keep-alive: {e}");
                return;
            }
        };

        let block_frames = (SAMPLE_RATE * BLOCK_MS / 1000) as usize; // 4800
        let block_bytes = block_frames * 2 * usize::from(CHANNELS);
        let mut data = vec![0u8; block_bytes * BLOCKS];
        let mut hdrs = Vec::with_capacity(BLOCKS);
        for i in 0..BLOCKS {
            let p = data[i * block_bytes..(i + 1) * block_bytes].as_mut_ptr();
            let mut hdr = WAVEHDR {
                lpData: p as *mut u8,
                dwBufferLength: block_bytes as u32,
                dwBytesRecorded: 0,
                dwUser: 0,
                dwFlags: 0,
                dwLoops: 0,
                lpNext: std::ptr::null_mut(),
                reserved: 0,
            };
            if waveOutPrepareHeader(hwo, &mut hdr, std::mem::size_of::<WAVEHDR>() as u32) != 0 {
                eprintln!("keep-alive: device rejected the buffer");
                waveOutClose(hwo);
                return;
            }
            hdrs.push(hdr);
        }

        let mut rng: u32 = 0x9E37_79B9;
        let mut writes: u64 = 0;
        let mut fails: u32 = 0;
        while !stop.load(Ordering::Relaxed) {
            let i = (writes as usize) % BLOCKS;
            // A buffer may only be rewritten once the previous write on it
            // finished (WHDR_DONE); the first round is exempt.
            let mut ready = writes < BLOCKS as u64;
            if !ready {
                let deadline = Instant::now() + Duration::from_secs(2);
                while hdrs[i].dwFlags & WHDR_DONE == 0 && !stop.load(Ordering::Relaxed) {
                    if Instant::now() > deadline {
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                ready = hdrs[i].dwFlags & WHDR_DONE != 0;
            }
            if ready {
                hdrs[i].dwFlags &= !WHDR_DONE;
                fill(&mut data[i * block_bytes..(i + 1) * block_bytes], &mut rng, dither_amp);
                if waveOutWrite(hwo, &mut hdrs[i], std::mem::size_of::<WAVEHDR>() as u32) != 0 {
                    fails += 1;
                } else {
                    fails = 0;
                }
            } else {
                fails += 1;
            }
            writes += 1;
            // ~20 consecutive failures = the device went away (unplugged,
            // mode change); give up quietly rather than spin forever.
            if fails > 20 {
                eprintln!("keep-alive: output device went away, stopping");
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }

        waveOutReset(hwo);
        for i in 0..BLOCKS {
            waveOutUnprepareHeader(hwo, &mut hdrs[i], std::mem::size_of::<WAVEHDR>() as u32);
        }
        waveOutClose(hwo);
    }
}

/// Fill a block with dither noise at `dither_amp` (xorshift32, cheap + stable).
fn fill(buf: &mut [u8], rng: &mut u32, dither_amp: f32) {
    for chunk in buf.chunks_exact_mut(2) {
        *rng = rng.wrapping_mul(1_664_525).wrapping_add(101_390_4223);
        let v = ((*rng >> 8) as f32 / 16_777_216.0) * 2.0 - 1.0;
        let s = (v * dither_amp) as i16;
        chunk[0] = (s & 0xFF) as u8;
        chunk[1] = ((s >> 8) & 0xFF) as u8;
    }
}