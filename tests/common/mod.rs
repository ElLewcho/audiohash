//! Builders for test files. Nothing here is a real encoder: the files are built
//! byte by byte so the tests need no external tools and every field is known.
#![allow(dead_code)]

pub struct Pcm {
    pub channels: u16,
    pub rate: u32,
    pub bits: u16,
    /// Interleaved, right-justified signed samples.
    pub samples: Vec<i32>,
}

/// Deterministic pseudo-random audio that uses the full range of `bits`.
pub fn pcm(channels: u16, rate: u32, bits: u16, frames: usize, seed: u64) -> Pcm {
    let mut x = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let samples = (0..frames * channels as usize)
        .map(|_| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((x >> 32) as i32) >> (32 - bits)
        })
        .collect();
    Pcm {
        channels,
        rate,
        bits,
        samples,
    }
}

pub fn pseudo_random_bytes(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

pub fn chunk_le(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = id.to_vec();
    v.extend((body.len() as u32).to_le_bytes());
    v.extend(body);
    if body.len() % 2 == 1 {
        v.push(0);
    }
    v
}

pub fn chunk_be(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = id.to_vec();
    v.extend((body.len() as u32).to_be_bytes());
    v.extend(body);
    if body.len() % 2 == 1 {
        v.push(0);
    }
    v
}

#[derive(Default)]
pub struct WavOpts<'a> {
    /// Bytes per sample in the file (may be more than `bits` needs); 0 = smallest that fits.
    pub container: u16,
    pub extensible: bool,
    /// The extensible header's channel mask (0 = none given).
    pub mask: u32,
    pub before: &'a [(&'a [u8; 4], &'a [u8])],
    pub after: &'a [(&'a [u8; 4], &'a [u8])],
}

pub fn wav(p: &Pcm, o: WavOpts) -> Vec<u8> {
    let container = if o.container == 0 {
        p.bits.div_ceil(8)
    } else {
        o.container
    };
    let block = container * p.channels;
    let mut fmt = Vec::new();
    fmt.extend((if o.extensible { 0xFFFEu16 } else { 1 }).to_le_bytes());
    fmt.extend(p.channels.to_le_bytes());
    fmt.extend(p.rate.to_le_bytes());
    fmt.extend((p.rate * block as u32).to_le_bytes());
    fmt.extend(block.to_le_bytes());
    if o.extensible {
        fmt.extend((container * 8).to_le_bytes());
        fmt.extend(22u16.to_le_bytes());
        fmt.extend(p.bits.to_le_bytes());
        fmt.extend(o.mask.to_le_bytes());
        fmt.extend([
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38,
            0x9B, 0x71,
        ]);
    } else {
        fmt.extend(p.bits.to_le_bytes());
    }

    let shift = container as u32 * 8 - p.bits as u32;
    let mut data = Vec::new();
    for &s in &p.samples {
        if container == 1 {
            data.push(((s << shift) + 128) as u8);
        } else {
            data.extend(&((s << shift) as u32).to_le_bytes()[..container as usize]);
        }
    }

    let mut body = b"WAVE".to_vec();
    for (id, b) in o.before {
        body.extend(chunk_le(id, b));
    }
    body.extend(chunk_le(b"fmt ", &fmt));
    body.extend(chunk_le(b"data", &data));
    for (id, b) in o.after {
        body.extend(chunk_le(id, b));
    }
    chunk_le(b"RIFF", &body)
}

fn extended(rate: u32) -> [u8; 10] {
    let exp = 31 - rate.leading_zeros();
    let mantissa = (rate as u64) << (63 - exp);
    let mut b = [0u8; 10];
    b[0..2].copy_from_slice(&((exp + 16383) as u16).to_be_bytes());
    b[2..10].copy_from_slice(&mantissa.to_be_bytes());
    b
}

/// `sowt` writes AIFF-C with little-endian samples; otherwise plain AIFF.
pub fn aiff(p: &Pcm, sowt: bool, extra: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let width = p.bits.div_ceil(8) as usize;
    let frames = p.samples.len() / p.channels as usize;
    let mut comm = Vec::new();
    comm.extend(p.channels.to_be_bytes());
    comm.extend((frames as u32).to_be_bytes());
    comm.extend(p.bits.to_be_bytes());
    comm.extend(extended(p.rate));
    if sowt {
        comm.extend(b"sowt");
        comm.extend([0, 0]); // empty pascal string, padded
    }

    let shift = width as u32 * 8 - p.bits as u32;
    let mut ssnd = vec![0u8; 8];
    for &s in &p.samples {
        let v = ((s << shift) as u32).to_be_bytes();
        let mut bytes = v[4 - width..].to_vec();
        if sowt {
            bytes.reverse();
        }
        ssnd.extend(bytes);
    }

    let mut body = if sowt {
        b"AIFC".to_vec()
    } else {
        b"AIFF".to_vec()
    };
    for (id, b) in extra {
        body.extend(chunk_be(id, b));
    }
    body.extend(chunk_be(b"COMM", &comm));
    body.extend(chunk_be(b"SSND", &ssnd));
    chunk_be(b"FORM", &body)
}

