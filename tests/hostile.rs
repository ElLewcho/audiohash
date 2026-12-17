//! Files built to fool the hash, from the pre-release audit. Each one has to
//! either hash differently from the file it imitates or be refused, and the
//! honest version of each file has to keep working. (The MP4 and Ogg ones
//! live in `mp4.rs` and `ogg.rs`.)

mod common;

use audiohash::{AudioHash, Error, Mode, Options, Result};
use common::*;

fn h(b: &[u8], mode: Mode) -> Result<AudioHash> {
    audiohash::hash_bytes(b, Options::new().mode(mode))
}

fn stream(b: &[u8]) -> AudioHash {
    h(b, Mode::Stream).unwrap()
}

fn pcm_hash(b: &[u8]) -> AudioHash {
    h(b, Mode::Pcm).unwrap()
}

fn refused(b: &[u8], mode: Mode) -> bool {
    matches!(h(b, mode), Err(Error::Malformed(_)))
}

fn find(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).position(|w| w == needle).unwrap()
}

// ---------- tag footers with nothing behind them ----------

/// A bare APEv2 footer claiming the `covers` bytes before it are its items.
fn fake_ape(covers: usize) -> Vec<u8> {
    let mut v = b"APETAGEX".to_vec();
    v.extend(2000u32.to_le_bytes());
    v.extend(((covers + 32) as u32).to_le_bytes());
    v.extend(0u32.to_le_bytes()); // no items
    v.extend(0u32.to_le_bytes()); // no header
    v.extend([0u8; 8]);
    v
}

/// A Lyrics3v2 footer claiming the `covers` bytes before it.
fn fake_lyrics3(covers: usize) -> Vec<u8> {
    format!("{covers:06}LYRICS200").into_bytes()
}

/// An ID3v2.4 footer claiming the `covers` bytes before it, with no header.
fn fake_id3_footer(covers: usize) -> Vec<u8> {
    let size = covers as u32 - 10;
    let mut v = b"3DI\x04\x00\x10".to_vec();
    v.extend([
        (size >> 21 & 0x7F) as u8,
        (size >> 14 & 0x7F) as u8,
        (size >> 7 & 0x7F) as u8,
        (size & 0x7F) as u8,
    ]);
    v
}

fn fakes() -> [fn(usize) -> Vec<u8>; 3] {
    [fake_ape, fake_lyrics3, fake_id3_footer]
}

// ---------- MP3 ----------

fn mp3(lame: &LameOpts, before: &[u8], audio: &[u8], tail: &[u8]) -> Vec<u8> {
    let mut v = id3v2_frames(&[(b"TIT2", id3_text("A title"))]);
    v.extend(before);
    v.extend(lame_frame(lame));
    v.extend(audio);
    v.extend(tail);
    v
}

fn mp3_base(tail: &[u8]) -> Vec<u8> {
    mp3(&LameOpts::default(), &[], &mp3_frames(30, 42), tail)
}

#[test]
fn mp3_fake_tag_footers_dont_hide_audio() {
    let extra = mp3_frames(20, 99);
    for fake in fakes() {
        let mut tail = extra.clone();
        tail.extend(fake(extra.len()));
        assert_ne!(stream(&mp3_base(&tail)), stream(&mp3_base(&[])));
    }
}

#[test]
fn mp3_real_tags_still_dont_count() {
    let tagged = mp3_base(&[apev2("REPLAYGAIN_TRACK_GAIN", "-3.1 dB"), id3v1("x")].concat());
    assert_eq!(stream(&tagged), stream(&mp3_base(&[])));
    // Binary tag data like cover art has stray sync words, which is fine.
    let art = apev2_bytes("Cover Art (Front)", &pseudo_random_bytes(200_000, 3));
    assert_eq!(stream(&mp3_base(&art)), stream(&mp3_base(&[])));
}

