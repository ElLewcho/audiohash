//! Ogg: Vorbis, Opus and FLAC.
//!
//! Tag editors rewrite Ogg files more than most: change a comment and the
//! pages after it get renumbered and re-checksummed, and sometimes split
//! differently. So stream mode doesn't hash pages. It hashes the logical
//! stream inside them: the codec headers (minus the comment header), then
//! every audio packet, then the final granule position, which tells a player
//! where the audio really ends. Packets go in as Ogg segments (a length byte
//! and the bytes), which depends only on the packets, not on how they were
//! split into pages.
//!
//! Each logical stream gets its own digest, and the results go into the main
//! hash in the order the streams start. That handles chained files (one
//! stream after another) and multiplexed ones (streams interleaved). Streams
//! that aren't Vorbis, Opus or FLAC (Skeleton, Theora video…) are skipped.

use std::collections::HashMap;
use std::io::{Read, Seek};

use crate::digest::{Algorithm, Digest};
use crate::pcm::PcmWriter;
use crate::source::Source;
use crate::{Error, Result, flac, tags};

/// More logical streams than this and the file is treated as hostile.
const MAX_STREAMS: usize = 256;
/// The first packet of a stream identifies the codec. Real ones are tiny.
const MAX_FIRST_PACKET: usize = 64 * 1024;
/// Largest packet the FLAC decoding path will assemble in memory.
const MAX_PACKET: usize = 16 << 20;

const BOS: u8 = 2;
const EOS: u8 = 4;
const NO_GRANULE: u64 = u64::MAX;

struct Page {
    flags: u8,
    granule: u64,
    serial: u32,
    lacing: Vec<u8>,
    body: Vec<u8>,
}

/// Read the page at `pos`. A page cut short by the end of the file counts as
/// the end of the stream: it can't be decoded anyway.
fn read_page<R: Read + Seek>(
    src: &mut Source<R>,
    pos: u64,
    end: u64,
) -> Result<Option<(Page, u64)>> {
    if end.saturating_sub(pos) < 27 {
        return Ok(None);
    }
    let mut h = [0u8; 27];
    src.read_exact_at(pos, &mut h)?;
    if &h[0..4] != b"OggS" {
        return Err(Error::Malformed(format!(
            "expected an Ogg page at byte {pos}"
        )));
    }
    if h[4] != 0 {
        return Err(Error::Malformed(format!("unknown Ogg version {}", h[4])));
    }
    let segments = h[26] as u64;
    if end - pos < 27 + segments {
        return Ok(None);
    }
    let lacing = src.read_vec(pos + 27, segments)?;
    let body_len: u64 = lacing.iter().map(|&l| l as u64).sum();
    let body_at = pos + 27 + segments;
    if end - body_at < body_len {
        return Ok(None);
    }
    let body = src.read_vec(body_at, body_len)?;
    Ok(Some((
        Page {
            flags: h[5],
            granule: u64::from_le_bytes(h[6..14].try_into().unwrap()),
            serial: u32::from_le_bytes(h[14..18].try_into().unwrap()),
            lacing,
            body,
        },
        body_at + body_len,
    )))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec {
    Vorbis,
    Opus,
    Flac,
}

/// Audio codecs Ogg can carry that aren't hashed (yet).
fn unsupported_audio(first: &[u8]) -> Option<&'static str> {
    if first.starts_with(b"Speex   ") {
        Some("Ogg Speex")
    } else if first.starts_with(b"PCM     ") {
        Some("Ogg PCM")
    } else {
        None
    }
}

fn identify(first: &[u8]) -> Option<Codec> {
    if first.starts_with(b"\x01vorbis") {
        Some(Codec::Vorbis)
    } else if first.starts_with(b"OpusHead") {
        Some(Codec::Opus)
    } else if first.starts_with(b"\x7FFLAC") {
        Some(Codec::Flac)
    } else {
        None
    }
}

/// STREAMINFO from the first packet of an Ogg FLAC stream: `\x7FFLAC`,
/// version, header count, `fLaC`, a metadata block header, then the block.
fn flac_streaminfo(first: &[u8]) -> Result<&[u8]> {
    first
        .get(17..51)
        .filter(|_| &first[9..13] == b"fLaC")
        .ok_or_else(|| Error::Malformed("Ogg FLAC header is too short".into()))
}

