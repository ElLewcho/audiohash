//! WAV, AIFF and FLAC: header rewrites that shouldn't count, and floats.

mod common;

use audiohash::{AudioHash, Mode, Options};
use common::*;

fn h(bytes: &[u8], mode: Mode) -> AudioHash {
    audiohash::hash_bytes(bytes, Options::new().mode(mode)).unwrap()
}

#[test]
fn wav_plain_and_extensible_headers_hash_the_same() {
    let p = pcm(2, 44100, 16, 500, 1);
    let plain = wav(&p, WavOpts::default());
    let ext = wav(
        &p,
        WavOpts {
            extensible: true,
            ..Default::default()
        },
    );
    assert_ne!(plain, ext);
    assert_eq!(h(&plain, Mode::Stream), h(&ext, Mode::Stream));
}

#[test]
fn wav_wrong_byte_rate_doesnt_count() {
    let p = pcm(2, 44100, 16, 500, 1);
    let good = wav(&p, WavOpts::default());
    let mut bad = good.clone();
    bad[28..32].copy_from_slice(&12345u32.to_le_bytes()); // fmt byte rate
    assert_eq!(h(&good, Mode::Stream), h(&bad, Mode::Stream));
}

#[test]
fn wav_written_to_a_pipe_hashes_like_a_finished_one() {
    let p = pcm(2, 44100, 16, 500, 1);
    let good = wav(&p, WavOpts::default());
    let mut piped = good.clone();
    piped[4..8].copy_from_slice(&u32::MAX.to_le_bytes()); // RIFF size
    piped[40..44].copy_from_slice(&u32::MAX.to_le_bytes()); // data size
    assert_eq!(h(&good, Mode::Stream), h(&piped, Mode::Stream));
    assert_eq!(h(&good, Mode::Pcm), h(&piped, Mode::Pcm));
}

#[test]
fn float_wav_matches_float_aiff_c() {
    let samples: Vec<f32> = pseudo_random_bytes(2000, 3)
        .chunks(2)
        .map(|c| (c[0] as f32 - 128.0) / 128.0 + c[1] as f32 / 65536.0)
        .collect();
    let w = wav_f32(2, 48000, &samples);
    let a = aiff_f32(2, 48000, &samples, "32-bit floating point");
    assert_eq!(h(&w, Mode::Pcm), h(&a, Mode::Pcm));

    // Float and integer audio never match, even when the bits line up.
    let ints = Pcm {
        channels: 2,
        rate: 48000,
        bits: 32,
        samples: samples.iter().map(|f| f.to_bits() as i32).collect(),
    };
    assert_ne!(
        h(&w, Mode::Pcm),
        h(&wav(&ints, WavOpts::default()), Mode::Pcm)
    );
}

#[test]
fn aiff_c_compression_name_doesnt_count() {
    let samples = [0.5f32, -0.25, 0.125, 1.0];
    let a = aiff_f32(2, 48000, &samples, "32-bit floating point");
    let b = aiff_f32(2, 48000, &samples, "");
    assert_ne!(a, b);
    assert_eq!(h(&a, Mode::Stream), h(&b, Mode::Stream));
}

#[test]
fn flac_md5_and_seektable_dont_count() {
    let p = pcm(2, 44100, 16, 256, 4);
    let plain = flac(&p, FlacOpts::default());
    let seektable = (3u8, vec![0u8; 18 * 4]);
    let blocks = [seektable];
    let other = flac(
        &p,
        FlacOpts {
            md5: Some([0xAB; 16]),
            blocks: &blocks,
            ..Default::default()
        },
    );
    assert_ne!(plain, other);
    assert_eq!(h(&plain, Mode::Stream), h(&other, Mode::Stream));
    assert_eq!(h(&plain, Mode::Pcm), h(&other, Mode::Pcm));
}

#[test]
fn flac_sample_rate_counts() {
    let mut p = pcm(2, 44100, 16, 256, 4);
    let a = flac(&p, FlacOpts::default());
    p.rate = 48000;
    let b = flac(&p, FlacOpts::default());
    assert_ne!(h(&a, Mode::Stream), h(&b, Mode::Stream));
    assert_ne!(h(&a, Mode::Pcm), h(&b, Mode::Pcm));
}

#[test]
fn flac_with_huge_comment_block_still_decodes() {
    // Some taggers stuff base64 cover art into the Vorbis comments. claxon
    // won't read a comment block over 10 MiB, so PCM mode mustn't hand it one.
    let p = pcm(2, 44100, 16, 256, 9);
    let art = "METADATA_BLOCK_PICTURE=".to_string() + &"A".repeat(11 * 1024 * 1024);
    let blocks = [(4u8, vorbis_comment(&art))];
    let big = flac(
        &p,
        FlacOpts {
            blocks: &blocks,
            ..Default::default()
        },
    );
    let plain = flac(&p, FlacOpts::default());
    assert_eq!(h(&big, Mode::Stream), h(&plain, Mode::Stream));
    assert_eq!(h(&big, Mode::Pcm), h(&plain, Mode::Pcm));
}
