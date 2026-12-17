//! Mutation fuzzing on stable Rust: take a valid file of every kind, break
//! it in lots of small ways, and check nothing panics or hangs. Any result
//! (a hash or an error) is fine.
//!
//! The default run is quick. For a long one:
//!
//! ```text
//! AUDIOHASH_FUZZ_ITERS=200000 cargo test --release --test robustness
//! ```
//!
//! A failure prints the fixture and iteration, and the same pair always
//! makes the same input.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audiohash::{Mode, Options};
use common::*;

fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
    let p = pcm(2, 44100, 16, 300, 11);
    let p24 = pcm(2, 48000, 24, 200, 12);

    let mut mp3 = id3v2_frames(&[(b"TIT2", id3_text("t"))]);
    mp3.extend(lame_frame(&LameOpts {
        toc: Some([7; 100]),
        ..Default::default()
    }));
    mp3.extend(mp3_frames(12, 11));
    mp3.extend(apev2("k", "v"));
    mp3.extend(id3v1("t"));

    // Ogg works out how long each packet is now, so the fake Vorbis needs a
    // setup header it can read the modes from (two of them, then the framing
    // bit), and the fake packets need real first bytes: long blocks for
    // Vorbis and 20 ms frames for Opus, which is what the granules count.
    let mut vp = vorbis_packets(12, 1, "c");
    vp[2].0 = [
        &b"\x05vorbis\xFF"[..],
        &[1, 0, 0, 0, 0, 0x80, 0, 0, 0, 0, 0, 1],
    ]
    .concat();
    for (p, _) in &mut vp[3..] {
        p[0] = (p[0] & 0xF8) | 0b110;
    }
    let vorbis = ogg_bytes(&ogg_stream(1, &vp, 2, 900));
    let mut op = opus_packets(12, 2, opus_head(312, -5), opus_tags(&["a=b"]), 100);
    for (p, _) in &mut op[2..] {
        p[0] = 0xFC;
    }
    let opus = ogg_bytes(&ogg_stream(2, &op, 1, 700));
    let ogg_flac = ogg_bytes(&ogg_stream(3, &ogg_flac_packets(&p, "c"), 1, 900));

    let aac = mp4(
        &Mp4Track {
            entry: aac_entry(128_000, 1, true, b"\0\0\0\0"),
            samples: aac_samples(12, 3),
            timescale: 44100,
            sample_duration: 1024,
            edits: vec![(250, 2112)],
        },
        &Mp4Opts {
            ilst: Some(ilst("t", Some("x"))),
            ..Default::default()
        },
    );
    let alac = mp4(
        &Mp4Track {
            entry: alac_entry(&p24, 64),
            samples: alac_packets(&p24, 64),
            timescale: 48000,
            sample_duration: 64,
            edits: vec![],
        },
        &Mp4Opts {
            moov_first: true,
            ..Default::default()
        },
    );
    let (_, frames) = flac_parts(&p);
    let flac_mp4 = mp4(
        &Mp4Track {
            entry: flac_mp4_entry(&p),
            samples: frames,
            timescale: 44100,
            sample_duration: 64,
            edits: vec![],
        },
        &Mp4Opts::default(),
    );

    vec![
        ("wav", wav(&p, WavOpts::default())),
        (
            "wav-extensible",
            wav(
                &p24,
                WavOpts {
                    extensible: true,
                    ..Default::default()
                },
            ),
        ),
        (
            "wav-float",
            wav_f32(2, 48000, &[0.5, -0.5, 0.25, 1.0, 0.0, -1.0]),
        ),
        ("aiff", aiff(&p, false, &[])),
        (
            "aifc-float",
            aiff_f32(2, 48000, &[0.5, -0.5, 0.25, 1.0], "f"),
        ),
        (
            "flac",
            flac(
                &p24,
                FlacOpts {
                    blocks: &[(4, vorbis_comment("t"))],
                    id3v2_prefix: true,
                    ..Default::default()
                },
            ),
        ),
        ("mp3", mp3),
        ("mp2", mp2_frames(8, 4)),
        ("ogg-vorbis", vorbis),
        ("ogg-opus", opus),
        ("ogg-flac", ogg_flac),
        ("mp4-aac", aac),
        ("mp4-alac", alac),
        ("mp4-flac", flac_mp4),
    ]
}

/// xorshift: small, deterministic, good enough to pick mutations.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

const INTERESTING: [u32; 12] = [
    0,
    1,
    0x7F,
    0x80,
    0xFF,
    0x100,
    0x7FFF,
    0xFFFF,
    0x10000,
    0x7FFF_FFFF,
    0x8000_0000,
    0xFFFF_FFFF,
];

