//! FLAC.
//!
//! Stream mode hashes the audio frames plus the three STREAMINFO fields that
//! change how they decode: sample rate, channels and bit depth. Every other
//! metadata block (VORBIS_COMMENT, PICTURE, PADDING, SEEKTABLE…) is skipped,
//! as are ID3 tags some tools glue onto either end. The rest of STREAMINFO
//! (frame size hints, total samples, the MD5 of the audio) is bookkeeping
//! that remuxers rewrite or leave blank, so it doesn't count either.

use std::io::{self, Read, Seek};

use crate::digest::Digest;
use crate::pcm::{Kind, PcmWriter, Spec};
use crate::source::Source;
use crate::{Error, Result, tags};

struct Layout {
    streaminfo: (u64, u64),
    audio: (u64, u64),
}

fn layout<R: Read + Seek>(src: &mut Source<R>, start: u64) -> Result<Layout> {
    let mut magic = [0u8; 4];
    src.read_exact_at(start, &mut magic)?;
    if &magic != b"fLaC" {
        return Err(Error::Malformed("missing fLaC marker".into()));
    }

    let mut streaminfo = None;
    let mut pos = start + 4;
    loop {
        let mut h = [0u8; 4];
        src.read_exact_at(pos, &mut h)
            .map_err(|_| Error::Malformed("FLAC metadata runs past the end of the file".into()))?;
        let last = h[0] & 0x80 != 0;
        let kind = h[0] & 0x7F;
        let len = u32::from_be_bytes([0, h[1], h[2], h[3]]) as u64;
        let body = pos + 4;
        if kind == 127 {
            return Err(Error::Malformed("invalid FLAC metadata block type".into()));
        }
        if kind == 0 {
            streaminfo = Some((body, len));
        }
        pos = body + len;
        if pos > src.len() {
            return Err(Error::Malformed(
                "FLAC metadata runs past the end of the file".into(),
            ));
        }
        if last {
            break;
        }
    }

    let streaminfo = streaminfo.ok_or_else(|| Error::Malformed("FLAC has no STREAMINFO".into()))?;
    let end = tags::trailing_tags_start(src, pos, src.len())?;
    if end < src.len() && streaminfo.1 >= 34 {
        let si = src.read_vec(streaminfo.0, 34)?;
        if holds_frame(src, end, src.len(), &si)? {
            return Err(Error::Malformed(
                "there's FLAC audio hidden in the tags at the end of the file".into(),
            ));
        }
    }
    Ok(Layout {
        streaminfo,
        audio: (pos, end - pos),
    })
}

/// Is there a whole FLAC frame anywhere in `[from, to)`? Decoders skip junk
/// until they find a sync code, so they'd play one hidden in a tag. A frame
/// only counts if claxon decodes it with both its CRCs right, so cover art
/// can't set this off by chance.
fn holds_frame<R: Read + Seek>(
    src: &mut Source<R>,
    from: u64,
    to: u64,
    streaminfo: &[u8],
) -> Result<bool> {
    // Junk passes the header checksum about once in eight million bytes, so
    // honest tags never get near this many. Without a limit, a tag packed
    // with headers would take minutes to check.
    const MAX_HEADERS: usize = 64;
    let mut headers = 0;
    let found = src.find(from, to, 0xFF, MAX_HEADER_LEN, |src, pos, b| {
        if !frame_header_ok(b) {
            return Ok(false);
        }
        headers += 1;
        if headers > MAX_HEADERS {
            return Err(Error::Malformed(
                "the tags at the end of this FLAC file are full of frame headers".into(),
            ));
        }
        let mut head = b"fLaC\x80\x00\x00\x22".to_vec();
        head.extend_from_slice(streaminfo);
        let frame = src.reader_at(pos)?.take((to - pos).min(MAX_FRAME_LEN));
        let decoded = crate::guard("FLAC", || {
            let mut flac =
                claxon::FlacReader::new(io::Cursor::new(head).chain(frame)).map_err(flac_err)?;
            match flac.blocks().read_next_or_eof(Vec::new()) {
                Ok(block) => Ok(block.is_some()),
                // claxon can't decode everything in the spec (escape-coded
                // residuals, for one), but other players can.
                Err(claxon::Error::Unsupported(_)) => Ok(true),
                Err(e) => Err(flac_err(e)),
            }
        });
        Ok(decoded.unwrap_or(false))
    })?;
    Ok(found.is_some())
}

/// The longest a FLAC frame header can be.
const MAX_HEADER_LEN: usize = 16;
/// The longest a FLAC frame can be: 65,536 samples of 8 channels, stored
/// raw at 33 bits (a 32-bit side channel), plus headers.
const MAX_FRAME_LEN: u64 = 65_536 * 8 * 33 / 8 + 64;

/// Does `b` start with a FLAC frame header whose CRC-8 checks out? Players
/// check that checksum before they decode anything, so it's a cheap way to
/// rule out the sync codes that turn up by chance in cover art.
fn frame_header_ok(b: &[u8]) -> bool {
    if b.len() < 6 || b[0] != 0xFF || b[1] & 0xFE != 0xF8 {
        return false;
    }
    let (block_code, rate_code) = (b[2] >> 4, b[2] & 0x0F);
    if block_code == 0 || rate_code == 15 {
        return false;
    }
    // The frame or sample number, coded like UTF-8 in one to seven bytes.
    let number_len = match b[4].leading_ones() {
        0 => 1,
        n @ 2..=7 => n as usize,
        _ => return false,
    };
    let mut len = 4 + number_len;
    len += match block_code {
        6 => 1,
        7 => 2,
        _ => 0,
    };
    len += match rate_code {
        12 => 1,
        13 | 14 => 2,
        _ => 0,
    };
    b.len() > len && crc8(&b[..len]) == b[len]
}

