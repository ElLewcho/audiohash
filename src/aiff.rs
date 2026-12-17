//! AIFF and AIFF-C.
//!
//! Stream mode hashes a canonical form of the `COMM` chunk and the sound data
//! inside `SSND`, plus the `CHAN` speaker layout if there is one. `NAME`,
//! `AUTH`, `ANNO`, `(c) `, `ID3 ` and friends are skipped, and so is the
//! human-readable compression name in AIFF-C.
//!
//! All of `SSND` counts as audio, whatever the frame count in `COMM` says,
//! because that's what players play. A second `COMM` or `SSND` is an error:
//! FFmpeg takes the last one and other players the first.

use std::io::{Read, Seek};

use crate::digest::Digest;
use crate::pcm::{Kind, Packed, PcmWriter, Spec};
use crate::source::Source;
use crate::{Error, Result};

struct Layout {
    aifc: bool,
    comm: (u64, u64),
    ssnd: (u64, u64),
    chan: Option<(u64, u64)>,
}

fn layout<R: Read + Seek>(src: &mut Source<R>, start: u64) -> Result<Layout> {
    let mut head = [0u8; 12];
    src.read_exact_at(start, &mut head)?;
    let aifc = &head[8..12] == b"AIFC";
    let end = src.len();

    let (mut comm, mut ssnd, mut chan) = (None, None, None);
    let mut pos = start + 12;
    // Walk every chunk, so a second COMM or SSND further on gets noticed.
    while pos.saturating_add(8) <= end {
        let mut h = [0u8; 8];
        src.read_exact_at(pos, &mut h)?;
        let size = u32::from_be_bytes(h[4..8].try_into().unwrap()) as u64;
        let body = pos + 8;
        let twice = |what: &str| Error::Malformed(format!("AIFF has more than one {what} chunk"));
        match &h[0..4] {
            b"COMM" if comm.is_some() => return Err(twice("COMM")),
            b"SSND" if ssnd.is_some() => return Err(twice("SSND")),
            b"CHAN" if chan.is_some() => return Err(twice("CHAN")),
            b"COMM" => comm = Some((body, size.min(end - body))),
            b"CHAN" => chan = Some((body, size.min(end - body))),
            b"SSND" if size >= 8 => {
                let mut o = [0u8; 4];
                src.read_exact_at(body, &mut o)?;
                let offset = u32::from_be_bytes(o) as u64;
                let data = body + 8 + offset;
                let len = size
                    .saturating_sub(8 + offset)
                    .min(end.saturating_sub(data));
                ssnd = Some((data, len));
            }
            _ => {}
        }
        pos = body.saturating_add(size).saturating_add(size & 1);
    }

    Ok(Layout {
        aifc,
        comm: comm.ok_or_else(|| Error::Malformed("AIFF has no COMM chunk".into()))?,
        ssnd: ssnd.ok_or_else(|| Error::Malformed("AIFF has no SSND chunk".into()))?,
        chan,
    })
}

/// Decode the 80-bit IEEE extended float AIFF uses for its sample rate.
fn extended_to_u32(b: &[u8]) -> Option<u32> {
    let exp = (((b[0] & 0x7F) as i32) << 8 | b[1] as i32) - 16383;
    let mantissa = u64::from_be_bytes(b[2..10].try_into().unwrap());
    let rate = mantissa as f64 * 2f64.powi(exp - 63);
    (rate.is_finite() && rate >= 1.0 && rate <= u32::MAX as f64).then(|| rate.round() as u32)
}

/// How the samples in SSND are stored.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    IntBig,
    IntLittle,
    Float32,
    Float64,
    /// Anything else: a compressed codec, hashed as-is.
    Other([u8; 4]),
}

struct Comm {
    channels: u16,
    frames: u64,
    bits: u16,
    sample_rate: u32,
    encoding: Encoding,
}

