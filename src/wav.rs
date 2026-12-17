//! WAV, including RF64 and WAVE_FORMAT_EXTENSIBLE.
//!
//! Stream mode hashes a canonical form of the `fmt ` chunk (how to play the
//! audio) and the `data` chunk (the audio). `LIST`, `id3 `, `bext`, `cue `,
//! `iXML` and friends are skipped. For PCM and float audio the `fmt ` chunk is
//! boiled down to the fields that change playback, so a plain header and an
//! extensible one describing the same samples hash the same, and a wrong
//! byte-rate field doesn't count.

use std::io::{Read, Seek};

use crate::digest::Digest;
use crate::pcm::{Kind, Packed, PcmWriter, Spec};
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

        if rf64 && id == b"ds64" && size >= 16 {
            let mut d = [0u8; 16];
            src.read_exact_at(body, &mut d)?;
            ds64_data = Some(u64::from_le_bytes(d[8..16].try_into().unwrap()));
        }
        if id == b"data" && size == 0xFFFF_FFFF {
            // RF64 keeps the real size in ds64. Plain WAVs written to a pipe
            // use the same marker for "until the end of the file".
            size = ds64_data.unwrap_or(end - body);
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

/// The playback-relevant fields of a `fmt ` chunk.
struct Fmt {
    /// The real format tag: the extensible sub-format if there's one.
    tag: u16,
    channels: u16,
    sample_rate: u32,
    block_align: u16,
    /// Bytes per sample in the file.
    width: u16,
    /// Significant bits per sample.
    bits: u16,
}

const PCM: u16 = 1;
const FLOAT: u16 = 3;

fn parse_fmt(f: &[u8]) -> Result<Fmt> {
    if f.len() < 16 {
        return Err(Error::Malformed("WAV fmt chunk is too short".into()));
    }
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
    let width = block_align.checked_div(channels).unwrap_or(0);
    Ok(Fmt {
        tag,
        channels,
        sample_rate,
        block_align,
        width,
        bits,
    })
}

pub(crate) fn stream<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    d: &mut Digest,
) -> Result<()> {
    let l = layout(src, start)?;
    let raw = src.read_vec(l.fmt.0, l.fmt.1.min(4096))?;
    let f = parse_fmt(&raw)?;
    if f.tag == PCM || f.tag == FLOAT {
        let mut canon = Vec::with_capacity(14);
        canon.extend(f.tag.to_le_bytes());
        canon.extend(f.channels.to_le_bytes());
        canon.extend(f.sample_rate.to_le_bytes());
        canon.extend(f.block_align.to_le_bytes());
        canon.extend(f.width.to_le_bytes());
        canon.extend(f.bits.to_le_bytes());
        d.section(&canon);
    } else {
        // Compressed formats (ADPCM, MP3-in-WAV…) keep codec setup in the
        // extra bytes, so all of it counts.
        d.section(&raw);
    }
    src.section(l.data.0, l.data.1, d)
}

pub(crate) fn pcm<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    out: &mut PcmWriter,
) -> Result<()> {
    let l = layout(src, start)?;
    let raw = src.read_vec(l.fmt.0, l.fmt.1.min(4096))?;
    let f = parse_fmt(&raw)?;
    if f.channels == 0 || f.block_align == 0 || f.block_align % f.channels != 0 {
        return Err(Error::Malformed(
            "WAV block alignment doesn't fit the channel count".into(),
        ));
    }
    let width = f.width as u32;

    match f.tag {
        PCM => {
            if !(1..=4).contains(&width) || f.bits == 0 || f.bits as u32 > width * 8 {
                return Err(Error::Unsupported(format!(
                    "WAV with {}-bit samples in {width}-byte containers",
                    f.bits
                )));
            }
            out.begin(Spec {
                sample_rate: f.sample_rate,
                channels: f.channels,
                bits: f.bits,
                kind: Kind::Int,
            });
            // Samples are left-justified in their container; shift down to the
            // significant bits so the canonical value is right-justified.
            let packed = Packed {
                width: width as usize,
                little_endian: true,
                unsigned: width == 1, // 8-bit WAV is unsigned
                shift: width * 8 - f.bits as u32,
            };
            src.visit(l.data.0, l.data.1, f.block_align as usize, |bytes| {
                out.push_packed(bytes, packed);
                Ok(())
            })
        }
        FLOAT if width == 4 || width == 8 => {
            out.begin(Spec {
                sample_rate: f.sample_rate,
                channels: f.channels,
                bits: (width * 8) as u16,
                kind: Kind::Float,
            });
            src.visit(l.data.0, l.data.1, f.block_align as usize, |bytes| {
                out.push_bytes(bytes); // already little-endian
                Ok(())
            })
        }
        tag => Err(Error::Unsupported(format!(
            "WAV sample format {tag:#06x}: only integer and float PCM can be hashed as decoded audio"
        ))),
    }
}
