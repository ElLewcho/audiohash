mod common;

use std::io::Cursor;

use audiohash::{Algorithm, AudioHash, Error, Format, Mode, Options};
use common::*;

fn h(bytes: &[u8], mode: Mode) -> AudioHash {
    audiohash::hash_reader(Cursor::new(bytes), Options::new().mode(mode)).unwrap()
}

fn stream(bytes: &[u8]) -> AudioHash {
    h(bytes, Mode::Stream)
}

fn pcm_hash(bytes: &[u8]) -> AudioHash {
    h(bytes, Mode::Pcm)
}

// ---------- file mode and output format ----------

#[test]
fn file_mode_matches_plain_blake3_and_sha256() {
    let bytes = wav(&pcm(2, 44100, 16, 500, 1), WavOpts::default());
    assert_eq!(
        h(&bytes, Mode::File).to_hex(),
        blake3::hash(&bytes).to_hex().to_string()
    );

    use sha2::Digest;
    let sha = audiohash::hash_reader(
        Cursor::new(&bytes),
        Options::new().mode(Mode::File).algorithm(Algorithm::Sha256),
    )
    .unwrap();
    let expected: String = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(sha.to_hex(), expected);
    assert_eq!(sha.format(), None);
}

#[test]
fn display_is_versioned() {
    let bytes = wav(&pcm(2, 44100, 16, 500, 1), WavOpts::default());
    let s = stream(&bytes).to_string();
    assert!(s.starts_with("ah1:stream:blake3:"), "{s}");
    assert_eq!(s.len(), "ah1:stream:blake3:".len() + 64);
}