fn parse_comm(c: &[u8], aifc: bool) -> Result<Comm> {
    if c.len() < 18 {
        return Err(Error::Malformed("AIFF COMM chunk is too short".into()));
    }
    let encoding = if aifc {
        let tag: [u8; 4] = c
            .get(18..22)
            .ok_or_else(|| Error::Malformed("AIFF-C COMM chunk is too short".into()))?
            .try_into()
            .unwrap();
        match &tag {
            b"NONE" | b"twos" => Encoding::IntBig,
            b"sowt" => Encoding::IntLittle,
            b"fl32" | b"FL32" => Encoding::Float32,
            b"fl64" | b"FL64" => Encoding::Float64,
            _ => Encoding::Other(tag),
        }
    } else {
        Encoding::IntBig
    };
    Ok(Comm {
        channels: u16::from_be_bytes([c[0], c[1]]),
        frames: u32::from_be_bytes(c[2..6].try_into().unwrap()) as u64,
        bits: u16::from_be_bytes([c[6], c[7]]),
        sample_rate: extended_to_u32(&c[8..18])
            .ok_or_else(|| Error::Malformed("AIFF sample rate isn't a valid number".into()))?,
        encoding,
    })
}

impl Comm {
    /// Bytes per sample, for the uncompressed encodings.
    fn width(&self) -> Option<u32> {
        match self.encoding {
            Encoding::IntBig | Encoding::IntLittle => Some(self.bits.div_ceil(8) as u32),
            Encoding::Float32 => Some(4),
            Encoding::Float64 => Some(8),
            Encoding::Other(_) => None,
        }
    }
}

pub(crate) fn stream<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    d: &mut Digest,
) -> Result<()> {
    let l = layout(src, start)?;
    let raw = src.read_vec(l.comm.0, l.comm.1.min(4096))?;
    let c = parse_comm(&raw, l.aifc)?;

    let tag = match c.encoding {
        Encoding::IntBig => *b"NONE",
        Encoding::IntLittle => *b"sowt",
        Encoding::Float32 => *b"fl32",
        Encoding::Float64 => *b"fl64",
        Encoding::Other(t) => t,
    };
    let mut canon = Vec::with_capacity(20);
    canon.extend(tag);
    canon.extend(c.channels.to_be_bytes());
    canon.extend(c.bits.to_be_bytes());
    canon.extend(c.sample_rate.to_be_bytes());
    // Players don't need the frame count for plain samples, so it doesn't
    // count there. Compressed data can't be measured without it, so then it
    // does.
    if c.width().is_none() {
        canon.extend(c.frames.to_be_bytes());
    }
    if let Some((pos, len)) = l.chan {
        canon.extend(src.read_vec(pos, len.min(4096))?);
    }
    d.section(&canon);
    src.section(l.ssnd.0, l.ssnd.1, d)
}

pub(crate) fn pcm<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    out: &mut PcmWriter,
) -> Result<()> {
    let l = layout(src, start)?;
    let raw = src.read_vec(l.comm.0, l.comm.1.min(4096))?;
    let c = parse_comm(&raw, l.aifc)?;

    let Some(width) = c.width() else {
        let Encoding::Other(t) = c.encoding else {
            unreachable!()
        };
        return Err(Error::Unsupported(format!(
            "AIFF-C compression {:?}",
            String::from_utf8_lossy(&t)
        )));
    };
    if c.channels == 0 || !(1..=8).contains(&width) {
        return Err(Error::Unsupported(format!(
            "AIFF with {} channels of {}-bit samples",
            c.channels, c.bits
        )));
    }
    let block = width as usize * c.channels as usize;
    let len = l.ssnd.1;

    match c.encoding {
        Encoding::IntBig | Encoding::IntLittle => {
            if width > 4 || c.bits == 0 {
                return Err(Error::Unsupported(format!(
                    "AIFF with {}-bit integer samples",
                    c.bits
                )));
            }
            let packed = Packed {
                width: width as usize,
                little_endian: c.encoding == Encoding::IntLittle,
                unsigned: false,
                shift: width * 8 - c.bits as u32,
            };
            let packed = packed.checked(src, (l.ssnd.0, len), block)?;
            out.begin(Spec {
                sample_rate: c.sample_rate,
                channels: c.channels,
                bits: (width * 8 - packed.shift) as u16,
                kind: Kind::Int,
            });
            src.visit(l.ssnd.0, len, block, |bytes| {
                out.push_packed(bytes, packed);
                Ok(())
            })
        }
        _ => {
            out.begin(Spec {
                sample_rate: c.sample_rate,
                channels: c.channels,
                bits: (width * 8) as u16,
                kind: Kind::Float,
            });
            src.visit(l.ssnd.0, len, block, |bytes| {
                out.push_floats_be(bytes, width as usize); // AIFF floats are big-endian
                Ok(())
            })
        }
    }
}
