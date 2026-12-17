//! MPEG audio (layers I–III, MPEG-1/2/2.5).
//!
//! Stream mode hashes from the first real frame to the end of the audio,
//! skipping ID3v2 at the front and ID3v1/APE/Lyrics3 at the back. The
//! Xing/Info/VBRI header frame gets special treatment: see `info_frame_bytes`.
//!
//! MP3 has no container, so players find frames by looking for sync words,
//! and they'll play any frame they find. So nothing gets skipped that could
//! hold a frame: bytes between the ID3v2 tags and the first frame are hashed
//! if a frame header turns up anywhere in them, and frames hiding inside the
//! tags at the end are an error.
//!
//! Free-format streams (bitrate index 0) aren't supported: their frame length
//! isn't in the header, so frames can't be found the same way.

use std::io::{self, Read, Seek};

use crate::digest::Digest;
use crate::source::Source;
use crate::{Error, Result, tags};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Version {
    V1,
    V2,
    V25,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameHeader {
    version: Version,
    layer: u8,
    protected: bool,
    bitrate_kbps: u32,
    sample_rate: u32,
    padding: bool,
    mono: bool,
}

const BITRATES: [[u32; 14]; 5] = [
    [
        32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
    ], // V1 L1
    [
        32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
    ], // V1 L2
    [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ], // V1 L3
    [
        32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
    ], // V2 L1
    [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160], // V2 L2/L3
];

/// Version, layer and sample rate from a header, checking everything but the
/// bitrate index.
fn parse_fixed(b: &[u8]) -> Option<(Version, u8, u32)> {
    if b.len() < 4 || b[0] != 0xFF || b[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = match (b[1] >> 3) & 3 {
        0 => Version::V25,
        2 => Version::V2,
        3 => Version::V1,
        _ => return None,
    };
    let layer = match (b[1] >> 1) & 3 {
        1 => 3,
        2 => 2,
        3 => 1,
        _ => return None,
    };
    let rate_index = ((b[2] >> 2) & 3) as usize;
    // Reserved sample rate. (The emphasis bits don't matter: players ignore
    // them, the reserved value included, so a frame with it still plays.)
    if rate_index == 3 {
        return None;
    }
    let sample_rate = match version {
        Version::V1 => [44100, 48000, 32000][rate_index],
        Version::V2 => [22050, 24000, 16000][rate_index],
        Version::V25 => [11025, 12000, 8000][rate_index],
    };
    Some((version, layer, sample_rate))
}

impl FrameHeader {
    fn parse(b: &[u8]) -> Option<Self> {
        let (version, layer, sample_rate) = parse_fixed(b)?;
        let index = (b[2] >> 4) as usize;
        // Free-format (0) and bad (15) bitrates.
        if index == 0 || index == 15 {
            return None;
        }
        let row = match (version, layer) {
            (Version::V1, 1) => 0,
            (Version::V1, 2) => 1,
            (Version::V1, _) => 2,
            (_, 1) => 3,
            _ => 4,
        };
        Some(Self {
            version,
            layer,
            protected: b[1] & 1 == 0,
            bitrate_kbps: BITRATES[row][index - 1],
            sample_rate,
            padding: b[2] & 2 != 0,
            mono: b[3] >> 6 == 3,
        })
    }

    fn frame_len(&self) -> u64 {
        let bits_per_sec = self.bitrate_kbps as u64 * 1000;
        let rate = self.sample_rate as u64;
        let pad = self.padding as u64;
        match self.layer {
            1 => (12 * bits_per_sec / rate + pad) * 4,
            3 if self.version != Version::V1 => 72 * bits_per_sec / rate + pad,
            _ => 144 * bits_per_sec / rate + pad,
        }
    }

    fn side_info_len(&self) -> usize {
        match (self.version == Version::V1, self.mono) {
            (true, false) => 32,
            (true, true) | (false, false) => 17,
            (false, true) => 9,
        }
    }

    fn same_stream(&self, other: &Self) -> bool {
        self.version == other.version
            && self.layer == other.layer
            && self.sample_rate == other.sample_rate
    }
}

/// How many complete frames in a row it takes to believe a sync word is real.
const CONFIRM: usize = 4;
/// How far past the start to look for the first frame.
const SEARCH: u64 = 1 << 20;

/// Does a chain of frames start at `pos`? Every frame in the chain has to fit
/// inside `[pos, end)` and be followed by another frame of the same stream,
/// until `CONFIRM` complete frames have been seen or the chain lands exactly
/// on `end`. A last frame that's been cut short is fine, as long as at least
/// two complete frames came before it: real files get truncated, but two
/// sync words that happen to point at each other in random data aren't proof
/// of anything.
fn chain_ok<R: Read + Seek>(
    src: &mut Source<R>,
    mut pos: u64,
    mut h: FrameHeader,
    end: u64,
) -> io::Result<bool> {
    let mut complete = 0;
    loop {
        let next = pos + h.frame_len();
        if next > end {
            return Ok(complete >= 2);
        }
        complete += 1;
        if next == end || complete >= CONFIRM {
            return Ok(true);
        }
        if end - next < 4 {
            return Ok(complete >= 2);
        }
        let mut nb = [0u8; 4];
        src.read_exact_at(next, &mut nb)?;
        match FrameHeader::parse(&nb) {
            Some(nh) if nh.same_stream(&h) => {
                pos = next;
                h = nh;
            }
            _ => return Ok(false),
        }
    }
}

/// Find the first real frame in `[start, end)`.
pub(crate) fn find_first_frame<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    end: u64,
) -> io::Result<Option<(u64, FrameHeader)>> {
    let span = end.saturating_sub(start).min(SEARCH) as usize;
    let mut window = vec![0u8; span];
    let n = src.read_upto(start, &mut window)?;

    for i in 0..n.saturating_sub(3) {
        if window[i] != 0xFF {
            continue;
        }
        let Some(h) = FrameHeader::parse(&window[i..i + 4]) else {
            continue;
        };
        let pos = start + i as u64;
        if chain_ok(src, pos, h, end)? {
            return Ok(Some((pos, h)));
        }
    }
    Ok(None)
}

/// Does a free-format MPEG header sit right at `pos`? Used to give a clear
/// error instead of "unrecognised format".
pub(crate) fn free_format_at<R: Read + Seek>(src: &mut Source<R>, pos: u64) -> io::Result<bool> {
    let mut b = [0u8; 4];
    if src.read_upto(pos, &mut b)? < 4 {
        return Ok(false);
    }
    Ok(parse_fixed(&b).is_some() && b[2] >> 4 == 0)
}

/// The gapless values from a LAME tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LameTag {
    /// Samples of silence the encoder added at the start.
    pub delay: u16,
    /// Samples of silence the encoder added at the end.
    pub padding: u16,
}