#[test]
fn mp3_frames_inside_a_real_tag_are_refused() {
    let tail = apev2_bytes("Cover Art (Front)", &mp3_frames(5, 7));
    assert!(refused(&mp3_base(&tail), Mode::Stream));
}

#[test]
fn mp3_frames_before_the_first_frame_count() {
    // Runs of three frames are too short to be taken for the start of the
    // stream, but players play them.
    let mut prefix = Vec::new();
    for i in 0..10 {
        prefix.extend(mp3_frames(3, 100 + i));
        prefix.push(0);
    }
    let audio = mp3_frames(30, 42);
    let attack = mp3(&LameOpts::default(), &prefix, &audio, &[]);
    assert_ne!(stream(&attack), stream(&mp3_base(&[])));

    // Zero padding a tagger left behind isn't audio, though.
    let padded = mp3(&LameOpts::default(), &[0; 700], &audio, &[]);
    assert_eq!(stream(&padded), stream(&mp3_base(&[])));
}

#[test]
fn mp3_gapless_values_count_whatever_the_xing_flags_say() {
    let opts = |delay| LameOpts {
        extra_flags: 0x8000_0000,
        delay,
        ..Default::default()
    };
    let audio = mp3_frames(30, 42);
    let a = mp3(&opts(100), &[], &audio, &[]);
    let b = mp3(&opts(900), &[], &audio, &[]);
    assert_ne!(stream(&a), stream(&b));
}

#[test]
fn mp3_xing_frame_count_counts_next_to_gapless_values() {
    // FFmpeg uses it to find where the end padding starts.
    let opts = |frames| LameOpts {
        frames,
        ..Default::default()
    };
    let audio = mp3_frames(30, 42);
    let a = mp3(&opts(30), &[], &audio, &[]);
    let b = mp3(&opts(20), &[], &audio, &[]);
    assert_ne!(stream(&a), stream(&b));
}

// ---------- FLAC ----------

/// A FLAC file of 10 frames, and the 30 frames that would carry it on.
fn flac_pieces() -> (Vec<u8>, Vec<Vec<u8>>) {
    let full = pcm(2, 44100, 16, 64 * 40, 5);
    let short = Pcm {
        samples: full.samples[..64 * 10 * 2].to_vec(),
        ..pcm(2, 44100, 16, 0, 5)
    };
    let (_, frames) = flac_parts(&full);
    (flac(&short, FlacOpts::default()), frames[10..].to_vec())
}

#[test]
fn flac_fake_tag_footers_dont_hide_audio() {
    let (file, more) = flac_pieces();
    let extra = more.concat();
    for fake in fakes() {
        let mut x = file.clone();
        x.extend(&extra);
        x.extend(fake(extra.len()));
        assert_ne!(stream(&x), stream(&file));
        assert_ne!(h(&x, Mode::Pcm).ok(), Some(pcm_hash(&file)));
    }
}

#[test]
fn flac_frames_inside_a_real_tag_are_refused() {
    let (file, more) = flac_pieces();
    let mut x = file.clone();
    x.extend(apev2_bytes("Cover Art (Front)", &more[0]));
    assert!(refused(&x, Mode::Stream));
    assert!(refused(&x, Mode::Pcm));

    let mut art = file.clone();
    art.extend(apev2_bytes(
        "Cover Art (Front)",
        &pseudo_random_bytes(200_000, 3),
    ));
    assert_eq!(stream(&art), stream(&file));
    assert_eq!(pcm_hash(&art), pcm_hash(&file));
}

// ---------- WAV ----------

#[test]
fn wav_empty_data_chunk_with_more_after_it_is_refused() {
    let p = pcm(2, 44100, 16, 1000, 1);
    let mut x = wav(&p, WavOpts::default());
    let at = find(&x, b"data");
    x[at + 4..at + 8].copy_from_slice(&0u32.to_le_bytes());
    assert!(refused(&x, Mode::Stream));
    assert!(refused(&x, Mode::Pcm));

    // A WAV with no audio at all is fine.
    let empty = wav(&pcm(2, 44100, 16, 0, 1), WavOpts::default());
    assert!(h(&empty, Mode::Stream).is_ok());
}

