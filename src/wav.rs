//! WAV, including RF64 and WAVE_FORMAT_EXTENSIBLE.
//!
//! Stream mode hashes the `fmt ` chunk (how to play the audio) and the `data`
//! chunk (the audio). `LIST`, `id3 `, `bext`, `cue ` and friends are ignored.

use std::io::{Read, Seek};

use crate::digest::Digest;
use crate::pcm::{self, PcmWriter, Spec};
use crate::source::Source;
use crate::{Error, Result};

struct Layout {
    fmt: (u64, u64),
    data: (u64, u64),
}

fn layout<R: Read + Seek>(src: &mut Source<R>, start: u64) -> Result<Layout> {
    let mut head = [0u8; 12];
    src.read_exact_at(start, &mut head)?;
    let rf64 = &head[0..4] == b"RF64";
    let end = src.len();

    let (mut fmt, mut data, mut ds64_data) = (None, None, None);
    let mut pos = start + 12;
    while pos.saturating_add(8) <= end && (fmt.is_none() || data.is_none()) {
        let mut h = [0u8; 8];
        src.read_exact_at(pos, &mut h)?;
        let id = &h[0..4];
        let mut size = u32::from_le_bytes(h[4..8].try_into().unwrap()) as u64;
        let body = pos + 8;

        if rf64 && id == b"ds64" {
            let mut d = [0u8; 16];
            src.read_exact_at(body, &mut d)?;
            ds64_data = Some(u64::from_le_bytes(d[8..16].try_into().unwrap()));
        }
        if id == b"data" && size == 0xFFFF_FFFF {
            if let Some(s) = ds64_data {
                size = s;
            }
        }

        // Recorders that crashed mid-write leave sizes that run past the end.
        let clamped = size.min(end - body);
        match id {
            b"fmt " => fmt = Some((body, clamped)),
            b"data" => data = Some((body, clamped)),
            _ => {}
        }
        pos = body.saturating_add(size).saturating_add(size & 1);
    }

    Ok(Layout {
        fmt: fmt.ok_or_else(|| Error::Malformed("WAV has no fmt chunk".into()))?,
        data: data.ok_or_else(|| Error::Malformed("WAV has no data chunk".into()))?,
    })
}

pub(crate) fn stream<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    d: &mut Digest,
) -> Result<()> {
    let l = layout(src, start)?;
    src.section(l.fmt.0, l.fmt.1, d)?;
    src.section(l.data.0, l.data.1, d)
}

pub(crate) fn pcm<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    out: &mut PcmWriter,
) -> Result<()> {
    let l = layout(src, start)?;
    if l.fmt.1 < 16 {
        return Err(Error::Malformed("WAV fmt chunk is too short".into()));
    }
    let f = src.read_vec(l.fmt.0, l.fmt.1.min(64))?;
    let u16_at = |i: usize| u16::from_le_bytes([f[i], f[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes(f[i..i + 4].try_into().unwrap());

    let mut tag = u16_at(0);
    let channels = u16_at(2);
    let sample_rate = u32_at(4);
    let block_align = u16_at(12);
    let mut bits = u16_at(14);
    if tag == 0xFFFE && f.len() >= 26 {
        // WAVE_FORMAT_EXTENSIBLE: the real format is the first two bytes of
        // the sub-format GUID, and the significant bits may be fewer than the
        // container holds.
        let valid = u16_at(18);
        if valid != 0 {
            bits = valid;
        }
        tag = u16_at(24);
    }
    if tag != 1 {
        return Err(Error::Unsupported(format!(
            "WAV sample format {tag:#06x}: only integer PCM can be hashed as decoded audio"
        )));
    }
    if channels == 0 || block_align == 0 || block_align % channels != 0 {
        return Err(Error::Malformed(
            "WAV block alignment doesn't fit the channel count".into(),
        ));
    }
    let width = (block_align / channels) as u32;
    if !(1..=4).contains(&width) || bits == 0 || bits as u32 > width * 8 {
        return Err(Error::Unsupported(format!(
            "WAV with {bits}-bit samples in {width}-byte containers"
        )));
    }

    out.begin(Spec {
        sample_rate,
        channels,
        bits,
    });
    // Samples are left-justified in their container; shift down to the
    // significant bits so the canonical value is right-justified.
    let shift = width * 8 - bits as u32;
    src.visit(l.data.0, l.data.1, block_align as usize, |bytes| {
        for s in bytes.chunks_exact(width as usize) {
            let v = if width == 1 {
                s[0] as i32 - 128 // 8-bit WAV is unsigned
            } else {
                pcm::signed(s, true)
            };
            out.push(v >> shift);
        }
        Ok(())
    })
}
