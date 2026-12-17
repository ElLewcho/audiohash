//! Ogg: Vorbis, Opus and FLAC.
//!
//! Tag editors rewrite Ogg files more than most: change a comment and the
//! pages after it get renumbered and re-checksummed, and sometimes split
//! differently. So stream mode doesn't hash pages. It hashes the logical
//! stream inside them: the codec headers (minus the comment header), then
//! every audio packet, then where the audio starts and ends. Packets go in as
//! Ogg segments (a length byte and the bytes), which depends only on the
//! packets, not on how they were split into pages.
//!
//! Where the audio ends is the granule position on the last page. Where it
//! starts is the first granule minus the length of the packets up to it, and
//! packet lengths come from the packets themselves (Opus TOC bytes, Vorbis
//! block sizes, FLAC frame headers), so repaginating doesn't move it. Every
//! granule in between has to agree with those two. Players take each one at
//! its word, so one that's been nudged would trim the audio differently.
//!
//! Each logical stream gets its own digest, and the results go into the main
//! hash in the order the streams start. That handles chained files (one
//! stream after another) and multiplexed ones (streams interleaved). Streams
//! that are known not to be audio (Skeleton, Theora, Kate…) are skipped. Any
//! other stream that isn't Vorbis, Opus or FLAC is an error, because I can't
//! tell what's in it.
//!
//! The pages get checked too: every checksum, every sequence number, and that
//! they run back to back with nothing hiding in the tags at either end.
//! Players skip broken pages and search for the next "OggS", so anything that
//! looks like a page to them has to be accounted for here.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek};

use crate::digest::{Algorithm, Digest};
use crate::pcm::PcmWriter;
use crate::source::Source;
use crate::{Error, Result, flac, tags};

/// More logical streams than this and the file is treated as hostile.
const MAX_STREAMS: usize = 256;
/// Largest packet the FLAC decoding path will assemble in memory.
const MAX_PACKET: usize = 16 << 20;
/// Largest Vorbis setup header I'll keep to read the modes from. Real ones
/// are a few KiB, and every stream in a multiplexed file could be holding
/// one at once.
const MAX_SETUP: usize = 1 << 20;
/// Tags with more "OggS" patterns in them than this are called malformed
/// rather than checked one by one.
const MAX_CAPTURES: usize = 64;

const CONTINUED: u8 = 1;
const BOS: u8 = 2;
const EOS: u8 = 4;
const NO_GRANULE: u64 = u64::MAX;

fn malformed(what: impl Into<String>) -> Error {
    Error::Malformed(what.into())
}

// ---------------------------------------------------------------- pages

/// Ogg's CRC-32: polynomial 0x04C11DB7, starting from zero, not reflected.
/// There are eight tables so it can take eight bytes at a time.
static CRC: [[u32; 256]; 8] = {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 0x8000_0000 != 0 {
                (c << 1) ^ 0x04C1_1DB7
            } else {
                c << 1
            };
            bit += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut i = 0;
        while i < 256 {
            let c = t[k - 1][i];
            t[k][i] = (c << 8) ^ t[0][(c >> 24) as usize];
            i += 1;
        }
        k += 1;
    }
    t
};

fn crc32(mut crc: u32, bytes: &[u8]) -> u32 {
    let mut chunks = bytes.chunks_exact(8);
    for b in &mut chunks {
        let c = crc.to_be_bytes();
        crc = CRC[7][(b[0] ^ c[0]) as usize]
            ^ CRC[6][(b[1] ^ c[1]) as usize]
            ^ CRC[5][(b[2] ^ c[2]) as usize]
            ^ CRC[4][(b[3] ^ c[3]) as usize]
            ^ CRC[3][b[4] as usize]
            ^ CRC[2][b[5] as usize]
            ^ CRC[1][b[6] as usize]
            ^ CRC[0][b[7] as usize];
    }
    for &b in chunks.remainder() {
        crc = (crc << 8) ^ CRC[0][((crc >> 24) as u8 ^ b) as usize];
    }
    crc
}

struct Page {
    version: u8,
    flags: u8,
    granule: u64,
    serial: u32,
    sequence: u32,
    lacing: Vec<u8>,
    body: Vec<u8>,
}

impl Page {
    /// Each segment, and whether it's the last one of its packet.
    fn segments(&self) -> impl Iterator<Item = (&[u8], bool)> {
        let mut at = 0;
        self.lacing.iter().map(move |&l| {
            let segment = &self.body[at..at + l as usize];
            at += l as usize;
            (segment, l < 255)
        })
    }
}