/// What a packet is for, decided at its first byte.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Hash,
    Skip,
}

struct Stream {
    /// `None` until the first packet is complete; `Some(None)` for a codec
    /// that isn't hashed.
    codec: Option<Option<Codec>>,
    /// Set for audio codecs that are recognised but can't be hashed.
    unsupported: Option<&'static str>,
    first: Vec<u8>,
    packet: usize,
    /// The role of the packet in progress, once its first byte has been seen.
    role: Option<Role>,
    digest: Digest,
    granule: u64,
}

impl Stream {
    fn new(algorithm: Algorithm) -> Self {
        Self {
            codec: None,
            unsupported: None,
            first: Vec::new(),
            packet: 0,
            role: None,
            digest: Digest::new(algorithm),
            granule: NO_GRANULE,
        }
    }

    /// Finish the first packet: work out the codec and hash its header.
    fn identify(&mut self) -> Result<()> {
        let codec = identify(&self.first);
        match codec {
            Some(Codec::Vorbis) => {
                self.digest.update(b"vorbis\0");
                self.digest.section(&self.first);
            }
            Some(Codec::Opus) => {
                // OpusHead carries the pre-skip (gapless start) and the
                // output gain. Both change what comes out of a decoder, so
                // the whole header counts. ReplayGain/R128 *tags* live in
                // OpusTags, which is skipped.
                self.digest.update(b"opus\0");
                self.digest.section(&self.first);
            }
            Some(Codec::Flac) => {
                let si = flac::canonical_streaminfo(flac_streaminfo(&self.first)?)?;
                self.digest.update(b"flac\0");
                self.digest.section(&si);
            }
            None => self.unsupported = unsupported_audio(&self.first),
        }
        self.codec = Some(codec);
        self.first = Vec::new();
        Ok(())
    }

    /// Decide whether the packet starting with `first_byte` gets hashed.
    fn role(&self, first_byte: Option<u8>) -> Role {
        match self.codec {
            // Vorbis: 1 is the comment header, 2 the setup header, then audio.
            Some(Some(Codec::Vorbis)) if self.packet == 1 => Role::Skip,
            Some(Some(Codec::Vorbis)) => Role::Hash,
            // Opus: 1 is OpusTags, then audio.
            Some(Some(Codec::Opus)) if self.packet == 1 => Role::Skip,
            Some(Some(Codec::Opus)) => Role::Hash,
            // FLAC: metadata blocks (tags, pictures, padding) come before
            // the frames; frames always start with a 0xFF sync byte.
            Some(Some(Codec::Flac)) if first_byte == Some(0xFF) => Role::Hash,
            _ => Role::Skip,
        }
    }

    fn feed(&mut self, segment: &[u8], last_of_packet: bool) -> Result<()> {
        if self.packet == 0 {
            if self.first.len() + segment.len() <= MAX_FIRST_PACKET {
                self.first.extend_from_slice(segment);
            } else {
                self.first.clear(); // too big to be a known header
                self.first.extend_from_slice(b"oversized");
            }
            if last_of_packet {
                self.identify()?;
                self.packet = 1;
            }
            return Ok(());
        }

        let role = match self.role {
            Some(r) => r,
            None => {
                let r = self.role(segment.first().copied());
                self.role = Some(r);
                r
            }
        };
        if role == Role::Hash {
            self.digest.update(&[segment.len() as u8]);
            self.digest.update(segment);
        }
        if last_of_packet {
            self.packet += 1;
            self.role = None;
        }
        Ok(())
    }
}

/// Walk every page from `start`, calling `f` for each. Strips trailing tags
/// first; some taggers append ID3v1 or APE to Ogg files.
fn pages<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    mut f: impl FnMut(Page) -> Result<bool>,
) -> Result<()> {
    let end = tags::trailing_tags_start(src, start, src.len())?;
    let mut pos = start;
    while let Some((page, next)) = read_page(src, pos, end)? {
        if !f(page)? {
            break;
        }
        pos = next;
    }
    Ok(())
}