struct Bits {
    out: Vec<u8>,
    acc: u8,
    n: u32,
}

impl Bits {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            acc: 0,
            n: 0,
        }
    }
    fn put(&mut self, v: u64, bits: u32) {
        for i in (0..bits).rev() {
            self.acc = (self.acc << 1) | ((v >> i) & 1) as u8;
            self.n += 1;
            if self.n == 8 {
                self.out.push(self.acc);
                self.acc = 0;
                self.n = 0;
            }
        }
    }
    fn finish(mut self) -> Vec<u8> {
        while self.n != 0 {
            self.put(0, 1);
        }
        self.out
    }
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[derive(Default)]
pub struct FlacOpts<'a> {
    /// Extra metadata blocks as (type, body): 1 padding, 4 vorbis comment, 6 picture.
    pub blocks: &'a [(u8, Vec<u8>)],
    pub id3v2_prefix: bool,
    pub id3v1_suffix: bool,
    /// Fill in STREAMINFO's MD5 field (the builders leave it blank).
    pub md5: Option<[u8; 16]>,
}

/// FLAC frame numbers use UTF-8's byte layout.
fn utf8_number(n: u32) -> Vec<u8> {
    match n {
        0..0x80 => vec![n as u8],
        0x80..0x800 => vec![0xC0 | (n >> 6) as u8, 0x80 | (n & 0x3F) as u8],
        0x800..0x1_0000 => vec![
            0xE0 | (n >> 12) as u8,
            0x80 | (n >> 6 & 0x3F) as u8,
            0x80 | (n & 0x3F) as u8,
        ],
        _ => vec![
            0xF0 | (n >> 18) as u8,
            0x80 | (n >> 12 & 0x3F) as u8,
            0x80 | (n >> 6 & 0x3F) as u8,
            0x80 | (n & 0x3F) as u8,
        ],
    }
}

/// STREAMINFO body (34 bytes) and the frames of a FLAC stream with every
/// subframe stored VERBATIM: valid, just not compressed.
pub fn flac_parts(p: &Pcm) -> (Vec<u8>, Vec<Vec<u8>>) {
    const BLOCK: usize = 64;
    let ch = p.channels as usize;
    let frames = p.samples.len() / ch;
    let bits = p.bits as u32;

    let mut si = Bits::new();
    si.put(BLOCK as u64, 16);
    si.put(BLOCK as u64, 16);
    si.put(0, 24);
    si.put(0, 24);
    si.put(p.rate as u64, 20);
    si.put(ch as u64 - 1, 3);
    si.put(bits as u64 - 1, 5);
    si.put(frames as u64, 36);
    let mut streaminfo = si.finish();
    streaminfo.extend([0u8; 16]); // MD5 unknown

    let size_code: u8 = match bits {
        8 => 0b001,
        12 => 0b010,
        16 => 0b100,
        20 => 0b101,
        24 => 0b110,
        _ => panic!("no FLAC sample size code for {bits} bits"),
    };
    let rate_code: u8 = match p.rate {
        44100 => 0b1001,
        48000 => 0b1010,
        _ => panic!("no FLAC rate code for {}", p.rate),
    };

    let mut out = Vec::new();
    for (n, start) in (0..frames).step_by(BLOCK).enumerate() {
        let len = BLOCK.min(frames - start);
        let mut frame = vec![
            0xFF,
            0xF8,
            (0b0110 << 4) | rate_code, // block size: 8-bit (size - 1) follows
            ((ch as u8 - 1) << 4) | (size_code << 1),
        ];
        frame.extend(utf8_number(n as u32));
        frame.push((len - 1) as u8);
        frame.push(crc8(&frame));
        let mut sub = Bits::new();
        for c in 0..ch {
            sub.put(0, 1);
            sub.put(1, 6); // VERBATIM
            sub.put(0, 1);
            for i in start..start + len {
                let s = p.samples[i * ch + c] as i64 as u64;
                sub.put(s & ((1u64 << bits) - 1), bits);
            }
        }
        frame.extend(sub.finish());
        let crc = crc16(&frame);
        frame.extend(crc.to_be_bytes());
        out.push(frame);
    }
    (streaminfo, out)
}

/// A native FLAC file.
pub fn flac(p: &Pcm, o: FlacOpts) -> Vec<u8> {
    let (mut streaminfo, frames) = flac_parts(p);
    if let Some(md5) = o.md5 {
        streaminfo[18..34].copy_from_slice(&md5);
    }
    let mut out = Vec::new();
    if o.id3v2_prefix {
        out.extend(id3v2("FLAC with an ID3v2 tag in front"));
    }
    out.extend(b"fLaC");
    let mut blocks = vec![(0u8, streaminfo)];
    blocks.extend(o.blocks.iter().cloned());
    for (i, (kind, body)) in blocks.iter().enumerate() {
        let last = if i == blocks.len() - 1 { 0x80 } else { 0 };
        out.push(last | kind);
        out.extend(&(body.len() as u32).to_be_bytes()[1..]);
        out.extend(body);
    }
    for f in frames {
        out.extend(f);
    }
    if o.id3v1_suffix {
        out.extend(id3v1("tagged after the audio"));
    }
    out
}