/// A Xing/Info/VBRI header frame: a frame of silence the encoder writes first,
/// carrying the frame count, a seek table and (for LAME) gapless info.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InfoFrame {
    pub lame: Option<LameTag>,
    /// The frame count from a Xing/Info or VBRI header, if it has one.
    pub frames: Option<u32>,
    /// VBRI's frame count includes the header frame itself. Xing's doesn't.
    pub counts_itself: bool,
}

/// Read the 36-byte LAME tag. The delay and padding count whenever the
/// encoder name is `LAME`, `Lavf` or `Lavc`, whatever the version, because
/// that's when FFmpeg and symphonia apply them. (LAME before 3.90 didn't
/// write gapless values, but players read the same bytes as if it had, so
/// they change what comes out.)
fn lame_tag(t: &[u8]) -> Option<LameTag> {
    let known = matches!(&t[..4], b"LAME" | b"Lavf" | b"Lavc");
    known.then(|| LameTag {
        delay: (t[21] as u16) << 4 | (t[22] as u16) >> 4,
        padding: ((t[22] & 0x0F) as u16) << 8 | t[23] as u16,
    })
}

fn parse_info_frame(frame: &[u8], h: &FrameHeader) -> Option<InfoFrame> {
    // The Xing and VBRI offsets are worked out from Layer III side info.
    // Layers I and II don't have info frames.
    if h.layer != 3 {
        return None;
    }

    let at = 4 + if h.protected { 2 } else { 0 } + h.side_info_len();
    if matches!(frame.get(at..at + 4), Some(b"Xing" | b"Info")) {
        let flags = u32::from_be_bytes(frame.get(at + 4..at + 8)?.try_into().ok()?);
        // Only the low four bits mean anything, and players ignore the rest,
        // so I do too.
        let frames = if flags & 1 != 0 {
            frame
                .get(at + 8..at + 12)
                .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
        } else {
            None
        };
        let mut p = at + 8;
        for (bit, len) in [(1, 4), (2, 4), (4, 100), (8, 4)] {
            if flags & bit != 0 {
                p += len;
            }
        }
        let lame = frame.get(p..p + 36).and_then(lame_tag);
        return Some(InfoFrame {
            lame,
            frames,
            counts_itself: false,
        });
    }

    // Fraunhofer's VBRI header always sits 32 bytes after the frame header,
    // followed by a version number that's always 1, then the delay, quality,
    // byte count and frame count.
    if frame.get(36..40) == Some(&b"VBRI"[..]) && frame.get(40..42) == Some(&[0, 1][..]) {
        return Some(InfoFrame {
            lame: None,
            frames: frame
                .get(50..54)
                .map(|b| u32::from_be_bytes(b.try_into().unwrap())),
            counts_itself: true,
        });
    }
    None
}