fn mutate(original: &[u8], seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut v = original.to_vec();
    let rounds = 1 + rng.below(4);
    for _ in 0..rounds {
        let len = v.len();
        match rng.below(8) {
            0 => {
                let at = rng.below(len);
                v[at] ^= 1 << rng.below(8);
            }
            1 => {
                let at = rng.below(len);
                v[at] = rng.next() as u8;
            }
            2 => {
                // A size-ish value, in either byte order.
                let value = INTERESTING[rng.below(INTERESTING.len())];
                let at = rng.below(len.saturating_sub(4));
                let bytes = if rng.below(2) == 0 {
                    value.to_be_bytes()
                } else {
                    value.to_le_bytes()
                };
                let n = 1 + rng.below(4);
                for i in 0..n.min(len - at) {
                    v[at + i] = bytes[4 - n + i];
                }
            }
            3 => v.truncate(rng.below(len + 1)),
            4 => {
                let at = rng.below(len);
                let n = 1 + rng.below(64);
                v.drain(at..(at + n).min(len));
            }
            5 => {
                // Copy a block somewhere else: duplicated chunks and frames.
                let from = rng.below(len);
                let n = (1 + rng.below(512)).min(len - from);
                let block = v[from..from + n].to_vec();
                let at = rng.below(v.len() + 1);
                v.splice(at..at, block);
            }
            6 => {
                let at = rng.below(len + 1);
                let n = 1 + rng.below(32);
                let fill = rng.next() as u8;
                v.splice(at..at, std::iter::repeat_n(fill, n));
            }
            _ => {
                // Bulk random rewrite of a short run.
                let at = rng.below(len);
                for b in v.iter_mut().skip(at).take(1 + rng.below(16)) {
                    *b = rng.next() as u8;
                }
            }
        }
        if v.is_empty() {
            break;
        }
    }
    v
}

#[test]
fn mutated_files_never_panic_or_hang() {
    let iters: u64 = std::env::var("AUDIOHASH_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let fixtures = Arc::new(fixtures());
    let done = Arc::new(AtomicU64::new(0));
    let current = Arc::new(Mutex::new(String::new()));

    let worker = {
        let (fixtures, done, current) = (fixtures.clone(), done.clone(), current.clone());
        std::thread::spawn(move || {
            for (name, original) in fixtures.iter() {
                // The untouched file first: it must hash.
                audiohash::hash_bytes(original, Options::new())
                    .unwrap_or_else(|e| panic!("clean {name} didn't hash: {e}"));
                for i in 0..iters {
                    *current.lock().unwrap() = format!("{name} iteration {i}");
                    let input = mutate(original, i ^ (name.len() as u64) << 40);
                    for mode in [Mode::Stream, Mode::Pcm, Mode::File] {
                        let _ = audiohash::hash_bytes(&input, Options::new().mode(mode));
                    }
                    done.fetch_add(1, Ordering::Relaxed);
                }
            }
        })
    };

    // Watchdog: a case that takes this long is a hang.
    let mut last = (0, Instant::now());
    while !worker.is_finished() {
        std::thread::sleep(Duration::from_millis(50));
        let now = done.load(Ordering::Relaxed);
        if now != last.0 {
            last = (now, Instant::now());
        } else if last.1.elapsed() > Duration::from_secs(30) {
            panic!("stuck on {}", current.lock().unwrap());
        }
    }
    if let Err(e) = worker.join() {
        let msg = e
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        panic!("panicked on {}: {msg}", current.lock().unwrap());
    }
}

/// Write every fixture out as a seed for cargo-fuzz:
/// `cargo test --test robustness -- --ignored write_fuzz_seeds`
#[test]
#[ignore = "writes files into fuzz/corpus"]
fn write_fuzz_seeds() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/corpus/hash");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, bytes) in fixtures() {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
}

/// Run everything the fuzzer has saved through a normal debug build, and
/// list any input that tripped the panic guard:
/// `cargo test --test robustness -- --ignored replay_fuzz_corpus --nocapture`
#[test]
#[ignore = "needs a fuzz corpus in fuzz/corpus/hash"]
fn replay_fuzz_corpus() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/corpus/hash");
    let mut tripped = std::collections::BTreeMap::<String, Vec<String>>::new();
    let mut count = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        count += 1;
        for mode in [Mode::Stream, Mode::Pcm] {
            if let Err(audiohash::Error::Malformed(m)) =
                audiohash::hash_bytes(&bytes, Options::new().mode(mode))
            {
                if m.contains("bug in audiohash") || m.contains("gave up") {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    tripped
                        .entry(m)
                        .or_default()
                        .push(format!("{name} ({mode})"));
                }
            }
        }
    }
    eprintln!("replayed {count} inputs");
    for (msg, inputs) in &tripped {
        eprintln!(
            "{} inputs: {msg}\n  e.g. {}",
            inputs.len(),
            inputs[..inputs.len().min(3)].join(", ")
        );
    }
}