#[test]
fn hashing_a_path_works() {
    let bytes = flac(&pcm(2, 44100, 16, 256, 9), FlacOpts::default());
    let path = std::env::temp_dir().join(format!("audiohash-test-{}.flac", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let from_path = audiohash::hash(&path);
    std::fs::remove_file(&path).unwrap();
    let from_path = from_path.unwrap();
    assert_eq!(from_path, stream(&bytes));
    assert_eq!(from_path.format(), Some(Format::Flac));
}

// ---------- WAV ----------

#[test]
fn wav_tags_do_not_change_stream_hash() {
    let p = pcm(2, 44100, 16, 1000, 2);
    let plain = wav(&p, WavOpts::default());
    let tagged = wav(
        &p,
        WavOpts {
            before: &[(b"bext", &[7u8; 602])],
            after: &[
                (b"LIST", b"INFOINAM\x05\x00\x00\x00Title\x00"),
                (b"id3 ", &id3v2("x")),
            ],
            ..Default::default()
        },
    );
    assert_ne!(h(&plain, Mode::File), h(&tagged, Mode::File));
    assert_eq!(stream(&plain), stream(&tagged));
}

#[test]
fn wav_audio_change_changes_stream_hash() {
    let mut p = pcm(2, 44100, 16, 1000, 2);
    let a = wav(&p, WavOpts::default());
    p.samples[777] ^= 1;
    let b = wav(&p, WavOpts::default());
    assert_ne!(stream(&a), stream(&b));
    assert_ne!(pcm_hash(&a), pcm_hash(&b));
}

#[test]
fn wav_sample_rate_change_changes_stream_hash() {
    let mut p = pcm(2, 44100, 16, 1000, 2);
    let a = wav(&p, WavOpts::default());
    p.rate = 48000;
    let b = wav(&p, WavOpts::default());
    assert_ne!(stream(&a), stream(&b));
}

// ---------- AIFF ----------

#[test]
fn aiff_tags_do_not_change_stream_hash() {
    let p = pcm(2, 44100, 16, 1000, 3);
    let plain = aiff(&p, false, &[]);
    let tagged = aiff(
        &p,
        false,
        &[(b"NAME", b"A title"), (b"ANNO", b"Some notes here")],
    );
    assert_ne!(h(&plain, Mode::File), h(&tagged, Mode::File));
    assert_eq!(stream(&plain), stream(&tagged));
}

// ---------- FLAC ----------

#[test]
fn flac_tags_do_not_change_stream_hash() {
    let p = pcm(2, 44100, 16, 256, 4);
    let plain = flac(&p, FlacOpts::default());
    let blocks = [
        (4, vorbis_comment("Some Title")),
        (6, vec![1u8; 500]),
        (1, vec![0u8; 8192]),
    ];
    let tagged = flac(
        &p,
        FlacOpts {
            blocks: &blocks,
            id3v2_prefix: true,
            id3v1_suffix: true,
            ..Default::default()
        },
    );
    assert_ne!(h(&plain, Mode::File), h(&tagged, Mode::File));
    assert_eq!(stream(&plain), stream(&tagged));
    assert_eq!(pcm_hash(&plain), pcm_hash(&tagged));
}

#[test]
fn flac_audio_change_changes_hash() {
    let mut p = pcm(2, 44100, 16, 256, 4);
    let a = flac(&p, FlacOpts::default());
    p.samples[100] ^= 1;
    let b = flac(&p, FlacOpts::default());
    assert_ne!(stream(&a), stream(&b));
    assert_ne!(pcm_hash(&a), pcm_hash(&b));
}

// ---------- MP3 ----------

#[test]
fn mp3_tags_do_not_change_stream_hash() {
    let frames = mp3_frames(20, 5);
    let mut tagged = id3v2("A Title");
    tagged.extend(&frames);
    tagged.extend(apev2("Artist", "Someone"));
    tagged.extend(id3v1("A Title"));
    assert_ne!(h(&frames, Mode::File), h(&tagged, Mode::File));
    assert_eq!(stream(&frames), stream(&tagged));
    assert_eq!(stream(&tagged).format(), Some(Format::Mp3));
}

#[test]
fn mp3_audio_change_changes_stream_hash() {
    let a = mp3_frames(20, 5);
    let mut b = a.clone();
    b[MP3_FRAME * 10 + 50] ^= 1;
    assert_ne!(stream(&a), stream(&b));
}

#[test]
fn mp3_replaygain_edit_does_not_change_stream_hash() {
    // mp3gain-style tools rewrite the LAME tag's gain fields and CRC in place.
    let audio = mp3_frames(20, 6);
    let mut before = lame_info_frame(20, 576, 1000, 0);
    before.extend(&audio);
    let mut after = lame_info_frame(20, 576, 1000, 0x2C5A);
    after.extend(&audio);
    assert_ne!(h(&before, Mode::File), h(&after, Mode::File));
    assert_eq!(stream(&before), stream(&after));
}

#[test]
fn mp3_gapless_values_are_part_of_the_stream() {
    // Same frames, different encoder delay: a gapless player outputs
    // different audio, so the hash must differ.
    let audio = mp3_frames(20, 6);
    let mut a = lame_info_frame(20, 576, 1000, 0);
    a.extend(&audio);
    let mut b = lame_info_frame(20, 1105, 1000, 0);
    b.extend(&audio);
    assert_ne!(stream(&a), stream(&b));
}

#[test]
fn mp3_without_lame_tag_matches_stripped_header_frame() {
    // An info frame with no LAME tag carries nothing audible, so removing it
    // (as some tools do) leaves the hash alone.
    let audio = mp3_frames(20, 7);
    let mut with = lame_info_frame(20, 0, 0, 0);
    with[44 + 8..44 + 12].copy_from_slice(b"\0\0\0\0"); // break the "LAME" name
    with.extend(&audio);
    assert_eq!(stream(&with), stream(&audio));
}

#[test]
fn mp3_has_no_pcm_mode() {
    let r = audiohash::hash_reader(
        Cursor::new(mp3_frames(10, 1)),
        Options::new().mode(Mode::Pcm),
    );
    assert!(matches!(r, Err(Error::Lossy("MP3"))));
}

// ---------- decoded PCM across formats ----------

#[test]
fn pcm_matches_across_lossless_formats() {
    let p = pcm(2, 44100, 16, 256, 7);
    let files = [
        wav(&p, WavOpts::default()),
        wav(
            &p,
            WavOpts {
                extensible: true,
                ..Default::default()
            },
        ),
        aiff(&p, false, &[]),
        aiff(&p, true, &[]),
        flac(&p, FlacOpts::default()),
    ];
    let first = pcm_hash(&files[0]);
    for f in &files[1..] {
        assert_eq!(pcm_hash(f), first);
    }
    // ...while the encoded streams are all different.
    assert_ne!(stream(&files[0]), stream(&files[2]));
    assert_ne!(stream(&files[0]), stream(&files[4]));
}

#[test]
fn pcm_20_bit_in_24_bit_containers_matches_20_bit_flac() {
    let p = pcm(2, 48000, 20, 256, 8);
    let w = wav(
        &p,
        WavOpts {
            container: 3,
            extensible: true,
            ..Default::default()
        },
    );
    let f = flac(&p, FlacOpts::default());
    assert_eq!(pcm_hash(&w), pcm_hash(&f));
}

#[test]
fn pcm_unsigned_8_bit_wav_matches_signed_8_bit_aiff() {
    let p = pcm(1, 44100, 8, 300, 9);
    assert_eq!(
        pcm_hash(&wav(&p, WavOpts::default())),
        pcm_hash(&aiff(&p, false, &[]))
    );
}

#[test]
fn pcm_bit_depth_is_part_of_the_audio() {
    let p16 = pcm(2, 44100, 16, 256, 10);
    let p24 = Pcm {
        bits: 24,
        ..pcm(2, 44100, 16, 256, 10)
    };
    assert_ne!(
        pcm_hash(&wav(&p16, WavOpts::default())),
        pcm_hash(&wav(&p24, WavOpts::default()))
    );
}

// ---------- unknown and hostile input ----------

#[test]
fn unknown_and_unsupported_formats_are_reported() {
    let r = audiohash::hash_reader(
        Cursor::new(b"just some text, not audio".to_vec()),
        Options::new(),
    );
    assert!(matches!(r, Err(Error::UnknownFormat)));
    let r = audiohash::hash_reader(Cursor::new(b"OggS\0\x02rest".to_vec()), Options::new());
    assert!(matches!(r, Err(Error::NoAudio)));
    let r = audiohash::hash_reader(
        Cursor::new(b"\0\0\0\x10ftypM4A \0\0\0\0".to_vec()),
        Options::new(),
    );
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
}

#[test]
fn damaged_files_never_panic() {
    // Truncate and corrupt valid files of every format; any result is fine
    // except a panic or a hang.
    let p = pcm(2, 44100, 16, 256, 11);
    let mut mp3 = lame_info_frame(20, 576, 1000, 0);
    mp3.extend(mp3_frames(20, 11));
    let originals = [
        wav(&p, WavOpts::default()),
        aiff(&p, true, &[]),
        flac(
            &p,
            FlacOpts {
                blocks: &[(4, vorbis_comment("t"))],
                id3v2_prefix: true,
                id3v1_suffix: true,
                ..Default::default()
            },
        ),
        mp3,
    ];
    for (n, original) in originals.iter().enumerate() {
        for cut in [
            0,
            3,
            4,
            11,
            12,
            20,
            40,
            44,
            60,
            100,
            original.len() / 2,
            original.len() - 1,
        ] {
            for mode in [Mode::Stream, Mode::Pcm] {
                let _ = audiohash::hash_reader(
                    Cursor::new(&original[..cut]),
                    Options::new().mode(mode),
                );
            }
        }
        for seed in 0..200u64 {
            let mut bad = original.clone();
            let noise = pseudo_random_bytes(8, seed * 31 + n as u64);
            let at = (seed as usize * 7919) % 120;
            for (i, b) in noise.iter().enumerate() {
                if at + i < bad.len() {
                    bad[at + i] = *b;
                }
            }
            for mode in [Mode::Stream, Mode::Pcm] {
                let _ = audiohash::hash_reader(Cursor::new(&bad), Options::new().mode(mode));
            }
        }
    }
}