/// CRC-8 with polynomial 0x07, as FLAC frame headers use.
fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |mut c, &x| {
        c ^= x;
        for _ in 0..8 {
            c = if c & 0x80 != 0 { c << 1 ^ 0x07 } else { c << 1 };
        }
        c
    })
}

/// Sample rate, channels and bit depth from a 34-byte STREAMINFO body, as
/// they go into the hash.
pub(crate) fn canonical_streaminfo(si: &[u8]) -> Result<[u8; 6]> {
    if si.len() < 18 {
        return Err(Error::Malformed("FLAC STREAMINFO is too short".into()));
    }
    let rate = (si[10] as u32) << 12 | (si[11] as u32) << 4 | (si[12] as u32) >> 4;
    let channels = ((si[12] >> 1) & 7) + 1;
    let bits = ((si[12] & 1) << 4 | si[13] >> 4) + 1;
    let mut out = [0u8; 6];
    out[..4].copy_from_slice(&rate.to_le_bytes());
    out[4] = channels;
    out[5] = bits;
    Ok(out)
}

pub(crate) fn stream<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    d: &mut Digest,
) -> Result<()> {
    let l = layout(src, start)?;
    let si = src.read_vec(l.streaminfo.0, l.streaminfo.1.min(34))?;
    d.section(&canonical_streaminfo(&si)?);
    src.section(l.audio.0, l.audio.1, d)
}

fn flac_err(e: claxon::Error) -> Error {
    match e {
        claxon::Error::IoError(e) => Error::Io(e),
        other => Error::Malformed(format!("FLAC: {other}")),
    }
}

/// Decode a FLAC stream (starting at `fLaC`) into the canonical PCM form.
fn decode<R: Read>(reader: R, out: &mut PcmWriter) -> Result<()> {
    let mut flac = claxon::FlacReader::new(reader).map_err(flac_err)?;
    let info = flac.streaminfo();
    let channels = info.channels;
    out.begin(Spec {
        sample_rate: info.sample_rate,
        channels: channels as u16,
        bits: info.bits_per_sample as u16,
        kind: Kind::Int,
    });

    let mut blocks = flac.blocks();
    let mut buffer = Vec::new();
    while let Some(block) = blocks.read_next_or_eof(buffer).map_err(flac_err)? {
        // claxon takes the channel count from each frame header and doesn't
        // check it against STREAMINFO, so a broken frame can have fewer.
        if block.channels() != channels {
            return Err(Error::Malformed(format!(
                "FLAC frame has {} channels but the stream has {channels}",
                block.channels()
            )));
        }
        let len = block.duration() as usize;
        match channels {
            1 => {
                for &s in &block.channel(0)[..len] {
                    out.push(s);
                }
            }
            2 => {
                let (l, r) = (&block.channel(0)[..len], &block.channel(1)[..len]);
                for (&a, &b) in l.iter().zip(r) {
                    out.push(a);
                    out.push(b);
                }
            }
            _ => {
                let chans: Vec<&[i32]> = (0..channels).map(|c| &block.channel(c)[..len]).collect();
                for i in 0..len {
                    for c in &chans {
                        out.push(c[i]);
                    }
                }
            }
        }
        buffer = block.into_buffer();
    }
    Ok(())
}

pub(crate) fn pcm<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    out: &mut PcmWriter,
) -> Result<()> {
    let l = layout(src, start)?;
    if l.streaminfo.1 < 34 {
        return Err(Error::Malformed("FLAC STREAMINFO is too short".into()));
    }
    let streaminfo = src.read_vec(l.streaminfo.0, 34)?;
    // The decoder only gets STREAMINFO and the frames, never the file's own
    // metadata blocks. Those don't change the samples, and claxon refuses
    // some real files over them (a Vorbis comment block over 10 MiB, from
    // cover art stuffed into the tags). Stopping at the end of the audio
    // means a trailing ID3v1 tag isn't mistaken for a broken frame.
    let frames = src.reader_at(l.audio.0)?.take(l.audio.1);
    decode_with(&streaminfo, frames, out)
}

/// Decode FLAC frames that live in another container (Ogg, MP4). `frames`
/// hands over one chunk of frame data at a time and `None` at the end.
pub(crate) fn decode_frames(
    streaminfo: &[u8],
    frames: impl FnMut() -> Result<Option<Vec<u8>>>,
    out: &mut PcmWriter,
) -> Result<()> {
    let chunks = Chunks {
        current: io::Cursor::new(Vec::new()),
        next: frames,
    };
    decode_with(streaminfo, chunks, out)
}

/// Decode `frames` as if they followed a native FLAC header holding only
/// `streaminfo`.
fn decode_with(streaminfo: &[u8], frames: impl Read, out: &mut PcmWriter) -> Result<()> {
    if streaminfo.len() < 34 {
        return Err(Error::Malformed("FLAC STREAMINFO is too short".into()));
    }
    // The start of a native FLAC file: marker, then STREAMINFO as the only
    // (and so last) metadata block.
    let mut head = b"fLaC\x80\x00\x00\x22".to_vec();
    head.extend_from_slice(&streaminfo[..34]);
    decode(io::Cursor::new(head).chain(frames), out)
}

/// A reader that pulls its bytes from a closure, one chunk at a time.
struct Chunks<F> {
    current: io::Cursor<Vec<u8>>,
    next: F,
}

impl<F: FnMut() -> Result<Option<Vec<u8>>>> Read for Chunks<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.current.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            match (self.next)() {
                Ok(Some(chunk)) => self.current = io::Cursor::new(chunk),
                Ok(None) => return Ok(0),
                Err(Error::Io(e)) => return Err(e),
                Err(e) => return Err(io::Error::other(e)),
            }
        }
    }
}