enum Parsed {
    /// A whole page with a good checksum, and where the next one starts.
    Page(Page, u64),
    /// Too few bytes before the limit for a whole page.
    Short,
    /// Not a page, and why.
    Bad(String),
}

/// Whether `[from, to)` is all zero bytes.
fn all_zeros<R: Read + Seek>(src: &mut Source<R>, from: u64, to: u64) -> Result<bool> {
    let mut zeros = true;
    src.visit(from, to - from, 1, |chunk| {
        zeros &= chunk.iter().all(|&b| b == 0);
        Ok(())
    })?;
    Ok(zeros)
}

/// Read the page at `pos`, which has to finish by `end`.
fn parse_page<R: Read + Seek>(src: &mut Source<R>, pos: u64, end: u64) -> Result<Parsed> {
    let left = end.saturating_sub(pos);
    if left == 0 {
        return Ok(Parsed::Short);
    }
    // Check the capture pattern first, even if there's less than a page
    // left, so a few bytes of junk aren't taken for a page cut short.
    let mut h = [0u8; 27];
    let have = left.min(27) as usize;
    src.read_exact_at(pos, &mut h[..have])?;
    if h[..have.min(4)] != b"OggS"[..have.min(4)] {
        return Ok(Parsed::Bad(format!("expected an Ogg page at byte {pos}")));
    }
    if have < 27 {
        return Ok(Parsed::Short);
    }
    let segments = h[26] as u64;
    if end - pos < 27 + segments {
        return Ok(Parsed::Short);
    }
    let lacing = src.read_vec(pos + 27, segments)?;
    let body_len: u64 = lacing.iter().map(|&l| l as u64).sum();
    let body_at = pos + 27 + segments;
    if end - body_at < body_len {
        return Ok(Parsed::Short);
    }
    let body = src.read_vec(body_at, body_len)?;
    let stored = u32::from_le_bytes(h[22..26].try_into().unwrap());
    h[22..26].fill(0);
    if crc32(crc32(crc32(0, &h), &lacing), &body) != stored {
        return Ok(Parsed::Bad(format!(
            "the Ogg page at byte {pos} has a bad checksum"
        )));
    }
    let page = Page {
        version: h[4],
        flags: h[5],
        granule: u64::from_le_bytes(h[6..14].try_into().unwrap()),
        serial: u32::from_le_bytes(h[14..18].try_into().unwrap()),
        sequence: u32::from_le_bytes(h[18..22].try_into().unwrap()),
        lacing,
        body,
    };
    Ok(Parsed::Page(page, body_at + body_len))
}

