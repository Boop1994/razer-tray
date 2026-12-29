//! Minimal PNG writer (RGBA, stored/uncompressed deflate) so hidden
//! dev flags can dump what the app actually renders — icon bitmaps and
//! dialog screenshots — into files a human (or the assistant) can view.
//! No external deps: just CRC32 + Adler32 + the PNG chunk layout.

use anyhow::{Context, Result};
use std::io::Write;

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    // PNG CRC covers the chunk type AND the data, not the data alone.
    let mut crc_in = Vec::with_capacity(4 + data.len());
    crc_in.extend_from_slice(name);
    crc_in.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
    out
}

/// zlib stream wrapping `raw` with stored (uncompressed) deflate blocks.
fn zlib(raw: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01]; // CMF/FLG: valid 0x7801 header
    let mut i = 0;
    loop {
        let n = (raw.len() - i).min(0xFFFF);
        let last = i + n >= raw.len();
        out.push(if last { 1 } else { 0 });
        out.extend_from_slice(&(n as u16).to_le_bytes());
        out.extend_from_slice(&(!(n as u16)).to_le_bytes());
        out.extend_from_slice(&raw[i..i + n]);
        i += n;
        if last {
            break;
        }
    }
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

/// Write `w`x`h` RGBA pixels to `path` as a PNG.
pub fn write(path: &str, w: u32, h: u32, rgba: &[u8]) -> Result<()> {
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // bit depth 8, colour type 6 (RGBA)
    // raw scanlines: filter byte 0 + RGBA rows
    let mut raw = Vec::with_capacity((w as usize * 4 + 1) * h as usize);
    for y in 0..h as usize {
        raw.push(0);
        raw.extend_from_slice(&rgba[y * w as usize * 4..(y + 1) * w as usize * 4]);
    }
    let idat = zlib(&raw);
    let mut file = std::fs::File::create(path).with_context(|| format!("creating {path}"))?;
    file.write_all(b"\x89PNG\r\n\x1a\n")?;
    file.write_all(&chunk(b"IHDR", &ihdr))?;
    file.write_all(&chunk(b"IDAT", &idat))?;
    file.write_all(&chunk(b"IEND", &[]))?;
    Ok(())
}