#[test]
fn wav_second_fmt_chunk_is_refused() {
    let p = pcm(2, 44100, 16, 1000, 1);
    let fmt = wav(&p, WavOpts::default())[20..36].to_vec();
    let x = wav(
        &p,
        WavOpts {
            before: &[(b"fmt ", &fmt)],
            ..Default::default()
        },
    );
    assert!(refused(&x, Mode::Stream));
    assert!(refused(&x, Mode::Pcm));
}

#[test]
fn wav_second_data_chunk_is_refused() {
    let p = pcm(2, 44100, 16, 1000, 1);
    let x = wav(
        &p,
        WavOpts {
            after: &[(b"LIST", b"junk"), (b"data", &[1, 2, 3, 4])],
            ..Default::default()
        },
    );
    assert!(refused(&x, Mode::Stream));
    assert!(refused(&x, Mode::Pcm));

    // FFmpeg looks for the next one straight after an odd-sized data chunk,
    // without skipping the pad byte.
    let mut odd = wav(&pcm(1, 44100, 8, 3, 1), WavOpts::default());
    odd.pop(); // the pad byte
    odd.extend(b"data");
    odd.extend(4u32.to_le_bytes());
    odd.extend([0x80; 4]);
    assert!(refused(&odd, Mode::Stream));
}

#[test]
fn wav_channel_mask_counts_in_stream_mode() {
    let p = pcm(2, 44100, 16, 1000, 3);
    let with = |mask| {
        wav(
            &p,
            WavOpts {
                extensible: true,
                mask,
                ..Default::default()
            },
        )
    };
    let plain = wav(&p, WavOpts::default());
    // No mask and the usual stereo mask play like a plain header.
    assert_eq!(stream(&with(0)), stream(&plain));
    assert_eq!(stream(&with(0x3)), stream(&plain));
    // Back speakers, or side speakers, don't.
    assert_ne!(stream(&with(0x30)), stream(&plain));
    assert_ne!(stream(&with(0x30)), stream(&with(0x600)));
    // PCM mode compares samples, not where they're played.
    assert_eq!(pcm_hash(&with(0x30)), pcm_hash(&plain));
}

#[test]
fn wav_padding_bits_that_arent_zero_count() {
    let p = pcm(2, 44100, 24, 1000, 4);
    let clean = wav(
        &p,
        WavOpts {
            container: 4,
            extensible: true,
            ..Default::default()
        },
    );
    assert_eq!(pcm_hash(&clean), pcm_hash(&wav(&p, WavOpts::default())));

    // Players decode the whole 32 bits, so if the low byte isn't zero, all
    // 32 bits are the audio.
    let mut dirty = clean.clone();
    let at = find(&dirty, b"data") + 8;
    for s in dirty[at..].chunks_exact_mut(4) {
        s[0] = 1;
    }
    let full = Pcm {
        bits: 32,
        samples: p.samples.iter().map(|&s| (s << 8) | 1).collect(),
        ..pcm(2, 44100, 32, 0, 0)
    };
    assert_ne!(pcm_hash(&dirty), pcm_hash(&clean));
    assert_eq!(pcm_hash(&dirty), pcm_hash(&wav(&full, WavOpts::default())));
}

/// An RF64 version of a plain WAV. `size` goes in the data chunk's own size
/// field; ds64 always has the real one.
fn rf64(plain: &[u8], size: u32) -> Vec<u8> {
    let data = &plain[find(plain, b"data") + 8..];
    let mut ds64 = 0u64.to_le_bytes().to_vec();
    ds64.extend((data.len() as u64).to_le_bytes());
    ds64.extend([0u8; 12]);
    let mut v = b"RF64".to_vec();
    v.extend(0xFFFF_FFFFu32.to_le_bytes());
    v.extend(b"WAVE");
    v.extend(chunk_le(b"ds64", &ds64));
    v.extend(&plain[12..36]); // fmt
    v.extend(b"data");
    v.extend(size.to_le_bytes());
    v.extend(data);
    v
}