/// Players find pages by searching for "OggS", so a whole page with a good
/// checksum anywhere in `[from, to)` would get played, tag or no tag. That
/// region's only allowed to be tags, so a page there makes the file
/// malformed.
fn no_hidden_pages<R: Read + Seek>(src: &mut Source<R>, from: u64, to: u64) -> Result<()> {
    let mut found = Vec::new();
    // The last three bytes of the previous chunk, for patterns split across.
    let mut carry = Vec::new();
    let mut at = from;
    src.visit(from, to - from, 1, |chunk| {
        let mut buf = std::mem::take(&mut carry);
        let buf_at = at - buf.len() as u64;
        buf.extend_from_slice(chunk);
        for (i, w) in buf.windows(4).enumerate() {
            if w == b"OggS" {
                if found.len() == MAX_CAPTURES {
                    return Err(malformed("the tags are full of Ogg capture patterns"));
                }
                found.push(buf_at + i as u64);
            }
        }
        at += chunk.len() as u64;
        carry = buf.split_off(buf.len().saturating_sub(3));
        Ok(())
    })?;
    for pos in found {
        if let Parsed::Page(..) = parse_page(src, pos, src.len())? {
            return Err(malformed(format!(
                "there's an Ogg page hidden in the tags at byte {pos}"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- codecs

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec {
    Vorbis,
    Opus,
    Flac,
}

enum Ident {
    Audio(Codec),
    /// Known, and known not to be audio.
    NotAudio,
    /// Audio, or might be, that I can't hash.
    Unsupported(&'static str),
}

/// The start of the first packet of streams that are known not to be audio.
/// Skeleton's fisbone packets come later in its own stream.
const NOT_AUDIO: [&[u8]; 9] = [
    b"fishead\0",      // Skeleton
    b"\x80theora",     // Theora
    b"\x80daala",      // Daala
    b"BBCD\0",         // Dirac
    b"\x80kate\0\0\0", // Kate
    b"OVP80",          // VP8
    b"CMML\0\0\0\0",   // CMML
    b"\x01video",      // OGM video
    b"\x01text",       // OGM text
];

/// Audio codecs Ogg can carry that aren't hashed (yet).
const UNSUPPORTED: [(&[u8], &str); 4] = [
    (b"Speex   ", "Ogg Speex"),
    (b"PCM     ", "Ogg PCM"),
    (b"CELT    ", "Ogg CELT"),
    (
        b"fLaC",
        "Ogg FLAC in the old mapping (a bare fLaC first packet)",
    ),
];

/// What a stream is, from the start of its first packet.
fn identify(first: &[u8]) -> Ident {
    if first.starts_with(b"\x01vorbis") {
        Ident::Audio(Codec::Vorbis)
    } else if first.starts_with(b"OpusHead") {
        Ident::Audio(Codec::Opus)
    } else if first.starts_with(b"\x7FFLAC") {
        Ident::Audio(Codec::Flac)
    } else if NOT_AUDIO.iter().any(|m| first.starts_with(m)) {
        Ident::NotAudio
    } else {
        let name = UNSUPPORTED
            .iter()
            .find(|(m, _)| first.starts_with(m))
            .map_or("Ogg stream with an unknown codec", |&(_, name)| name);
        Ident::Unsupported(name)
    }
}

/// Samples (at 48 kHz) in an Opus packet, from its TOC byte and, for code 3,
/// the frame count byte after it (RFC 6716, section 3.1).
fn opus_duration(packet: &[u8]) -> Result<u64> {
    let bad = || malformed("an Opus packet has a bad TOC byte");
    let &toc = packet.first().ok_or_else(bad)?;
    let config = (toc >> 3) as usize;
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][config & 3], // SILK
        12..=15 => [480, 960][config & 1],            // hybrid
        _ => [120, 240, 480, 960][config & 3],        // CELT
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => match packet.get(1).map(|c| c & 0x3F) {
            Some(n) if n > 0 => n as u64,
            _ => return Err(bad()),
        },
    };
    // A packet can't hold more than 120 ms.
    let samples = frame * frames;
    if samples > 5760 {
        return Err(bad());
    }
    Ok(samples)
}

/// Samples in an Ogg FLAC packet, from the block size in its frame header.
fn flac_duration(frame: &[u8]) -> Result<u64> {
    let bad = || malformed("an Ogg FLAC packet isn't a FLAC frame");
    let &[0xFF, sync, code, ..] = frame else {
        return Err(bad());
    };
    if sync & 0xFE != 0xF8 {
        return Err(bad());
    }
    Ok(match code >> 4 {
        0 => return Err(bad()),
        1 => 192,
        n @ 2..=5 => 576 << (n - 2),
        n @ 8..=15 => 256 << (n - 8),
        n => {
            // 6 and 7: an 8 or 16-bit size less one, after the frame or
            // sample number, which is coded like UTF-8 in one to seven bytes.
            let at = 4 + match frame.get(4).ok_or_else(bad)?.leading_ones() {
                0 => 1,
                len @ 2..=7 => len as usize,
                _ => return Err(bad()),
            };
            let size = match (n, frame.get(at), frame.get(at + 1)) {
                (6, Some(&b), _) => b as u64,
                (7, Some(&hi), Some(&lo)) => u16::from_be_bytes([hi, lo]) as u64,
                _ => return Err(bad()),
            };
            size + 1
        }
    })
}

struct Vorbis {
    /// Short and long block sizes.
    blocksizes: [u32; 2],
    /// Whether each mode uses long blocks.
    modes: Vec<bool>,
    /// The setup header as it comes in. The modes get read from it once it's
    /// all there.
    setup: Vec<u8>,
    /// Whether the last audio packet was a long block.
    previous: Option<bool>,
}

impl Vorbis {
    fn new(ident: &[u8]) -> Result<Self> {
        // The signature, version, channels, rate and three bitrates take 28
        // bytes. Then come the block sizes, two powers of two in one byte,
        // and the framing bit.
        let (Some(&sizes), Some(&framing)) = (ident.get(28), ident.get(29)) else {
            return Err(malformed("Vorbis identification header is too short"));
        };
        let (short, long) = (sizes & 0x0F, sizes >> 4);
        if !(6..=13).contains(&short) || !(short..=13).contains(&long) || framing & 1 == 0 {
            return Err(malformed("Vorbis identification header is broken"));
        }
        Ok(Self {
            blocksizes: [1 << short, 1 << long],
            modes: Vec::new(),
            setup: Vec::new(),
            previous: None,
        })
    }

    /// Samples an audio packet adds: (previous block size + this one) / 4,
    /// and none for the first.
    fn duration(&mut self, packet: &[u8]) -> Result<u64> {
        let bad = || malformed("a Vorbis audio packet doesn't fit the setup header");
        let &first = packet.first().ok_or_else(bad)?;
        // A zero bit for audio, then the mode number, then for long blocks
        // whether the block before was long too.
        if first & 1 != 0 {
            return Err(bad());
        }
        let bits = usize::BITS - self.modes.len().saturating_sub(1).leading_zeros();
        let mode = (first as usize >> 1) & ((1 << bits) - 1);
        let &long = self.modes.get(mode).ok_or_else(bad)?;
        // libvorbis counts samples from the block that really came before,
        // FFmpeg from this flag. They'd better agree.
        if let (true, Some(previous)) = (long, self.previous) {
            if ((first >> (1 + bits)) & 1 == 1) != previous {
                return Err(bad());
            }
        }
        let samples = match self.previous {
            Some(previous) => {
                (self.blocksizes[previous as usize] + self.blocksizes[long as usize]) as u64 / 4
            }
            None => 0,
        };
        self.previous = Some(long);
        Ok(samples)
    }
}

/// Reads bits from the end of a packet towards the start. Vorbis packs
/// fields from the low bit of each byte, so read this way each field still
/// comes out the right way round. Only their order is reversed.
#[derive(Clone)]
struct Backwards<'a> {
    data: &'a [u8],
    left: usize,
}

impl Backwards<'_> {
    fn read(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            let bit = match self.left.checked_sub(1) {
                Some(at) => {
                    self.left = at;
                    (self.data[at / 8] >> (at % 8)) & 1
                }
                None => 0,
            };
            v = (v << 1) | bit as u32;
        }
        v
    }

    fn skip(&mut self, n: usize) {
        self.left = self.left.saturating_sub(n);
    }
}

/// The block flag of each Vorbis mode, read backwards from the end of the
/// setup header the way FFmpeg's libavcodec/vorbis_parser.c does it. Reading
/// it forwards would mean decoding every codebook, floor and residue first.
fn vorbis_modes(setup: &[u8]) -> Result<Vec<bool>> {
    let bad = || malformed("can't find the modes in the Vorbis setup header");
    let mut bits = Backwards {
        data: setup,
        left: setup.len() * 8,
    };
    // Past the padding to the framing bit.
    loop {
        if bits.left <= 97 {
            return Err(bad());
        }
        if bits.read(1) == 1 {
            break;
        }
    }
    let modes_end = bits.left;
    // Each mode, last first: an 8-bit mapping number under 64, two 16-bit
    // zeros (window and transform type) and the block flag. Before them all
    // is the mode count less one, in 6 bits. Carry on while it still looks
    // like modes and take the furthest point where that count matches.
    let (mut seen, mut count) = (0, 0);
    while bits.left >= 97 {
        if bits.read(8) > 63 || bits.read(16) != 0 || bits.read(16) != 0 {
            break;
        }
        bits.skip(1);
        seen += 1;
        if seen > 64 {
            break;
        }
        if bits.clone().read(6) as usize + 1 == seen {
            count = seen;
        }
    }
    // FFmpeg stops at 63 so the flag for the block before always sits in
    // the packet's first byte.
    if count == 0 || count > 63 {
        return Err(bad());
    }
    let mut bits = Backwards {
        data: setup,
        left: modes_end,
    };
    let mut modes = vec![false; count];
    for long in modes.iter_mut().rev() {
        bits.skip(40);
        *long = bits.read(1) == 1;
    }
    Ok(modes)
}

struct Flac {
    streaminfo: [u8; 34],
    /// The last metadata block's been seen, so it's frames from here on.
    frames: bool,
    /// How long the metadata packet in progress should be.
    block_len: u64,
}

impl Flac {
    fn new(first: &[u8], whole: bool) -> Result<Self> {
        // `\x7FFLAC`, the mapping version, the header count, `fLaC`, then
        // STREAMINFO with its block header, and nothing else. libFLAC reads
        // Ogg FLAC as one run of bytes, so anything more in this packet would
        // get read as more metadata or as frames.
        if !whole
            || first.len() != 51
            || &first[9..13] != b"fLaC"
            || first[13] & 0x7F != 0
            || first[14..17] != [0, 0, 34]
        {
            return Err(malformed("Ogg FLAC header packet is broken"));
        }
        Ok(Self {
            streaminfo: first[17..51].try_into().unwrap(),
            frames: first[13] & 0x80 != 0,
            block_len: 0,
        })
    }
}

// ---------------------------------------------------------------- streams

enum Kind {
    /// Nothing of the first packet yet.
    New,
    Vorbis(Vorbis),
    Opus,
    Flac(Flac),
    NotAudio,
}

/// What a packet's for, decided at its first segment.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Codec setup that changes how the audio decodes: hashed.
    Header,
    /// The Vorbis setup header: hashed, and kept to read the modes from.
    VorbisSetup,
    /// Audio: hashed, and its length counted.
    Audio,
    /// Comments, FLAC metadata and streams that aren't audio.
    Skip,
    /// An empty packet where Ogg FLAC frames go. FFmpeg's FLAC encoder ends
    /// with one (it carries the final STREAMINFO on the side), and decoders
    /// get nothing out of it.
    Nothing,
}

/// A header packet has to start with its signature, or the stream's broken.
fn header(first: &[u8], signature: &[u8], what: &str, role: Role) -> Result<Role> {
    if first.starts_with(signature) {
        Ok(role)
    } else {
        Err(malformed(format!("{what} is missing")))
    }
}

struct Stream {
    serial: u32,
    /// Where its first page is.
    at: u64,
    kind: Kind,
    algorithm: Option<Algorithm>,
    digest: Option<Digest>,
    next_sequence: u32,
    /// Packets finished so far.
    packets: usize,
    /// What's happening to the packet in progress, if there is one.
    current: Option<Role>,
    current_len: u64,
    /// Samples in the packet in progress, if it's audio.
    current_samples: u64,
    /// Samples in the audio packets finished so far.
    samples: u64,
    /// Where the audio starts, once a granule position pins it down.
    start: Option<i128>,
    /// The granule position on the last page that finished an audio packet.
    granule: u64,
}

impl Stream {
    fn new(serial: u32, at: u64, sequence: u32, algorithm: Option<Algorithm>) -> Self {
        Self {
            serial,
            at,
            kind: Kind::New,
            algorithm,
            digest: None,
            next_sequence: sequence,
            packets: 0,
            current: None,
            current_len: 0,
            current_samples: 0,
            samples: 0,
            start: None,
            granule: NO_GRANULE,
        }
    }

    fn page(&mut self, page: &Page) -> Result<()> {
        if page.sequence != self.next_sequence {
            return Err(malformed(
                "an Ogg page is missing or repeated (the sequence numbers jump)",
            ));
        }
        self.next_sequence = page.sequence.wrapping_add(1);
        // libogg drops the start of a page marked as carrying on a packet
        // when there's nothing to carry on, and FFmpeg drops a half-finished
        // packet when the next page doesn't carry it on.
        if (page.flags & CONTINUED != 0) != self.current.is_some() {
            return Err(malformed(
                "an Ogg page's continued flag doesn't match the packet before it",
            ));
        }
        let mut audio = false;
        for (segment, last) in page.segments() {
            audio |= self.feed(segment, last)?;
        }
        if audio {
            if page.granule != NO_GRANULE {
                self.check_granule(page.granule, page.flags & EOS != 0)?;
            }
            // Players trim the end against the last page that finishes some
            // audio, so that's the one that counts, even if it says -1.
            self.granule = page.granule;
        } else if page.granule != NO_GRANULE && self.samples > 0 {
            // A page that finishes no audio should say -1 or repeat the last
            // granule. libvorbis and lewton ignore it, but symphonia trims
            // the end against it: against an empty end page, and against the
            // page before the last one to work out how much the last one
            // trims. So anything else gets played two ways.
            let end = if self.granule != NO_GRANULE {
                self.granule as i64 as i128
            } else {
                self.start.unwrap_or(0) + self.samples as i128
            };
            let granule = page.granule as i64 as i128;
            if page.flags & EOS != 0 {
                // Later is fine on the last page: nobody plays past the end.
                if granule < end {
                    return Err(malformed(
                        "an Ogg stream's last page says it ends before its last audio does",
                    ));
                }
            } else if granule != end {
                return Err(malformed(
                    "an Ogg page that finishes no audio has a granule that doesn't match the audio before it",
                ));
            }
        }
        Ok(())
    }

    /// Take the next segment. Returns whether it finished an audio packet.
    fn feed(&mut self, segment: &[u8], last: bool) -> Result<bool> {
        let role = match self.current {
            Some(role) => role,
            None => {
                self.current_len = 0;
                self.current_samples = 0;
                // A packet's first segment is all of it or its first 255
                // bytes, which is plenty to tell what it is.
                let role = self.begin(segment, last)?;
                self.current = Some(role);
                role
            }
        };
        self.current_len += segment.len() as u64;
        if !matches!(role, Role::Skip | Role::Nothing) {
            if let Some(d) = &mut self.digest {
                d.update(&[segment.len() as u8]);
                d.update(segment);
            }
        }
        if let (Role::VorbisSetup, Kind::Vorbis(v)) = (role, &mut self.kind) {
            if v.setup.len() + segment.len() > MAX_SETUP {
                return Err(malformed("Vorbis setup header is implausibly large"));
            }
            v.setup.extend_from_slice(segment);
        }
        if !last {
            return Ok(false);
        }
        self.current = None;
        self.packets += 1;
        self.finish(role)
    }

    /// Decide what to do with a packet from its first segment, checking it's
    /// what should come next.
    fn begin(&mut self, first: &[u8], whole: bool) -> Result<Role> {
        let n = self.packets;
        let role = match &mut self.kind {
            Kind::New => return self.identify(first, whole),
            Kind::NotAudio => Role::Skip,
            // Vorbis: identification, comments, setup, then audio.
            Kind::Vorbis(_) if n == 1 => {
                header(first, b"\x03vorbis", "Vorbis comment header", Role::Skip)?
            }
            Kind::Vorbis(_) if n == 2 => header(
                first,
                b"\x05vorbis",
                "Vorbis setup header",
                Role::VorbisSetup,
            )?,
            Kind::Vorbis(v) => {
                self.current_samples = v.duration(first)?;
                Role::Audio
            }
            // Opus: OpusHead, OpusTags, then audio.
            Kind::Opus if n == 1 => header(first, b"OpusTags", "OpusTags header", Role::Skip)?,
            Kind::Opus => {
                self.current_samples = opus_duration(first)?;
                Role::Audio
            }
            // FLAC: a metadata block per packet (tags, pictures, padding…)
            // up to the one marked last, then a frame per packet.
            Kind::Flac(f) if f.frames => {
                if first.is_empty() {
                    return Ok(Role::Nothing);
                }
                self.current_samples = flac_duration(first)?;
                Role::Audio
            }
            Kind::Flac(f) => {
                let &[kind, a, b, c, ..] = first else {
                    return Err(malformed("an Ogg FLAC metadata packet is too short"));
                };
                // STREAMINFO again, or 127 (which is what a frame's 0xFF
                // would read as).
                if matches!(kind & 0x7F, 0 | 127) {
                    return Err(malformed("an Ogg FLAC metadata packet is broken"));
                }
                f.block_len = 4 + u32::from_be_bytes([0, a, b, c]) as u64;
                f.frames = kind & 0x80 != 0;
                Role::Skip
            }
        };
        Ok(role)
    }

    /// Work out the codec from the first packet, and hash its header.
    fn identify(&mut self, first: &[u8], whole: bool) -> Result<Role> {
        let (kind, label, role) = match identify(first) {
            Ident::Audio(Codec::Vorbis) => {
                (Kind::Vorbis(Vorbis::new(first)?), "vorbis", Role::Header)
            }
            // OpusHead carries the pre-skip (gapless start) and the output
            // gain. Both change what comes out of a decoder, so the whole
            // header counts. ReplayGain/R128 *tags* live in OpusTags, which
            // is skipped.
            Ident::Audio(Codec::Opus) => (Kind::Opus, "opus", Role::Header),
            // Only the STREAMINFO fields that change how frames decode count
            // (flac.rs says why), so the packet itself isn't hashed.
            Ident::Audio(Codec::Flac) => (Kind::Flac(Flac::new(first, whole)?), "flac", Role::Skip),
            Ident::NotAudio => {
                self.kind = Kind::NotAudio;
                return Ok(Role::Skip);
            }
            Ident::Unsupported(what) => return Err(Error::Unsupported(what.into())),
        };
        let mut digest = self.algorithm.map(Digest::new);
        if let Some(d) = &mut digest {
            d.update(label.as_bytes());
            d.update(&[0]);
            if let Kind::Flac(f) = &kind {
                d.section(&flac::canonical_streaminfo(&f.streaminfo)?);
            }
        }
        self.kind = kind;
        self.digest = digest;
        Ok(role)
    }

    /// A packet's finished. Returns whether it was audio.
    fn finish(&mut self, role: Role) -> Result<bool> {
        match (role, &mut self.kind) {
            (Role::Audio, _) => {
                self.samples += self.current_samples;
                return Ok(true);
            }
            (Role::VorbisSetup, Kind::Vorbis(v)) => {
                v.modes = vorbis_modes(&v.setup)?;
                v.setup = Vec::new();
            }
            (Role::Skip, Kind::Flac(f)) if self.packets > 1 && self.current_len != f.block_len => {
                return Err(malformed(
                    "an Ogg FLAC metadata packet isn't exactly one metadata block",
                ));
            }
            _ => {}
        }
        Ok(false)
    }

    /// Check a granule position on a page that finished some audio.
    fn check_granule(&mut self, granule: u64, eos: bool) -> Result<()> {
        // libogg treats granules as signed.
        let at = granule as i64 as i128;
        let samples = self.samples as i128;
        match self.start {
            None => {
                let mut start = at - samples;
                if start < 0 && eos {
                    // All the audio's on the last page. The spec says a
                    // short granule there cuts the end, not the start.
                    start = 0;
                }
                if start < 0 && matches!(self.kind, Kind::Opus) {
                    // RFC 7845 only allows that on the last page, and
                    // libopusfile turns the stream down.
                    return Err(malformed(
                        "an Ogg Opus stream starts before its first sample",
                    ));
                }
                self.start = Some(start);
            }
            // Only the last page may cut the audio short (or claim there's
            // more of it than there is, which players ignore).
            Some(start) if !eos && at != start + samples => {
                return Err(malformed("Ogg granule positions don't add up"));
            }
            Some(_) => {}
        }
        Ok(())
    }

    fn codec(&self) -> Option<Codec> {
        match self.kind {
            Kind::Vorbis(_) => Some(Codec::Vorbis),
            Kind::Opus => Some(Codec::Opus),
            Kind::Flac(_) => Some(Codec::Flac),
            Kind::New | Kind::NotAudio => None,
        }
    }

    /// What the stream adds to the hash: its digest, then where the audio
    /// ends and starts. `None` if it isn't audio.
    fn into_record(self) -> Option<Vec<u8>> {
        self.codec()?;
        let mut record = self.digest?.finalize();
        record.extend(self.granule.to_le_bytes());
        match self.start {
            Some(start) => {
                record.push(1);
                record.extend(start.to_le_bytes());
            }
            None => record.push(0),
        }
        Some(record)
    }
}

/// Walk every page from `start`, checking them as it goes. Returns the
/// streams and where the pages stop.
fn walk<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    algorithm: Option<Algorithm>,
) -> Result<(Vec<Stream>, u64)> {
    // Some taggers put ID3v2 on the front or ID3v1 and APE on the end.
    // Neither's allowed to hide a page.
    if start > 0 {
        no_hidden_pages(src, 0, start)?;
    }
    let file_end = src.len();
    let tags_at = tags::trailing_tags_start(src, start, file_end)?;

    let mut streams: Vec<Stream> = Vec::new();
    let mut active: HashMap<u32, usize> = HashMap::new();
    // Whether this link of the chain is past its BOS pages.
    let mut in_data = false;
    let mut pos = start;
    loop {
        let (page, next) = match parse_page(src, pos, tags_at)? {
            Parsed::Page(page, next) => (page, next),
            // Some tools pad files out to a size with zeros. Players stop at
            // the last page, and zeros can't hide one.
            Parsed::Bad(_) if pos > start && all_zeros(src, pos, tags_at)? => break,
            Parsed::Bad(why) => return Err(Error::Malformed(why)),
            // The end of the pages, or a last page cut short by the end of
            // the file, which can't be decoded anyway.
            Parsed::Short if pos == tags_at || tags_at == file_end => break,
            Parsed::Short => {
                return Err(malformed(
                    "there's something that isn't an Ogg page between the audio and the tags",
                ));
            }
        };
        if page.version != 0 {
            return Err(malformed(format!("unknown Ogg version {}", page.version)));
        }
        let index = if page.flags & BOS != 0 {
            if active.contains_key(&page.serial) {
                return Err(malformed(
                    "an Ogg stream starts while another with its serial number is still going",
                ));
            }
            if in_data {
                // A new link. Whatever's left of the last one is over, EOS
                // flag or not, which is how players read it.
                active.clear();
                in_data = false;
            }
            if streams.len() >= MAX_STREAMS {
                return Err(malformed("too many Ogg streams"));
            }
            streams.push(Stream::new(page.serial, pos, page.sequence, algorithm));
            active.insert(page.serial, streams.len() - 1);
            streams.len() - 1
        } else {
            in_data = true;
            // FFmpeg takes a page like this for a new stream, so it can't
            // just be passed over.
            *active.get(&page.serial).ok_or_else(|| {
                malformed("an Ogg page belongs to a stream that hasn't started or has ended")
            })?
        };
        streams[index].page(&page)?;
        if page.flags & EOS != 0 {
            active.remove(&page.serial);
            if active.is_empty() {
                in_data = false;
            }
        }
        pos = next;
    }
    // The tags, or a last page cut short by the end of the file. A page
    // header that claims more than there is could be covering whole pages.
    if pos < file_end {
        no_hidden_pages(src, pos, file_end)?;
    }
    Ok((streams, pos))
}

