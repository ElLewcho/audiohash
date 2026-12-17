//! The canonical decoded form.
//!
//! Every lossless format is reduced to the same thing: a header with sample
//! rate, channel count and bit depth, then the samples interleaved as signed,
//! right-justified `i32` little-endian. A 16-bit WAV and a 16-bit FLAC of the
//! same audio therefore hash the same, and a 20-bit recording stored in 24-bit
//! WAV containers matches the same recording in a 20-bit FLAC.

use crate::digest::Digest;

pub(crate) struct Spec {
    pub sample_rate: u32,
    pub channels: u16,
    /// Significant bits per sample, not the container size.
    pub bits: u16,
}

pub(crate) struct PcmWriter<'a> {
    digest: &'a mut Digest,
    buf: Vec<u8>,
}

impl<'a> PcmWriter<'a> {
    pub fn new(digest: &'a mut Digest) -> Self {
        Self {
            digest,
            buf: Vec::with_capacity(64 * 1024),
        }
    }

    pub fn begin(&mut self, spec: Spec) {
        self.digest.update(b"audiohash/1/pcm\0");
        self.digest.update(&spec.sample_rate.to_le_bytes());
        self.digest.update(&spec.channels.to_le_bytes());
        self.digest.update(&spec.bits.to_le_bytes());
    }

    pub fn push(&mut self, sample: i32) {
        self.buf.extend_from_slice(&sample.to_le_bytes());
        if self.buf.len() >= 64 * 1024 {
            self.flush();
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

/// Assemble `bytes` (1 to 4 of them) as a signed integer.
pub(crate) fn signed(bytes: &[u8], little_endian: bool) -> i32 {
    let mut raw = 0u32;
    if little_endian {
        for (i, b) in bytes.iter().enumerate() {
            raw |= (*b as u32) << (8 * i);
        }
    } else {
        for b in bytes {
            raw = (raw << 8) | *b as u32;
        }
    }
    let shift = 32 - 8 * bytes.len() as u32;
    ((raw << shift) as i32) >> shift
}
