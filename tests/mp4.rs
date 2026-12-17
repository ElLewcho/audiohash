//! MP4 / M4A: AAC, ALAC and FLAC.

mod common;

use audiohash::{AudioHash, Error, Format, Mode, Options};
use common::*;

fn h(bytes: &[u8], mode: Mode) -> AudioHash {
    audiohash::hash_bytes(bytes, Options::new().mode(mode)).unwrap()
}

fn stream(bytes: &[u8]) -> AudioHash {
    h(bytes, Mode::Stream)
}

fn aac(samples: Vec<Vec<u8>>, entry: Vec<u8>, edits: Vec<(u32, i32)>) -> Mp4Track {
    Mp4Track {
        entry,
        samples,
        timescale: 44100,
        sample_duration: 1024,
        edits,
    }
}

fn base_track() -> Mp4Track {
    aac(
        aac_samples(80, 1),
        aac_entry(128_000, 1, false, b"\0\0\0\0"),
        vec![],
    )
}

fn base() -> Vec<u8> {
    mp4(&base_track(), &Mp4Opts::default())
}

#[test]
fn tags_and_cover_art_same() {
    let tagged = mp4(
        &base_track(),
        &Mp4Opts {
            ilst: Some(ilst(
                "A title",
                Some(" 00000000 00000840 000001C0 0000000000013A40"),
            )),
            ..Default::default()
        },
    );
    let retagged = mp4(
        &base_track(),
        &Mp4Opts {
            ilst: Some(ilst(
                "Another, longer title",
                Some(" 00000000 00000000 00000000 0000000000000000"),
            )),
            ..Default::default()
        },
    );
    assert_eq!(stream(&base()), stream(&tagged));
    assert_eq!(stream(&base()), stream(&retagged));
    assert_eq!(stream(&base()).format(), Some(Format::Mp4));
}

#[test]
fn layout_changes_same() {
    let layouts = [
        Mp4Opts {
            moov_first: true,
            ..Default::default()
        },
        Mp4Opts {
            free_box: 4096,
            ..Default::default()
        },
        Mp4Opts {
            samples_per_chunk: 1,
            ..Default::default()
        },
        Mp4Opts {
            samples_per_chunk: 33,
            use_co64: true,
            ..Default::default()
        },
    ];
    for o in layouts {
        let other = mp4(&base_track(), &o);
        assert_ne!(base(), other);
        assert_eq!(stream(&base()), stream(&other));
    }
}

#[test]
fn fixed_size_table_matches_full_table() {
    let samples: Vec<Vec<u8>> = (0..50).map(|i| pseudo_random_bytes(371, i)).collect();
    let t = aac(samples, aac_entry(128_000, 1, false, b"\0\0\0\0"), vec![]);
    let full = mp4(&t, &Mp4Opts::default());
    let fixed = mp4(
        &t,
        &Mp4Opts {
            fixed_size_table: true,
            ..Default::default()
        },
    );
    assert_ne!(full, fixed);
    assert_eq!(stream(&full), stream(&fixed));
}

#[test]
fn muxer_bookkeeping_same() {
    // Different bitrate fields, FFmpeg-style 4-byte descriptor lengths, a
    // btrt box and a vendor code: all written by muxers, none of it audio.
    let other = aac(
        aac_samples(80, 1),
        aac_entry(96_000, 4, true, b"appl"),
        vec![],
    );
    let other = mp4(&other, &Mp4Opts::default());
    assert_eq!(stream(&base()), stream(&other));
}

#[test]
fn sample_and_config_changes_different() {
    let mut samples = aac_samples(80, 1);
    samples[40][5] ^= 1;
    let changed = mp4(
        &aac(samples, aac_entry(128_000, 1, false, b"\0\0\0\0"), vec![]),
        &Mp4Opts::default(),
    );
    assert_ne!(stream(&base()), stream(&changed));

    let mut children = esds(&[0x12, 0x08], 128_000, 1); // different AudioSpecificConfig
    children.truncate(children.len());
    let entry = sample_entry(b"mp4a", 2, 16, 44100, b"\0\0\0\0", &children);
    let other_asc = mp4(&aac(aac_samples(80, 1), entry, vec![]), &Mp4Opts::default());
    assert_ne!(stream(&base()), stream(&other_asc));
}