/// What the Xing/Info/VBRI frame contributes to the stream hash. The result is
/// hashed as its own length-prefixed section; a file with no info frame
/// contributes an empty section.
///
/// The frame decodes to silence, so it's mostly bookkeeping: a seek table,
/// a byte count, and ReplayGain fields that tools like mp3gain rewrite in
/// place. What does change the output is LAME's encoder delay and padding,
/// and a frame count that's wrong, because gapless players stop where it
/// says. So those count, after a byte saying which of them are there. (The
/// caller drops a frame count that matches the frames in the file.) A header
/// frame with neither contributes nothing, which also makes a file hash the
/// same whether or not that frame was stripped.
fn info_frame_bytes(info: &InfoFrame) -> Vec<u8> {
    let mut v = vec![info.lame.is_some() as u8 | (info.frames.is_some() as u8) << 1];
    if v[0] == 0 {
        return Vec::new();
    }
    if let Some(lame) = &info.lame {
        v.extend(lame.delay.to_le_bytes());
        v.extend(lame.padding.to_le_bytes());
    }
    if let Some(frames) = info.frames {
        v.extend(frames.to_le_bytes());
    }
    v
}

/// How many whole frames run back to back from `pos` to `end`? `None` if
/// something that isn't a frame turns up first. A last frame that's been cut
/// short doesn't count, and isn't a problem.
fn frames_to_end<R: Read + Seek>(
    src: &mut Source<R>,
    mut pos: u64,
    end: u64,
) -> io::Result<Option<u64>> {
    let mut n = 0;
    while pos < end {
        let mut b = [0u8; 4];
        if src.read_upto(pos, &mut b)? < 4 || end - pos < 4 {
            return Ok(None);
        }
        let Some(h) = FrameHeader::parse(&b) else {
            return Ok(None);
        };
        pos += h.frame_len();
        if pos > end {
            break;
        }
        n += 1;
    }
    Ok(Some(n))
}

/// Could a player find a frame anywhere in `[from, to)`? Any MPEG audio header
/// counts, free-format included, because some players sync on a single one.
fn could_hold_frames<R: Read + Seek>(src: &mut Source<R>, from: u64, to: u64) -> Result<bool> {
    let found = src.find(from, to, 0xFF, 4, |_, _, b| {
        Ok(b.len() == 4 && parse_fixed(b).is_some() && b[2] >> 4 != 15)
    })?;
    Ok(found.is_some())
}

/// Is there a run of two frames from the same stream as `h` in `[from, to)`?
/// Cover art and other binary tag data turns up single sync words often
/// enough, but two that chain is next to impossible by chance.
fn holds_frames<R: Read + Seek>(
    src: &mut Source<R>,
    from: u64,
    to: u64,
    h: &FrameHeader,
) -> Result<bool> {
    let found = src.find(from, to, 0xFF, 4, |src, pos, b| {
        let Some(first) = FrameHeader::parse(b).filter(|f| f.same_stream(h)) else {
            return Ok(false);
        };
        let mut nb = [0u8; 4];
        let next = pos + first.frame_len();
        if next + 4 > to || src.read_upto(next, &mut nb)? < 4 {
            return Ok(false);
        }
        Ok(FrameHeader::parse(&nb).is_some_and(|n| n.same_stream(h)))
    })?;
    Ok(found.is_some())
}

pub(crate) fn stream<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    d: &mut Digest,
) -> Result<()> {
    let end = tags::trailing_tags_start(src, start, src.len())?;
    let (first, h) = find_first_frame(src, start, end)?
        .ok_or_else(|| Error::Malformed("no MPEG audio frames found".into()))?;
    if holds_frames(src, end, src.len(), &h)? {
        return Err(Error::Malformed(
            "there's MPEG audio hidden in the tags at the end of the file".into(),
        ));
    }
    let len = h.frame_len().min(end - first);
    let frame = src.read_vec(first, len)?;

    let (info, audio_start) = match parse_info_frame(&frame, &h) {
        Some(mut info) => {
            // A frame count that matches the file changes nothing a player
            // does, so it doesn't count, and the header frame can still be
            // stripped without changing the hash.
            if let Some(count) = info.frames {
                let there = frames_to_end(src, first + len, end)?;
                if there.map(|n| n + info.counts_itself as u64) == Some(count as u64) {
                    info.frames = None;
                }
            }
            (info_frame_bytes(&info), first + len)
        }
        None => (Vec::new(), first),
    };
    // Usually nothing, or zero padding a tagger left behind. If a player
    // could find a frame in it, though, it's part of what gets played.
    if could_hold_frames(src, start, first)? {
        src.section(start, first - start, d)?;
    } else {
        d.section(&[]);
    }
    d.section(&info);
    src.section(audio_start, end - audio_start, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lame_tag_needs_a_known_encoder() {
        let mut t = [0u8; 36];
        t[..9].copy_from_slice(b"LAME3.88b");
        assert!(lame_tag(&t).is_some());
        t[..9].copy_from_slice(b"Junk1.234");
        assert!(lame_tag(&t).is_none());
    }
}