#[test]
fn rf64_data_size_comes_from_ds64() {
    let plain = wav(&pcm(2, 44100, 16, 1000, 2), WavOpts::default());
    for size in [0xFFFF_FFFF, 16] {
        assert_eq!(stream(&rf64(&plain, size)), stream(&plain));
        assert_eq!(pcm_hash(&rf64(&plain, size)), pcm_hash(&plain));
    }
    let mut no_ds64 = rf64(&plain, 16);
    no_ds64[12..16].copy_from_slice(b"junk");
    assert!(refused(&no_ds64, Mode::Stream));
}

// ---------- AIFF ----------

#[test]
fn aiff_audio_past_the_frame_count_counts() {
    let long = pcm(2, 44100, 16, 2000, 6);
    let short = Pcm {
        samples: long.samples[..200 * 2].to_vec(),
        ..pcm(2, 44100, 16, 0, 6)
    };
    // The long file, with COMM saying it's only as long as the short one.
    let mut x = aiff(&long, false, &[]);
    let at = find(&x, b"COMM") + 10;
    x[at..at + 4].copy_from_slice(&200u32.to_be_bytes());

    let honest_short = aiff(&short, false, &[]);
    assert_ne!(stream(&x), stream(&honest_short));
    assert_ne!(pcm_hash(&x), pcm_hash(&honest_short));
    // Players ignore the count, so it doesn't count.
    let honest_long = aiff(&long, false, &[]);
    assert_eq!(stream(&x), stream(&honest_long));
    assert_eq!(pcm_hash(&x), pcm_hash(&honest_long));
}

#[test]
fn aiff_second_comm_chunk_is_refused() {
    let p = pcm(2, 44100, 16, 500, 6);
    let plain = aiff(&p, false, &[]);
    let at = find(&plain, b"COMM");
    let comm = plain[at + 8..at + 26].to_vec();

    let before = aiff(&p, false, &[(b"COMM", &comm)]);
    assert!(refused(&before, Mode::Stream));

    // After SSND too: FFmpeg keeps reading and takes the last one.
    let mut after = plain.clone();
    after.extend(chunk_be(b"COMM", &comm));
    let size = (after.len() - 8) as u32;
    after[4..8].copy_from_slice(&size.to_be_bytes());
    assert!(refused(&after, Mode::Stream));
    assert!(refused(&after, Mode::Pcm));
}

#[test]
fn aiff_speaker_layout_counts_in_stream_mode() {
    let p = pcm(2, 44100, 16, 500, 6);
    let mut chan = 0x0001_0000u32.to_be_bytes().to_vec(); // use the bitmap
    chan.extend(0x30u32.to_be_bytes()); // back left, back right
    chan.extend(0u32.to_be_bytes());
    let plain = aiff(&p, false, &[]);
    let routed = aiff(&p, false, &[(b"CHAN", &chan)]);
    assert_ne!(stream(&routed), stream(&plain));
    assert_eq!(pcm_hash(&routed), pcm_hash(&plain));
}

#[test]
fn aiff_padding_bits_that_arent_zero_count() {
    let p = pcm(1, 44100, 12, 500, 7);
    let clean = aiff(&p, false, &[]);
    assert_eq!(pcm_hash(&clean), pcm_hash(&wav(&p, WavOpts::default())));

    let mut dirty = clean.clone();
    let at = find(&dirty, b"SSND") + 16;
    for s in dirty[at..].chunks_exact_mut(2) {
        s[1] |= 1;
    }
    let full = Pcm {
        samples: p.samples.iter().map(|&s| (s << 4) | 1).collect(),
        ..pcm(1, 44100, 16, 0, 0)
    };
    assert_eq!(pcm_hash(&dirty), pcm_hash(&wav(&full, WavOpts::default())));
}
