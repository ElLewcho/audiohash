//! Rough throughput numbers for each format and mode, on generated files
//! held in memory (so this measures parsing and hashing, not the disk).
//!
//! cargo bench

#[path = "../tests/common/mod.rs"]
mod common;

use std::time::Instant;

use audiohash::{Algorithm, Mode, Options};
use common::*;

fn time(name: &str, bytes: &[u8], mode: Mode, algorithm: Algorithm) {
    let o = Options::new().mode(mode).algorithm(algorithm);
    // One run to warm up, then enough to cover about a second.
    audiohash::hash_bytes(bytes, o).unwrap();
    let start = Instant::now();
    let mut runs = 0;
    while start.elapsed().as_secs_f64() < 1.0 {
        std::hint::black_box(audiohash::hash_bytes(bytes, o).unwrap());
        runs += 1;
    }
    let secs = start.elapsed().as_secs_f64() / runs as f64;
    let mb = bytes.len() as f64 / 1_000_000.0;
    println!(
        "{name:<10} {:<7} {:<7} {:>8.0} MB/s",
        mode.to_string(),
        algorithm.to_string(),
        mb / secs
    );
}

fn main() {
    // A minute of CD audio, about 10 MB.
    let p = pcm(2, 44100, 16, 44100 * 60, 1);
    let wav = wav(&p, WavOpts::default());
    let flac = flac(&p, FlacOpts::default());
    let mut mp3 = lame_info_frame(24_000, 576, 1000, 0);
    mp3.extend(mp3_frames(24_000, 1));
    let alac = mp4(
        &Mp4Track {
            entry: alac_entry(&p, 4096),
            samples: alac_packets(&p, 4096),
            timescale: 44100,
            sample_duration: 4096,
            edits: vec![],
        },
        &Mp4Opts::default(),
    );

    println!(
        "{:<10} {:<7} {:<7} {:>13}",
        "format", "mode", "hash", "speed"
    );
    for (name, bytes) in [
        ("wav", &wav),
        ("flac", &flac),
        ("mp3", &mp3),
        ("m4a-alac", &alac),
    ] {
        time(name, bytes, Mode::File, Algorithm::Blake3);
        time(name, bytes, Mode::Stream, Algorithm::Blake3);
        time(name, bytes, Mode::Stream, Algorithm::Sha256);
        if name != "mp3" {
            time(name, bytes, Mode::Pcm, Algorithm::Blake3);
        }
    }
}