pub fn vorbis_comment(title: &str) -> Vec<u8> {
    let mut v = Vec::new();
    let vendor = b"audiohash tests";
    v.extend((vendor.len() as u32).to_le_bytes());
    v.extend(vendor);
    let c = format!("TITLE={title}");
    v.extend(1u32.to_le_bytes());
    v.extend((c.len() as u32).to_le_bytes());
    v.extend(c.as_bytes());
    v
}

pub fn id3v2(title: &str) -> Vec<u8> {
    let mut frame = b"TIT2".to_vec();
    frame.extend(((title.len() + 1) as u32).to_be_bytes());
    frame.extend([0, 0, 0]); // flags, then ISO-8859-1 encoding byte
    frame.extend(title.as_bytes());
    frame.extend([0u8; 64]); // padding, as real taggers leave
    let size = frame.len() as u32;
    let mut v = b"ID3\x03\x00\x00".to_vec();
    v.extend([
        (size >> 21) as u8 & 0x7F,
        (size >> 14) as u8 & 0x7F,
        (size >> 7) as u8 & 0x7F,
        size as u8 & 0x7F,
    ]);
    v.extend(frame);
    v
}

pub fn id3v1(title: &str) -> Vec<u8> {
    let mut v = b"TAG".to_vec();
    let mut t = title.as_bytes().to_vec();
    t.resize(125, 0);
    v.extend(t);
    v
}

pub fn apev2(key: &str, value: &str) -> Vec<u8> {
    apev2_bytes(key, value.as_bytes())
}

/// An APEv2 tag (footer only) with one item. Values can be binary, like
/// cover art.
pub fn apev2_bytes(key: &str, value: &[u8]) -> Vec<u8> {
    let mut item = (value.len() as u32).to_le_bytes().to_vec();
    item.extend(0u32.to_le_bytes());
    item.extend(key.as_bytes());
    item.push(0);
    item.extend(value);
    let mut v = item.clone();
    v.extend(b"APETAGEX");
    v.extend(2000u32.to_le_bytes());
    v.extend(((item.len() + 32) as u32).to_le_bytes());
    v.extend(1u32.to_le_bytes());
    v.extend(0u32.to_le_bytes()); // footer only, no header
    v.extend([0u8; 8]);
    v
}

/// MPEG-1 Layer III, 128 kbps, 44.1 kHz, stereo, no padding: 417 bytes a frame.
const MP3_HEADER: [u8; 4] = [0xFF, 0xFB, 0x90, 0x00];
pub const MP3_FRAME: usize = 417;

pub fn mp3_frames(n: usize, seed: u64) -> Vec<u8> {
    let mut v = Vec::new();
    for i in 0..n {
        v.extend(MP3_HEADER);
        // Keep 0xFF out of the payload so no false frame sync appears in it.
        v.extend(
            pseudo_random_bytes(MP3_FRAME - 4, seed + i as u64)
                .iter()
                .map(|b| b & 0x7F),
        );
    }
    v
}

pub struct LameOpts {
    pub frames: u32,
    pub delay: u16,
    pub padding: u16,
    /// Goes in the radio gain field.
    pub replaygain: u16,
    pub encoder: [u8; 9],
    /// A seek table, which makes the Xing header 100 bytes longer.
    pub toc: Option<[u8; 100]>,
    /// Xing flag bits above the four that mean anything.
    pub extra_flags: u32,
}

impl Default for LameOpts {
    fn default() -> Self {
        Self {
            frames: 20,
            delay: 576,
            padding: 1000,
            replaygain: 0,
            encoder: *b"LAME3.100",
            toc: None,
            extra_flags: 0,
        }
    }
}

