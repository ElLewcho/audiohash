//! WAV, including RF64 and WAVE_FORMAT_EXTENSIBLE.
//!
//! Stream mode hashes a canonical form of the `fmt ` chunk (how to play the
//! audio) and the `data` chunk (the audio). `LIST`, `id3 `, `bext`, `cue `,
//! `iXML` and friends are skipped. For PCM and float audio the `fmt ` chunk is
//! boiled down to the fields that change playback, so a plain header and an
//! extensible one describing the same samples hash the same, and a wrong
//! byte-rate field doesn't count. A channel mask that moves the channels to
//! other speakers does count.
//!
//! Where players read a file differently from each other (a second `fmt `
//! or `data` chunk, an empty `data` chunk with more file after it) there's no
//! one right answer to hash, so those files are errors.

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
    while pos.saturating_add(8) <= end && data.is_none() {
        let mut h = [0u8; 8];
        src.read_exact_at(pos, &mut h)?;
        let id = &h[0..4];
        let mut size = u32::from_le_bytes(h[4..8].try_into().unwrap()) as u64;
        let body = pos + 8;

        if rf64 && pos == start + 12 {
            // RF64 keeps the real data size in a ds64 chunk that has to come
            // first, and players take it from there whatever the data
            // chunk's own size field says.
            if id != b"ds64" || size < 16 {
                return Err(Error::Malformed("RF64 file doesn't start with ds64".into()));
            }
            let mut d = [0u8; 16];
            src.read_exact_at(body, &mut d)?;
            ds64_data = Some(u64::from_le_bytes(d[8..16].try_into().unwrap()));
        }
        if id == b"data" {
            if let Some(real) = ds64_data {
                size = real;
            } else if size == 0xFFFF_FFFF {
                // WAVs written to a pipe use this for "until the end".
                size = end - body;
            } else if size == 0 && body < end {
                // FFmpeg reads an empty data chunk as "until the end", other
                // players as empty.
                return Err(Error::Malformed(
                    "WAV data chunk says it's empty but the file carries on after it".into(),
                ));
            }
        }

        // Recorders that crashed mid-write leave sizes that run past the end.
        let clamped = size.min(end - body);
        match id {
            b"fmt " if fmt.is_some() => {
                return Err(Error::Malformed("WAV has more than one fmt chunk".into()));
            }
            b"fmt " => fmt = Some((body, clamped)),
            b"data" => data = Some((body, clamped)),
            _ => {}
        }
        pos = body.saturating_add(size).saturating_add(size & 1);
    }

    // RIFF puts a pad byte after an odd-sized chunk, and most players skip
    // it, but some readers (hound, for one) don't. An honest file sends a
    // walk that forgets the pad into junk, where it finds nothing. If it finds
    // a different fmt or data chunk instead, the file reads two ways.
    let (unpadded_fmt, unpadded_data) = first_chunks_without_pad(src, start + 12)?;
    let differs = |found: Option<u64>, ours: Option<(u64, u64)>| {
        found.is_some_and(|f| Some(f) != ours.map(|(body, _)| body))
    };
    if differs(unpadded_fmt, fmt) || differs(unpadded_data, data) {
        return Err(Error::Malformed(
            "WAV chunks line up differently depending on whether the pad byte after an odd-sized chunk is skipped".into(),
        ));
    }

    // FFmpeg plays every data chunk in the file, one after another, and
    // other players only the first. It looks for the next one straight
    // after the end of the data, without the pad byte that follows an odd
    // size, so check from both places.
    if let Some((body, size)) = data {
        let after = body + size;
        for from in [after, after + (size & 1)] {
            if another_data_chunk(src, from)? {
                return Err(Error::Malformed("WAV has more than one data chunk".into()));
            }
        }
    }

    Ok(Layout {
        fmt: fmt.ok_or_else(|| Error::Malformed("WAV has no fmt chunk".into()))?,
        data: data.ok_or_else(|| Error::Malformed("WAV has no data chunk".into()))?,
    })
}

/// Walk the chunks from `pos` the way a reader that ignores pad bytes would,
/// and say where it finds the first `fmt ` and `data` bodies.
fn first_chunks_without_pad<R: Read + Seek>(
    src: &mut Source<R>,
    mut pos: u64,
) -> Result<(Option<u64>, Option<u64>)> {
    let end = src.len();
    let mut fmt = None;
    while pos.saturating_add(8) <= end {
        let mut h = [0u8; 8];
        src.read_exact_at(pos, &mut h)?;
        match &h[0..4] {
            b"fmt " if fmt.is_none() => fmt = Some(pos + 8),
            b"data" => return Ok((fmt, Some(pos + 8))),
            _ => {}
        }
        let size = u32::from_le_bytes(h[4..8].try_into().unwrap()) as u64;
        pos = (pos + 8).saturating_add(size);
    }
    Ok((fmt, None))
}

/// Walk the chunks from `pos` to the end of the file. Is one of them `data`?
fn another_data_chunk<R: Read + Seek>(src: &mut Source<R>, mut pos: u64) -> Result<bool> {
    let end = src.len();
    while pos.saturating_add(8) <= end {
        let mut h = [0u8; 8];
        src.read_exact_at(pos, &mut h)?;
        if &h[0..4] == b"data" {
            return Ok(true);
        }
        let size = u32::from_le_bytes(h[4..8].try_into().unwrap()) as u64;
        pos = (pos + 8).saturating_add(size).saturating_add(size & 1);
    }
    Ok(false)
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
    /// Which speakers the channels go to, when it isn't the usual layout.
    mask: Option<u32>,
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
    let mut mask = None;
    if tag == 0xFFFE && f.len() >= 26 {
        // WAVE_FORMAT_EXTENSIBLE: the real format is the first two bytes of
        // the sub-format GUID, and the significant bits may be fewer than the
        // container holds.
        let valid = u16_at(18);
        if valid != 0 {
            bits = valid;
        }
        // No mask, front centre for mono and front left and right for
        // stereo all play the same as a plain header does.
        mask = match (channels, u32_at(20)) {
            (_, 0) | (1, 0x4) | (2, 0x3) => None,
            (_, m) => Some(m),
        };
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
        mask,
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
        if let Some(mask) = f.mask {
            canon.extend(mask.to_le_bytes());
        }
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
            // Samples are left-justified in their container; shift down to the
            // significant bits so the canonical value is right-justified.
            let packed = Packed {
                width: width as usize,
                little_endian: true,
                unsigned: width == 1, // 8-bit WAV is unsigned
                shift: width * 8 - f.bits as u32,
            };
            let packed = packed.checked(src, l.data, f.block_align as usize)?;
            out.begin(Spec {
                sample_rate: f.sample_rate,
                channels: f.channels,
                bits: (width * 8 - packed.shift) as u16,
                kind: Kind::Int,
            });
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
