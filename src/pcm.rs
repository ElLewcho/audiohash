//! The canonical decoded form.
//!
//! Every lossless format comes down to the same thing: a header with sample
//! rate, channel count, significant bit depth and sample kind, then the
//! samples interleaved. Integer samples are signed, right-justified `i32`
//! little-endian; float samples are their IEEE bits, little-endian. A 16-bit
//! WAV and a 16-bit FLAC of the same audio therefore hash the same, and a
//! 20-bit recording stored in 24-bit WAV containers matches the same
//! recording in a 20-bit FLAC.

use crate::digest::Digest;
use crate::source::Source;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Int = 0,
    Float = 1,
}

pub(crate) struct Spec {
    pub sample_rate: u32,
    pub channels: u16,
    /// Significant bits per sample, not the container size. 32 or 64 for floats.
    pub bits: u16,
    pub kind: Kind,
}

/// How packed integer samples sit in a file.
#[derive(Clone, Copy)]
pub(crate) struct Packed {
    /// Bytes per sample, 1 to 4.
    pub width: usize,
    pub little_endian: bool,
    /// 8-bit WAV is unsigned; everything else is signed.
    pub unsigned: bool,
    /// Container bits minus significant bits.
    pub shift: u32,
}

impl Packed {
    /// Players decode the whole container, so if the bits below the
    /// significant ones aren't all zero, they're part of the audio and the
    /// header's bit depth is wrong. Then the whole container counts.
    pub fn checked<R: std::io::Read + std::io::Seek>(
        self,
        src: &mut Source<R>,
        (pos, len): (u64, u64),
        block: usize,
    ) -> crate::Result<Self> {
        if self.shift == 0 {
            return Ok(self);
        }
        let mask = (1u32 << self.shift) - 1;
        let mut used = false;
        src.visit(pos, len, block, |bytes| {
            used = used
                || bytes
                    .chunks_exact(self.width)
                    .any(|s| self.low(s) & mask != 0);
            Ok(())
        })?;
        Ok(if used {
            Self { shift: 0, ..self }
        } else {
            self
        })
    }

    /// The low byte or bytes of a sample, enough to cover any shift.
    fn low(&self, s: &[u8]) -> u32 {
        let mut v = 0u32;
        for i in 0..self.width {
            let b = if self.little_endian {
                s[i]
            } else {
                s[self.width - 1 - i]
            };
            v |= (b as u32) << (8 * i);
        }
        v
    }
}

const FLUSH_AT: usize = 64 * 1024;

pub(crate) struct PcmWriter<'a> {
    digest: &'a mut Digest,
    buf: Vec<u8>,
}

impl<'a> PcmWriter<'a> {
    pub fn new(digest: &'a mut Digest) -> Self {
        Self {
            digest,
            buf: Vec::with_capacity(FLUSH_AT + 8),
        }
    }

    pub fn begin(&mut self, spec: Spec) {
        self.digest.update(b"audiohash/1/pcm\0");
        self.digest.update(&spec.sample_rate.to_le_bytes());
        self.digest.update(&spec.channels.to_le_bytes());
        self.digest.update(&spec.bits.to_le_bytes());
        self.digest.update(&[spec.kind as u8]);
    }

    /// An integer sample, already right-justified.
    #[inline]
    pub fn push(&mut self, sample: i32) {
        self.buf.extend_from_slice(&sample.to_le_bytes());
        if self.buf.len() >= FLUSH_AT {
            self.flush();
        }
    }

    /// Bytes already in canonical form: little-endian floats.
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        if self.buf.len() >= FLUSH_AT {
            self.flush();
        }
    }

    /// Big-endian floats, `width` bytes each.
    pub fn push_floats_be(&mut self, bytes: &[u8], width: usize) {
        for s in bytes.chunks_exact(width) {
            let mut le = [0u8; 8];
            le[..width].copy_from_slice(s);
            le[..width].reverse();
            self.push_bytes(&le[..width]);
        }
    }

    /// Packed integer samples, converted to the canonical form. Each layout
    /// gets its own loop so the compiler knows the width.
    pub fn push_packed(&mut self, bytes: &[u8], p: Packed) {
        let shift = p.shift;
        match (p.width, p.little_endian) {
            (1, _) if p.unsigned => {
                for &b in bytes {
                    self.push((b as i32 - 128) >> shift);
                }
            }
            (1, _) => {
                for &b in bytes {
                    self.push((b as i8 as i32) >> shift);
                }
            }
            (2, true) => {
                for s in bytes.chunks_exact(2) {
                    self.push(i16::from_le_bytes([s[0], s[1]]) as i32 >> shift);
                }
            }
            (2, false) => {
                for s in bytes.chunks_exact(2) {
                    self.push(i16::from_be_bytes([s[0], s[1]]) as i32 >> shift);
                }
            }
            (3, true) => {
                for s in bytes.chunks_exact(3) {
                    self.push(i32::from_le_bytes([0, s[0], s[1], s[2]]) >> (8 + shift));
                }
            }
            (3, false) => {
                for s in bytes.chunks_exact(3) {
                    self.push(i32::from_be_bytes([s[0], s[1], s[2], 0]) >> (8 + shift));
                }
            }
            (4, true) => {
                for s in bytes.chunks_exact(4) {
                    self.push(i32::from_le_bytes([s[0], s[1], s[2], s[3]]) >> shift);
                }
            }
            (4, false) => {
                for s in bytes.chunks_exact(4) {
                    self.push(i32::from_be_bytes([s[0], s[1], s[2], s[3]]) >> shift);
                }
            }
            _ => unreachable!("sample widths are checked before decoding"),
        }
    }

    fn flush(&mut self) {
        self.digest.update(&self.buf);
        self.buf.clear();
    }

    pub fn finish(mut self) {
        self.flush();
    }
}
