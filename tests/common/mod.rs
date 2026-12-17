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

fn chunk_le(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = id.to_vec();
    v.extend((body.len() as u32).to_le_bytes());
    v.extend(body);
    if body.len() % 2 == 1 {
        v.push(0);
    }
    v
}

fn chunk_be(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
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
        fmt.extend(0u32.to_le_bytes());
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
}

/// FLAC with every subframe stored VERBATIM: valid, just not compressed.
pub fn flac(p: &Pcm, o: FlacOpts) -> Vec<u8> {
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

    for (n, start) in (0..frames).step_by(BLOCK).enumerate() {
        assert!(n < 128, "frame number must fit one UTF-8 byte");
        let len = BLOCK.min(frames - start);
        let mut frame = vec![
            0xFF,
            0xF8,
            (0b0110 << 4) | rate_code, // block size: 8-bit (size - 1) follows
            ((ch as u8 - 1) << 4) | (size_code << 1),
            n as u8,
            (len - 1) as u8,
        ];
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
        out.extend(frame);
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
    let mut item = (value.len() as u32).to_le_bytes().to_vec();
    item.extend(0u32.to_le_bytes());
    item.extend(key.as_bytes());
    item.push(0);
    item.extend(value.as_bytes());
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

/// A LAME "Info" frame. `replaygain` goes in the radio gain field.
pub fn lame_info_frame(frames: u32, delay: u16, padding: u16, replaygain: u16) -> Vec<u8> {
    let mut f = MP3_HEADER.to_vec();
    f.extend([0u8; 32]); // side info
    f.extend(b"Info");
    f.extend(3u32.to_be_bytes()); // frame count and byte count present
    f.extend(frames.to_be_bytes());
    f.extend(((frames as usize * MP3_FRAME) as u32).to_be_bytes());
    let mut lame = b"LAME3.100".to_vec();
    lame.extend([0x00, 0x00]); // revision/VBR method, lowpass
    lame.extend([0u8; 4]); // peak
    lame.extend(replaygain.to_be_bytes()); // radio gain
    lame.extend([0u8; 2]); // audiophile gain
    lame.extend([0x00, 0x00]); // encoding flags, ABR bitrate
    lame.extend([
        (delay >> 4) as u8,
        ((delay & 0x0F) << 4) as u8 | (padding >> 8) as u8,
        padding as u8,
    ]);
    lame.extend([0u8; 4]); // misc, mp3gain, preset
    lame.extend(((frames as usize * MP3_FRAME) as u32).to_be_bytes());
    lame.extend([0u8; 2]); // music CRC
    let tag_crc = crc16(&lame); // not LAME's real CRC, but it changes like one
    lame.extend(tag_crc.to_be_bytes());
    assert_eq!(lame.len(), 36);
    f.extend(lame);
    f.resize(MP3_FRAME, 0);
    f
}