/// CRC-16/ARC, the one LAME uses for its tag.
fn crc16_arc(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// A Xing "Info" frame with a LAME tag, including LAME's tag CRC.
pub fn lame_frame(o: &LameOpts) -> Vec<u8> {
    let mut f = MP3_HEADER.to_vec();
    f.extend([0u8; 32]); // side info
    f.extend(b"Info");
    let flags: u32 = if o.toc.is_some() { 7 } else { 3 } | o.extra_flags;
    f.extend(flags.to_be_bytes()); // frame count, byte count, maybe TOC
    f.extend(o.frames.to_be_bytes());
    f.extend(((o.frames as usize * MP3_FRAME) as u32).to_be_bytes());
    if let Some(toc) = o.toc {
        f.extend(toc);
    }
    f.extend(o.encoder);
    f.extend([0x00, 0x00]); // revision/VBR method, lowpass
    f.extend([0u8; 4]); // peak
    f.extend(o.replaygain.to_be_bytes()); // radio gain
    f.extend([0u8; 2]); // audiophile gain
    f.extend([0x00, 0x00]); // encoding flags, ABR bitrate
    f.extend([
        (o.delay >> 4) as u8,
        ((o.delay & 0x0F) << 4) as u8 | (o.padding >> 8) as u8,
        o.padding as u8,
    ]);
    f.extend([0u8; 4]); // misc, mp3gain, preset
    f.extend(((o.frames as usize * MP3_FRAME) as u32).to_be_bytes());
    f.extend([0u8; 2]); // music CRC
    let crc = crc16_arc(&f);
    f.extend(crc.to_be_bytes());
    f.resize(MP3_FRAME, 0);
    f
}

/// A LAME "Info" frame. `replaygain` goes in the radio gain field.
pub fn lame_info_frame(frames: u32, delay: u16, padding: u16, replaygain: u16) -> Vec<u8> {
    lame_frame(&LameOpts {
        frames,
        delay,
        padding,
        replaygain,
        ..Default::default()
    })
}

/// An ID3v2.3 tag built from `(frame id, payload)` pairs, with padding.
pub fn id3v2_frames(frames: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, payload) in frames {
        body.extend(*id);
        body.extend((payload.len() as u32).to_be_bytes());
        body.extend([0, 0]);
        body.extend(payload);
    }
    body.extend([0u8; 128]);
    let size = body.len() as u32;
    let mut v = b"ID3\x03\x00\x00".to_vec();
    v.extend([
        (size >> 21) as u8 & 0x7F,
        (size >> 14) as u8 & 0x7F,
        (size >> 7) as u8 & 0x7F,
        size as u8 & 0x7F,
    ]);
    v.extend(body);
    v
}

/// A text frame payload (ISO-8859-1).
pub fn id3_text(text: &str) -> Vec<u8> {
    let mut v = vec![0];
    v.extend(text.as_bytes());
    v
}

/// A TXXX payload, as ReplayGain scanners write.
pub fn id3_txxx(key: &str, value: &str) -> Vec<u8> {
    let mut v = vec![0];
    v.extend(key.as_bytes());
    v.push(0);
    v.extend(value.as_bytes());
    v
}

/// An APIC (cover art) payload.
pub fn id3_apic(image: &[u8]) -> Vec<u8> {
    let mut v = vec![0];
    v.extend(b"image/jpeg\0");
    v.push(3); // front cover
    v.push(0); // empty description
    v.extend(image);
    v
}

/// Apply gain the way mp3gain does: add `steps` to the 8-bit global_gain of
/// every granule and channel in every frame's side info. Frames are MPEG-1
/// stereo, `MP3_FRAME` long, starting at `from`.
pub fn mp3gain_apply(file: &mut [u8], from: usize, steps: u8) {
    let mut at = from;
    while at + MP3_FRAME <= file.len() {
        let side = at + 4;
        for gr in 0..2 {
            for ch in 0..2 {
                // main_data_begin 9 + private 3 + scfsi 8, then 59 bits per
                // granule/channel, of which global_gain is bits 21..29.
                let bit = 20 + (gr * 2 + ch) * 59 + 21;
                let mut v = 0u32;
                for i in 0..8 {
                    let b = bit + i;
                    v = v << 1 | (file[side + b / 8] >> (7 - b % 8) & 1) as u32;
                }
                let v = (v as u8).wrapping_add(steps);
                for i in 0..8 {
                    let b = bit + i;
                    let mask = 1 << (7 - b % 8);
                    if v >> (7 - i) & 1 == 1 {
                        file[side + b / 8] |= mask;
                    } else {
                        file[side + b / 8] &= !mask;
                    }
                }
            }
        }
        at += MP3_FRAME;
    }
}

/// MPEG-1 Layer II frames: 128 kbps, 44.1 kHz, 417 bytes each. The first one
/// has "Xing" where a Layer III info frame would, to check it's not taken
/// for one.
pub fn mp2_frames(n: usize, seed: u64) -> Vec<u8> {
    let mut v = Vec::new();
    for i in 0..n {
        v.extend([0xFF, 0xFD, 0x80, 0x00]);
        let mut payload: Vec<u8> = pseudo_random_bytes(MP3_FRAME - 4, seed + i as u64)
            .iter()
            .map(|b| b & 0x7F)
            .collect();
        if i == 0 {
            payload[32..36].copy_from_slice(b"Xing");
            payload[36..40].copy_from_slice(&3u32.to_be_bytes());
        }
        v.extend(payload);
    }
    v
}

// ---------------------------------------------------------------- floats

pub fn wav_f32(channels: u16, rate: u32, samples: &[f32]) -> Vec<u8> {
    let block = 4 * channels;
    let mut fmt = Vec::new();
    fmt.extend(3u16.to_le_bytes());
    fmt.extend(channels.to_le_bytes());
    fmt.extend(rate.to_le_bytes());
    fmt.extend((rate * block as u32).to_le_bytes());
    fmt.extend(block.to_le_bytes());
    fmt.extend(32u16.to_le_bytes());
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut body = b"WAVE".to_vec();
    body.extend(chunk_le(b"fmt ", &fmt));
    body.extend(chunk_le(b"data", &data));
    chunk_le(b"RIFF", &body)
}

