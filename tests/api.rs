//! The public API: parsing, display, helpers.

mod common;

use audiohash::{Algorithm, AudioHash, Mode, Options};
use common::*;

#[test]
fn hashes_round_trip_through_strings() {
    let bytes = flac(&pcm(2, 44100, 16, 256, 1), FlacOpts::default());
    for mode in [Mode::File, Mode::Stream, Mode::Pcm] {
        for algorithm in [Algorithm::Blake3, Algorithm::Sha256] {
            let o = Options::new().mode(mode).algorithm(algorithm);
            let hash = audiohash::hash_bytes(&bytes, o).unwrap();
            let parsed: AudioHash = hash.to_string().parse().unwrap();
            assert_eq!(parsed, hash);
            assert_eq!(parsed.mode(), mode);
            assert_eq!(parsed.algorithm(), algorithm);
            assert_eq!(parsed.as_bytes().len(), 32);
        }
    }
}

#[test]
fn bad_strings_are_rejected() {
    let good = "ah1:stream:blake3:".to_string() + &"ab".repeat(32);
    assert!(good.parse::<AudioHash>().is_ok());
    for bad in [
        "",
        "ah1:stream:blake3",
        &good.replace("ah1", "ah2"),
        &good.replace("stream", "tags"),
        &good.replace("blake3", "md5"),
        &good[..good.len() - 2],
        &(good.clone() + "00"),
        &good.replace("ab", "zz"),
        &(good.clone() + ":extra"),
    ] {
        assert!(bad.parse::<AudioHash>().is_err(), "{bad:?} parsed");
    }
}

#[test]
fn modes_and_algorithms_parse_and_print() {
    for m in [Mode::File, Mode::Stream, Mode::Pcm] {
        assert_eq!(m.to_string().parse::<Mode>().unwrap(), m);
    }
    for a in [Algorithm::Blake3, Algorithm::Sha256] {
        assert_eq!(a.to_string().parse::<Algorithm>().unwrap(), a);
    }
}

#[test]
fn hash_bytes_matches_hash_reader() {
    let bytes = wav(&pcm(2, 44100, 16, 300, 2), WavOpts::default());
    let a = audiohash::hash_bytes(&bytes, Options::new()).unwrap();
    let b = audiohash::hash_reader(std::io::Cursor::new(&bytes), Options::new()).unwrap();
    assert_eq!(a, b);
}

#[test]
fn hashes_work_as_map_keys() {
    let p = pcm(2, 44100, 16, 256, 3);
    let mut seen = std::collections::HashSet::new();
    let o = Options::new().mode(Mode::Pcm);
    seen.insert(audiohash::hash_bytes(&wav(&p, WavOpts::default()), o).unwrap());
    // Same audio, different format: same key.
    assert!(!seen.insert(audiohash::hash_bytes(&flac(&p, FlacOpts::default()), o).unwrap()));
}

#[cfg(feature = "serde")]
#[test]
fn serde_uses_the_string_form() {
    let bytes = wav(&pcm(2, 44100, 16, 300, 2), WavOpts::default());
    let hash = audiohash::hash_bytes(&bytes, Options::new()).unwrap();
    let json = serde_json::to_string(&hash).unwrap();
    assert_eq!(json, format!("\"{hash}\""));
    let back: AudioHash = serde_json::from_str(&json).unwrap();
    assert_eq!(back, hash);
    assert!(serde_json::from_str::<AudioHash>("\"nope\"").is_err());
}