#[test]
fn edit_lists_count_unless_trivial() {
    let total_ms = (80 * 1024 * 1000 / 44100) as u32;
    let trivial = mp4(
        &aac(
            aac_samples(80, 1),
            aac_entry(128_000, 1, false, b"\0\0\0\0"),
            vec![(total_ms + 1, 0)],
        ),
        &Mp4Opts::default(),
    );
    assert_eq!(stream(&base()), stream(&trivial));

    // iTunes-style priming: skip 2112 samples at the start.
    let primed = |movie_ts: u32| {
        let dur = (80 * 1024 - 2112 - 500) as u64 * movie_ts as u64 / 44100;
        mp4(
            &aac(
                aac_samples(80, 1),
                aac_entry(128_000, 1, false, b"\0\0\0\0"),
                vec![(dur as u32, 2112)],
            ),
            &Mp4Opts {
                movie_timescale: movie_ts,
                ..Default::default()
            },
        )
    };
    assert_ne!(stream(&base()), stream(&primed(44100)));
    // The same edit written in a different movie timescale is the same edit.
    assert_eq!(stream(&primed(44100)), stream(&primed(88200)));
}

#[test]
fn alac_pcm_matches_wav_and_bookkeeping_doesnt_count() {
    let p = pcm(2, 44100, 16, 1000, 7);
    let packets = alac_packets(&p, 256);
    let t = Mp4Track {
        entry: alac_entry(&p, 256),
        samples: packets.clone(),
        timescale: 44100,
        sample_duration: 256,
        edits: vec![],
    };
    let m = mp4(&t, &Mp4Opts::default());
    assert_eq!(h(&m, Mode::Pcm), h(&wav(&p, WavOpts::default()), Mode::Pcm));

    // maxFrameBytes and avgBitRate in the cookie are statistics.
    let mut entry = alac_entry(&p, 256);
    let n = entry.len();
    entry[n - 12..n - 4].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let t2 = Mp4Track {
        entry,
        samples: packets,
        ..t
    };
    assert_eq!(stream(&m), stream(&mp4(&t2, &Mp4Opts::default())));
}

#[test]
fn alac_24_bit_pcm_matches_wav() {
    let p = pcm(2, 48000, 24, 700, 8);
    let t = Mp4Track {
        entry: alac_entry(&p, 4096),
        samples: alac_packets(&p, 4096),
        timescale: 48000,
        sample_duration: 4096,
        edits: vec![],
    };
    assert_eq!(
        h(&mp4(&t, &Mp4Opts::default()), Mode::Pcm),
        h(&wav(&p, WavOpts::default()), Mode::Pcm)
    );
}

#[test]
fn flac_in_mp4_pcm_matches_native_flac() {
    let p = pcm(2, 44100, 16, 512, 9);
    let (_, frames) = flac_parts(&p);
    let t = Mp4Track {
        entry: flac_mp4_entry(&p),
        samples: frames,
        timescale: 44100,
        sample_duration: 64,
        edits: vec![],
    };
    let m = mp4(&t, &Mp4Opts::default());
    assert_eq!(
        h(&m, Mode::Pcm),
        h(&flac(&p, FlacOpts::default()), Mode::Pcm)
    );
}

#[test]
fn aac_has_no_pcm_mode() {
    let r = audiohash::hash_bytes(&base(), Options::new().mode(Mode::Pcm));
    assert!(matches!(r, Err(Error::Lossy("AAC"))), "{r:?}");
}

#[test]
fn fragmented_mp4_is_unsupported() {
    let mut f = base();
    f.extend(bx(b"moof", &[0u8; 16]));
    let r = audiohash::hash_bytes(&f, Options::new());
    assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");
}