pub fn aiff_f32(channels: u16, rate: u32, samples: &[f32], name: &str) -> Vec<u8> {
    let frames = samples.len() / channels as usize;
    let mut comm = Vec::new();
    comm.extend(channels.to_be_bytes());
    comm.extend((frames as u32).to_be_bytes());
    comm.extend(32u16.to_be_bytes());
    comm.extend(extended(rate));
    comm.extend(b"fl32");
    comm.push(name.len() as u8);
    comm.extend(name.as_bytes());
    if name.len() % 2 == 0 {
        comm.push(0); // pascal strings are padded to an even length
    }
    let mut ssnd = vec![0u8; 8];
    for s in samples {
        ssnd.extend(s.to_be_bytes());
    }
    let mut body = b"AIFC".to_vec();
    body.extend(chunk_be(b"COMM", &comm));
    body.extend(chunk_be(b"SSND", &ssnd));
    chunk_be(b"FORM", &body)
}

// ---------------------------------------------------------------- Ogg

fn ogg_crc(data: &[u8]) -> u32 {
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

#[derive(Clone)]
pub struct OggPage {
    pub flags: u8,
    pub granule: u64,
    pub serial: u32,
    pub lacing: Vec<u8>,
    pub body: Vec<u8>,
}

/// Paginate one logical stream. The first packet gets the BOS page to itself,
/// headers `1..=headers` end on a page boundary, then audio packets fill
/// pages of about `max_body` bytes. Each packet comes with the granule
/// position after it.
pub fn ogg_stream(
    serial: u32,
    packets: &[(Vec<u8>, u64)],
    headers: usize,
    max_body: usize,
) -> Vec<OggPage> {
    let mut pages = Vec::new();
    let mut page = OggPage {
        flags: 2,
        granule: u64::MAX,
        serial,
        lacing: vec![],
        body: vec![],
    };
    let mut continued = false;
    let flush =
        |page: &mut OggPage, pages: &mut Vec<OggPage>, mid_packet: bool, continued: &mut bool| {
            let mut done = std::mem::replace(
                page,
                OggPage {
                    flags: 0,
                    granule: u64::MAX,
                    serial,
                    lacing: vec![],
                    body: vec![],
                },
            );
            if *continued {
                done.flags |= 1;
            }
            *continued = mid_packet;
            pages.push(done);
        };
    for (i, (p, granule)) in packets.iter().enumerate() {
        let full = p.len() / 255;
        for j in 0..full {
            page.lacing.push(255);
            page.body.extend(&p[j * 255..(j + 1) * 255]);
            if page.lacing.len() == 255 || page.body.len() >= max_body {
                flush(&mut page, &mut pages, true, &mut continued);
            }
        }
        page.lacing.push((p.len() % 255) as u8);
        page.body.extend(&p[full * 255..]);
        page.granule = *granule;
        if i == 0 || i == headers || page.lacing.len() == 255 || page.body.len() >= max_body {
            flush(&mut page, &mut pages, false, &mut continued);
        }
    }
    if !page.lacing.is_empty() {
        flush(&mut page, &mut pages, false, &mut continued);
    }
    pages.last_mut().unwrap().flags |= 4;
    pages
}

pub fn ogg_bytes(pages: &[OggPage]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut seq = std::collections::HashMap::<u32, u32>::new();
    for p in pages {
        let s = seq.entry(p.serial).or_insert(0);
        let mut b = b"OggS\0".to_vec();
        b.push(p.flags);
        b.extend(p.granule.to_le_bytes());
        b.extend(p.serial.to_le_bytes());
        b.extend(s.to_le_bytes());
        b.extend([0u8; 4]);
        b.push(p.lacing.len() as u8);
        b.extend(&p.lacing);
        b.extend(&p.body);
        let crc = ogg_crc(&b);
        b[22..26].copy_from_slice(&crc.to_le_bytes());
        *s += 1;
        out.extend(b);
    }
    out
}

/// Interleave streams: every BOS page first, then the rest round-robin.
pub fn ogg_mux(streams: Vec<Vec<OggPage>>) -> Vec<OggPage> {
    let mut iters: Vec<_> = streams.into_iter().map(|s| s.into_iter()).collect();
    let mut out: Vec<OggPage> = iters.iter_mut().filter_map(|i| i.next()).collect();
    loop {
        let mut any = false;
        for it in iters.iter_mut() {
            if let Some(p) = it.next() {
                out.push(p);
                any = true;
            }
        }
        if !any {
            return out;
        }
    }
}

/// Fake Vorbis: real header signatures, random audio packets.
pub fn vorbis_packets(audio: usize, seed: u64, comment: &str) -> Vec<(Vec<u8>, u64)> {
    let mut ident = b"\x01vorbis".to_vec();
    ident.extend(0u32.to_le_bytes());
    ident.push(2);
    ident.extend(44100u32.to_le_bytes());
    ident.extend([0u8; 12]);
    ident.push(0xB8);
    ident.push(1);
    let mut comments = b"\x03vorbis".to_vec();
    comments.extend(vorbis_comment(comment));
    comments.push(1);
    let mut setup = b"\x05vorbis".to_vec();
    setup.extend(pseudo_random_bytes(700, seed ^ 0x5E7));
    let mut v = vec![(ident, 0), (comments, 0), (setup, 0)];
    for i in 0..audio {
        let len = 100 + (i * 37) % 400;
        v.push((
            pseudo_random_bytes(len, seed + i as u64),
            (i as u64 + 1) * 1024,
        ));
    }
    v
}

pub fn opus_head(preskip: u16, gain: i16) -> Vec<u8> {
    let mut h = b"OpusHead".to_vec();
    h.push(1);
    h.push(2);
    h.extend(preskip.to_le_bytes());
    h.extend(48000u32.to_le_bytes());
    h.extend(gain.to_le_bytes());
    h.push(0);
    h
}

pub fn opus_tags(comments: &[&str]) -> Vec<u8> {
    let mut t = b"OpusTags".to_vec();
    let vendor = b"audiohash tests";
    t.extend((vendor.len() as u32).to_le_bytes());
    t.extend(vendor);
    t.extend((comments.len() as u32).to_le_bytes());
    for c in comments {
        t.extend((c.len() as u32).to_le_bytes());
        t.extend(c.as_bytes());
    }
    t
}

/// Fake Opus: real headers, random audio packets of 20 ms each.
pub fn opus_packets(
    audio: usize,
    seed: u64,
    head: Vec<u8>,
    tags: Vec<u8>,
    end_trim: u64,
) -> Vec<(Vec<u8>, u64)> {
    let mut v = vec![(head, 0), (tags, 0)];
    for i in 0..audio {
        let mut g = (i as u64 + 1) * 960;
        if i + 1 == audio {
            g -= end_trim;
        }
        v.push((pseudo_random_bytes(60 + (i * 13) % 200, seed + i as u64), g));
    }
    v
}

/// Ogg FLAC: the mapping header, a VORBIS_COMMENT block, then the frames.
pub fn ogg_flac_packets(p: &Pcm, comment: &str) -> Vec<(Vec<u8>, u64)> {
    let (streaminfo, frames) = flac_parts(p);
    let mut first = b"\x7FFLAC\x01\x00".to_vec();
    first.extend(1u16.to_be_bytes());
    first.extend(b"fLaC");
    first.push(0); // STREAMINFO, not the last block
    first.extend(&34u32.to_be_bytes()[1..]);
    first.extend(streaminfo);
    let vc = vorbis_comment(comment);
    let mut block = vec![0x84];
    block.extend(&(vc.len() as u32).to_be_bytes()[1..]);
    block.extend(vc);
    let mut v = vec![(first, 0), (block, 0)];
    let mut done = 0u64;
    for f in frames {
        done += 64;
        v.push((f, done));
    }
    v
}

// ---------------------------------------------------------------- MP4

pub fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend(kind);
    v.extend(body);
    v
}