pub(crate) fn stream<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    d: &mut Digest,
    algorithm: Algorithm,
) -> Result<()> {
    let (streams, _) = walk(src, start, Some(algorithm))?;
    let mut hashed = 0;
    for s in streams {
        if let Some(record) = s.into_record() {
            d.section(&record);
            hashed += 1;
        }
    }
    if hashed == 0 {
        return Err(Error::NoAudio);
    }
    Ok(())
}

/// Collects the packets of one logical stream, for decoding.
struct Packets {
    serial: u32,
    pos: u64,
    end: u64,
    started: bool,
    partial: Vec<u8>,
    ready: VecDeque<Vec<u8>>,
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
            let (page, next) = match parse_page(src, self.pos, self.end)? {
                Parsed::Page(page, next) => (page, next),
                Parsed::Bad(why) => return Err(Error::Malformed(why)),
                Parsed::Short => {
                    self.done = true;
                    continue;
                }
            };
            self.pos = next;
            if page.serial != self.serial {
                continue;
            }
            if page.flags & BOS != 0 {
                if self.started {
                    // A later link that reuses the serial number.
                    self.done = true;
                    continue;
                }
                self.started = true;
            }
            for (segment, last) in page.segments() {
                self.partial.extend_from_slice(segment);
                if self.partial.len() > MAX_PACKET {
                    return Err(malformed("Ogg packet is implausibly large"));
                }
                if last {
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
    // Check the whole file first, the same as stream mode does, then go
    // back and decode.
    let (streams, end) = walk(src, start, None)?;
    let mut found = None;
    let mut count = 0;
    for s in &streams {
        match &s.kind {
            Kind::Vorbis(_) => return Err(Error::Lossy("Vorbis")),
            Kind::Opus => return Err(Error::Lossy("Opus")),
            Kind::Flac(f) => {
                found = Some((s, f));
                count += 1;
            }
            Kind::New | Kind::NotAudio => {}
        }
    }
    let Some((s, f)) = found else {
        return Err(Error::NoAudio);
    };
    if count > 1 {
        // More than one thing to decode, and no single answer for the hash.
        return Err(Error::Unsupported(
            "decoded hashing of Ogg files with more than one audio stream".into(),
        ));
    }
    let mut packets = Packets {
        serial: s.serial,
        pos: s.at,
        end,
        started: false,
        partial: Vec::new(),
        ready: VecDeque::new(),
        done: false,
    };
    flac::decode_frames(
        &f.streaminfo,
        || loop {
            match packets.next(src)? {
                Some(p) if p.first() == Some(&0xFF) => return Ok(Some(p)),
                Some(_) => continue, // the header packet or a metadata block
                None => return Ok(None),
            }
        },
        out,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_bit_at_a_time_version() {
        fn slow(data: &[u8]) -> u32 {
            let mut crc = 0u32;
            for &b in data {
                crc ^= (b as u32) << 24;
                for _ in 0..8 {
                    crc = if crc & 0x8000_0000 != 0 {
                        (crc << 1) ^ 0x04C1_1DB7
                    } else {
                        crc << 1
                    };
                }
            }
            crc
        }
        let data: Vec<u8> = (0..1000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        for len in [0, 1, 7, 8, 9, 16, 27, 255, 1000] {
            assert_eq!(crc32(0, &data[..len]), slow(&data[..len]), "{len} bytes");
        }
        assert_eq!(crc32(crc32(0, &data[..13]), &data[13..]), slow(&data));
        assert_eq!(crc32(0, b"123456789"), 0x89A1_897F);
    }

    #[test]
    fn vorbis_modes_come_out_of_a_hand_packed_setup_header() {
        // Mode count less one (6 bits), then two modes of 41 bits (block
        // flag, window type, transform type, mapping), then the framing bit,
        // all packed from the low bit.
        let mut setup = b"\x05vorbis\xFF".to_vec();
        setup.extend([0x01, 0, 0, 0, 0, 0x80, 0, 0, 0, 0, 0, 0x01]);
        assert_eq!(vorbis_modes(&setup).unwrap(), [false, true]);
        assert!(vorbis_modes(b"\x05vorbis\0\0\0\0\0\0\0\0\0\0\0\0\0\0").is_err());
    }
}
