//! AIFF and AIFF-C.
//!
//! Stream mode hashes the `COMM` chunk and the sound data inside `SSND`.
//! `NAME`, `AUTH`, `ANNO`, `(c) `, `ID3 ` and friends are ignored.

use std::io::{Read, Seek};

use crate::digest::Digest;
use crate::pcm::{self, PcmWriter, Spec};
use crate::source::Source;
use crate::{Error, Result};

struct Layout {
    aifc: bool,
    comm: (u64, u64),
    ssnd: (u64, u64),
}

fn layout<R: Read + Seek>(src: &mut Source<R>, start: u64) -> Result<Layout> {
    let mut head = [0u8; 12];
    src.read_exact_at(start, &mut head)?;
    let aifc = &head[8..12] == b"AIFC";
    let end = src.len();

    let (mut comm, mut ssnd) = (None, None);
    let mut pos = start + 12;
    while pos.saturating_add(8) <= end && (comm.is_none() || ssnd.is_none()) {
        let mut h = [0u8; 8];
        src.read_exact_at(pos, &mut h)?;
        let size = u32::from_be_bytes(h[4..8].try_into().unwrap()) as u64;
        let body = pos + 8;
        match &h[0..4] {
            b"COMM" => comm = Some((body, size.min(end - body))),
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
    })
}

pub(crate) fn stream<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    d: &mut Digest,
) -> Result<()> {
    let l = layout(src, start)?;
    src.section(l.comm.0, l.comm.1, d)?;
    src.section(l.ssnd.0, l.ssnd.1, d)
}

/// Decode the 80-bit IEEE extended float AIFF uses for its sample rate.
fn extended_to_u32(b: &[u8]) -> Option<u32> {
    let exp = (((b[0] & 0x7F) as i32) << 8 | b[1] as i32) - 16383;
    let mantissa = u64::from_be_bytes(b[2..10].try_into().unwrap());
    let rate = mantissa as f64 * 2f64.powi(exp - 63);
    (rate.is_finite() && rate >= 1.0 && rate <= u32::MAX as f64).then(|| rate.round() as u32)
}

pub(crate) fn pcm<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    out: &mut PcmWriter,
) -> Result<()> {
    let l = layout(src, start)?;
    let c = src.read_vec(l.comm.0, l.comm.1.min(64))?;
    if c.len() < 18 {
        return Err(Error::Malformed("AIFF COMM chunk is too short".into()));
    }
    let channels = u16::from_be_bytes([c[0], c[1]]);
    let frames = u32::from_be_bytes(c[2..6].try_into().unwrap()) as u64;
    let bits = u16::from_be_bytes([c[6], c[7]]);
    let sample_rate = extended_to_u32(&c[8..18])
        .ok_or_else(|| Error::Malformed("AIFF sample rate isn't a valid number".into()))?;

    let little_endian = if l.aifc {
        match c.get(18..22) {
            Some(b"NONE") | Some(b"twos") => false,
            Some(b"sowt") => true,
            Some(other) => {
                return Err(Error::Unsupported(format!(
                    "AIFF-C compression {:?}",
                    String::from_utf8_lossy(other)
                )));
            }
            None => return Err(Error::Malformed("AIFF-C COMM chunk is too short".into())),
        }
    } else {
        false
    };

    let width = bits.div_ceil(8) as u32;
    if channels == 0 || !(1..=4).contains(&width) {
        return Err(Error::Unsupported(format!(
            "AIFF with {channels} channels of {bits}-bit samples"
        )));
    }
    let block = width as usize * channels as usize;
    let shift = width * 8 - bits as u32;

    out.begin(Spec {
        sample_rate,
        channels,
        bits,
    });
    let len = l.ssnd.1.min(frames.saturating_mul(block as u64));
    src.visit(l.ssnd.0, len, block, |bytes| {
        for s in bytes.chunks_exact(width as usize) {
            out.push(pcm::signed(s, little_endian) >> shift);
        }
        Ok(())
    })
}