fn full(kind: &[u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
    let mut b = vec![version, 0, 0, 0];
    b.extend(body);
    bx(kind, &b)
}

/// An MPEG-4 descriptor, with the length written in `len_bytes` bytes (1 is
/// what most muxers write, 4 is what FFmpeg writes).
pub fn descriptor(tag: u8, body: &[u8], len_bytes: usize) -> Vec<u8> {
    let mut v = vec![tag];
    let len = body.len();
    for i in (0..len_bytes).rev() {
        let mut b = ((len >> (7 * i)) & 0x7F) as u8;
        if i != 0 {
            b |= 0x80;
        }
        v.push(b);
    }
    v.extend(body);
    v
}

/// An AAC `esds` box around `asc` (AudioSpecificConfig).
pub fn esds(asc: &[u8], avg_bitrate: u32, len_bytes: usize) -> Vec<u8> {
    let mut dc = vec![0x40, 0x15, 0, 0x18, 0]; // AAC, audio stream, buffer size
    dc.extend((avg_bitrate + 5000).to_be_bytes());
    dc.extend(avg_bitrate.to_be_bytes());
    dc.extend(descriptor(5, asc, len_bytes));
    let mut es = vec![0, 1, 0]; // ES_ID, flags
    es.extend(descriptor(4, &dc, len_bytes));
    es.extend(descriptor(6, &[2], len_bytes));
    full(b"esds", 0, &descriptor(3, &es, len_bytes))
}

/// A sound sample entry: QuickTime/ISO version 0 fields, then `children`.
pub fn sample_entry(
    kind: &[u8; 4],
    channels: u16,
    bits: u16,
    rate: u32,
    vendor: &[u8; 4],
    children: &[u8],
) -> Vec<u8> {
    let mut b = vec![0u8; 6];
    b.extend(1u16.to_be_bytes()); // data reference index
    b.extend([0u8; 4]); // version, revision
    b.extend(vendor);
    b.extend(channels.to_be_bytes());
    b.extend(bits.to_be_bytes());
    b.extend([0u8; 4]); // compression id, packet size
    b.extend((rate << 16).to_be_bytes());
    b.extend(children);
    bx(kind, &b)
}

pub fn alac_cookie(p: &Pcm, frame_len: u32) -> Vec<u8> {
    let mut c = frame_len.to_be_bytes().to_vec();
    c.extend([0, p.bits as u8, 40, 10, 14, p.channels as u8]);
    c.extend(255u16.to_be_bytes());
    c.extend(12345u32.to_be_bytes()); // max frame bytes
    c.extend(987654u32.to_be_bytes()); // average bitrate
    c.extend(p.rate.to_be_bytes());
    c
}

/// ALAC packets stored uncompressed ("escape" elements): valid, just big.
pub fn alac_packets(p: &Pcm, frame_len: usize) -> Vec<Vec<u8>> {
    let ch = p.channels as usize;
    assert!(ch <= 2);
    let frames = p.samples.len() / ch;
    let bits = p.bits as u32;
    let mut out = Vec::new();
    for start in (0..frames).step_by(frame_len) {
        let n = frame_len.min(frames - start);
        let mut b = Bits::new();
        b.put(if ch == 2 { 1 } else { 0 }, 3); // CPE or SCE
        b.put(0, 4);
        b.put(0, 12);
        b.put((n < frame_len) as u64, 1); // partial frame
        b.put(0, 2);
        b.put(1, 1); // uncompressed
        if n < frame_len {
            b.put(n as u64, 32);
        }
        for i in start..start + n {
            for c in 0..ch {
                b.put(
                    p.samples[i * ch + c] as i64 as u64 & ((1u64 << bits) - 1),
                    bits,
                );
            }
        }
        b.put(7, 3); // end
        out.push(b.finish());
    }
    out
}

pub struct Mp4Track {
    pub entry: Vec<u8>,
    pub samples: Vec<Vec<u8>>,
    pub timescale: u32,
    pub sample_duration: u32,
    /// `(segment duration in movie timescale, media time)`.
    pub edits: Vec<(u32, i32)>,
}

#[derive(Clone)]
pub struct Mp4Opts {
    pub moov_first: bool,
    pub samples_per_chunk: usize,
    pub fixed_size_table: bool,
    pub ilst: Option<Vec<u8>>,
    pub movie_timescale: u32,
    pub free_box: usize,
    pub use_co64: bool,
}

impl Default for Mp4Opts {
    fn default() -> Self {
        Self {
            moov_first: false,
            samples_per_chunk: 5,
            fixed_size_table: false,
            ilst: None,
            movie_timescale: 1000,
            free_box: 0,
            use_co64: false,
        }
    }
}

/// An `ilst` with a title, and an iTunSMPB freeform tag if `smpb` is given.
pub fn ilst(title: &str, smpb: Option<&str>) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, 0, 0, 0, 0];
    data.extend(title.as_bytes());
    let mut items = bx(b"\xA9nam", &bx(b"data", &data));
    if let Some(s) = smpb {
        let mut free = full(b"mean", 0, b"com.apple.iTunes");
        free.extend(full(b"name", 0, b"iTunSMPB"));
        let mut d = vec![0, 0, 0, 1, 0, 0, 0, 0];
        d.extend(s.as_bytes());
        free.extend(bx(b"data", &d));
        items.extend(bx(b"----", &free));
    }
    items
}