pub(crate) fn stream<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    d: &mut Digest,
    algorithm: Algorithm,
) -> Result<()> {
    let mut streams: Vec<Stream> = Vec::new();
    let mut active: HashMap<u32, usize> = HashMap::new();

    pages(src, start, |page| {
        let index = match active.get(&page.serial) {
            Some(&i) => i,
            None if page.flags & BOS != 0 => {
                if streams.len() >= MAX_STREAMS {
                    return Err(Error::Malformed("too many Ogg streams".into()));
                }
                streams.push(Stream::new(algorithm));
                active.insert(page.serial, streams.len() - 1);
                streams.len() - 1
            }
            // A page for a stream that never started: nothing to attach it to.
            None => return Ok(true),
        };
        let s = &mut streams[index];
        let mut at = 0;
        for &l in &page.lacing {
            let segment = &page.body[at..at + l as usize];
            at += l as usize;
            s.feed(segment, l < 255)?;
        }
        if page.granule != NO_GRANULE {
            s.granule = page.granule;
        }
        if page.flags & EOS != 0 {
            active.remove(&page.serial);
        }
        Ok(true)
    })?;

    let mut hashed = 0;
    let unsupported = streams.iter().find_map(|s| s.unsupported);
    for s in streams {
        if let Some(Some(_)) = s.codec {
            let mut digest = s.digest;
            digest.update(&s.granule.to_le_bytes());
            d.section(&digest.finalize());
            hashed += 1;
        }
    }
    match (hashed, unsupported) {
        (0, Some(what)) => Err(Error::Unsupported(what.into())),
        (0, None) => Err(Error::NoAudio),
        _ => Ok(()),
    }
}

/// Collects the packets of one logical stream, for decoding.
struct Packets {
    serial: Option<u32>,
    pos: u64,
    end: u64,
    partial: Vec<u8>,
    ready: std::collections::VecDeque<Vec<u8>>,
    done: bool,
}

impl Packets {
    fn next<R: Read + Seek>(&mut self, src: &mut Source<R>) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(p) = self.ready.pop_front() {
                return Ok(Some(p));
            }
            if self.done {
                return Ok(None);
            }
            let Some((page, next)) = read_page(src, self.pos, self.end)? else {
                self.done = true;
                continue;
            };
            self.pos = next;

            let first = &page.body[..page.lacing.first().map_or(0, |&l| l as usize)];
            let starts_audio = page.flags & BOS != 0 && identify(first).is_some();
            match self.serial {
                // Follow the first audio stream; skip Skeleton and friends.
                None if starts_audio => self.serial = Some(page.serial),
                None => continue,
                // Another audio stream starting means there's more than one
                // thing to decode, and no single answer for the hash.
                Some(s) if s != page.serial && starts_audio => {
                    return Err(Error::Unsupported(
                        "decoded hashing of Ogg files with more than one audio stream".into(),
                    ));
                }
                Some(s) if s != page.serial => continue,
                Some(_) => {}
            }

            let mut at = 0;
            for &l in &page.lacing {
                self.partial
                    .extend_from_slice(&page.body[at..at + l as usize]);
                at += l as usize;
                if self.partial.len() > MAX_PACKET {
                    return Err(Error::Malformed("Ogg packet is implausibly large".into()));
                }
                if l < 255 {
                    self.ready.push_back(std::mem::take(&mut self.partial));
                }
            }
            if page.flags & EOS != 0 {
                self.done = true;
            }
        }
    }
}

pub(crate) fn pcm<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    out: &mut PcmWriter,
) -> Result<()> {
    let end = tags::trailing_tags_start(src, start, src.len())?;
    let mut packets = Packets {
        serial: None,
        pos: start,
        end,
        partial: Vec::new(),
        ready: Default::default(),
        done: false,
    };
    let Some(first) = packets.next(src)? else {
        return Err(Error::NoAudio);
    };
    match identify(&first) {
        Some(Codec::Flac) => {}
        Some(Codec::Vorbis) => return Err(Error::Lossy("Vorbis")),
        Some(Codec::Opus) => return Err(Error::Lossy("Opus")),
        None => return Err(Error::NoAudio),
    }
    let streaminfo = flac_streaminfo(&first)?.to_vec();
    flac::decode_frames(
        &streaminfo,
        || loop {
            match packets.next(src)? {
                Some(p) if p.first() == Some(&0xFF) => return Ok(Some(p)),
                Some(_) => continue, // a metadata block
                None => return Ok(None),
            }
        },
        out,
    )
}