pub fn mp4(t: &Mp4Track, o: &Mp4Opts) -> Vec<u8> {
    let mut ftyp_body = b"M4A ".to_vec();
    ftyp_body.extend(0u32.to_be_bytes());
    ftyp_body.extend(b"M4A mp42isom");
    let ftyp = bx(b"ftyp", &ftyp_body);
    let free = if o.free_box > 0 {
        bx(b"free", &vec![0u8; o.free_box])
    } else {
        vec![]
    };

    let chunks: Vec<&[Vec<u8>]> = t.samples.chunks(o.samples_per_chunk).collect();
    let mdat_body: Vec<u8> = t.samples.concat();
    let build_moov = |mdat_data_at: u64| -> Vec<u8> {
        let media_duration = t.samples.len() as u64 * t.sample_duration as u64;
        let movie_duration = media_duration * o.movie_timescale as u64 / t.timescale as u64;

        let mut mvhd = vec![0u8; 8];
        mvhd.extend(o.movie_timescale.to_be_bytes());
        mvhd.extend((movie_duration as u32).to_be_bytes());
        mvhd.extend([0, 1, 0, 0, 1, 0]);
        mvhd.extend([0u8; 10 + 36 + 24]);
        mvhd.extend(2u32.to_be_bytes());

        let mut mdhd = vec![0u8; 8];
        mdhd.extend(t.timescale.to_be_bytes());
        mdhd.extend((media_duration as u32).to_be_bytes());
        mdhd.extend([0x55, 0xC4, 0, 0]);

        let mut hdlr = vec![0u8; 4];
        hdlr.extend(b"soun");
        hdlr.extend([0u8; 13]);

        let mut stsd = 1u32.to_be_bytes().to_vec();
        stsd.extend(&t.entry);
        let mut stts = 1u32.to_be_bytes().to_vec();
        stts.extend((t.samples.len() as u32).to_be_bytes());
        stts.extend(t.sample_duration.to_be_bytes());
        let mut stsc = 1u32.to_be_bytes().to_vec();
        stsc.extend(1u32.to_be_bytes());
        stsc.extend((o.samples_per_chunk as u32).to_be_bytes());
        stsc.extend(1u32.to_be_bytes());
        let all_same = t.samples.iter().all(|s| s.len() == t.samples[0].len());
        let mut stsz = Vec::new();
        if o.fixed_size_table && all_same {
            stsz.extend((t.samples[0].len() as u32).to_be_bytes());
            stsz.extend((t.samples.len() as u32).to_be_bytes());
        } else {
            stsz.extend(0u32.to_be_bytes());
            stsz.extend((t.samples.len() as u32).to_be_bytes());
            for s in &t.samples {
                stsz.extend((s.len() as u32).to_be_bytes());
            }
        }
        let mut offsets = (chunks.len() as u32).to_be_bytes().to_vec();
        let mut at = mdat_data_at;
        for c in &chunks {
            if o.use_co64 {
                offsets.extend(at.to_be_bytes());
            } else {
                offsets.extend((at as u32).to_be_bytes());
            }
            at += c.iter().map(|s| s.len() as u64).sum::<u64>();
        }
        let mut stbl = full(b"stsd", 0, &stsd);
        stbl.extend(full(b"stts", 0, &stts));
        stbl.extend(full(b"stsc", 0, &stsc));
        stbl.extend(full(b"stsz", 0, &stsz));
        stbl.extend(full(
            if o.use_co64 { b"co64" } else { b"stco" },
            0,
            &offsets,
        ));

        let mut minf = full(b"smhd", 0, &[0u8; 4]);
        minf.extend(bx(b"stbl", &stbl));
        let mut mdia = full(b"mdhd", 0, &mdhd);
        mdia.extend(full(b"hdlr", 0, &hdlr));
        mdia.extend(bx(b"minf", &minf));

        let mut trak = full(b"tkhd", 0, &[0u8; 80]);
        if !t.edits.is_empty() {
            let mut elst = (t.edits.len() as u32).to_be_bytes().to_vec();
            for (d, m) in &t.edits {
                elst.extend(d.to_be_bytes());
                elst.extend(m.to_be_bytes());
                elst.extend(0x0001_0000u32.to_be_bytes());
            }
            trak.extend(bx(b"edts", &full(b"elst", 0, &elst)));
        }
        trak.extend(bx(b"mdia", &mdia));

        let mut moov = full(b"mvhd", 0, &mvhd);
        moov.extend(bx(b"trak", &trak));
        if let Some(items) = &o.ilst {
            let mut meta_hdlr = vec![0u8; 4];
            meta_hdlr.extend(b"mdir");
            meta_hdlr.extend(b"appl");
            meta_hdlr.extend([0u8; 9]);
            let mut meta = full(b"hdlr", 0, &meta_hdlr);
            meta.extend(bx(b"ilst", items));
            moov.extend(bx(b"udta", &full(b"meta", 0, &meta)));
        }
        bx(b"moov", &moov)
    };

    let mdat = bx(b"mdat", &mdat_body);
    if o.moov_first {
        let moov_len = build_moov(0).len() as u64;
        let at = (ftyp.len() + free.len()) as u64 + moov_len + 8;
        [ftyp, free, build_moov(at), mdat].concat()
    } else {
        let at = (ftyp.len() + free.len()) as u64 + 8;
        [ftyp, free, mdat, build_moov(at)].concat()
    }
}

/// AAC-ish samples: random bytes of varying size.
pub fn aac_samples(n: usize, seed: u64) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| pseudo_random_bytes(200 + (i * 31) % 300, seed + i as u64))
        .collect()
}

pub fn aac_entry(avg_bitrate: u32, len_bytes: usize, btrt: bool, vendor: &[u8; 4]) -> Vec<u8> {
    let mut children = esds(&[0x12, 0x10], avg_bitrate, len_bytes);
    if btrt {
        children.extend(bx(b"btrt", &[0u8; 12]));
    }
    sample_entry(b"mp4a", 2, 16, 44100, vendor, &children)
}

pub fn alac_entry(p: &Pcm, frame_len: u32) -> Vec<u8> {
    let mut cookie = vec![0u8; 4];
    cookie.extend(alac_cookie(p, frame_len));
    sample_entry(
        b"alac",
        p.channels,
        p.bits,
        p.rate,
        b"appl",
        &bx(b"alac", &cookie),
    )
}

pub fn flac_mp4_entry(p: &Pcm) -> Vec<u8> {
    let (si, _) = flac_parts(p);
    let mut d = vec![0u8; 4];
    d.push(0x80); // last block, STREAMINFO
    d.extend(&34u32.to_be_bytes()[1..]);
    d.extend(si);
    sample_entry(
        b"fLaC",
        p.channels,
        p.bits,
        p.rate,
        b"\0\0\0\0",
        &bx(b"dfLa", &d),
    )
}
