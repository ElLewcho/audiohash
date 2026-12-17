//! MP3 regression table: what should and shouldn't change the stream hash.

mod common;

use audiohash::{AudioHash, Error, Options};
use common::*;

fn stream(b: &[u8]) -> AudioHash {
    audiohash::hash_bytes(b, Options::new()).unwrap()
}

type Frames = Vec<(&'static [u8; 4], Vec<u8>)>;

fn base_tags() -> Frames {
    vec![
        (b"TIT2", id3_text("Original title")),
        (b"TPE1", id3_text("Some Artist")),
        (b"APIC", id3_apic(&pseudo_random_bytes(3000, 1))),
    ]
}

/// ID3v2, LAME info frame, audio, then whatever goes on the end.
fn track(tags: &Frames, lame: &LameOpts, audio: &[u8], tail: &[u8]) -> Vec<u8> {
    let mut v = id3v2_frames(tags);
    v.extend(lame_frame(lame));
    v.extend(audio);
    v.extend(tail);
    v
}

fn audio() -> Vec<u8> {
    mp3_frames(30, 42)
}

fn base() -> Vec<u8> {
    track(
        &base_tags(),
        &LameOpts::default(),
        &audio(),
        &id3v1("Original title"),
    )
}

// ---------- the table ----------

#[test]
fn change_id3_artwork_same() {
    let mut tags = base_tags();
    tags[2].1 = id3_apic(&pseudo_random_bytes(5000, 2));
    let other = track(
        &tags,
        &LameOpts::default(),
        &audio(),
        &id3v1("Original title"),
    );
    assert_ne!(base(), other);
    assert_eq!(stream(&base()), stream(&other));
}

#[test]
fn change_artist_or_title_same() {
    let tags = vec![
        (
            b"TIT2",
            id3_text("A different title, much longer than before"),
        ),
        (b"TPE1", id3_text("Someone Else")),
        base_tags().remove(2),
    ];
    let other = track(&tags, &LameOpts::default(), &audio(), &id3v1("Another"));
    assert_eq!(stream(&base()), stream(&other));
}

#[test]
fn add_replaygain_metadata_same() {
    // As ID3v2 TXXX frames (foobar2000, beets, loudgain).
    let mut tags = base_tags();
    tags.push((b"TXXX", id3_txxx("REPLAYGAIN_TRACK_GAIN", "-6.54 dB")));
    tags.push((b"TXXX", id3_txxx("REPLAYGAIN_TRACK_PEAK", "0.988")));
    let txxx = track(&tags, &LameOpts::default(), &audio(), &[]);
    assert_eq!(stream(&base()), stream(&txxx));

    // As an APE tag (mp3gain's default).
    let mut tail = apev2("REPLAYGAIN_TRACK_GAIN", "-6.54 dB");
    tail.extend(id3v1("Original title"));
    let ape = track(&base_tags(), &LameOpts::default(), &audio(), &tail);
    assert_eq!(stream(&base()), stream(&ape));

    // In the LAME tag's own gain field, with its CRC updated.
    let lame = LameOpts {
        replaygain: 0x2C5A,
        ..Default::default()
    };
    let in_tag = track(&base_tags(), &lame, &audio(), &id3v1("Original title"));
    assert_ne!(base(), in_tag);
    assert_eq!(stream(&base()), stream(&in_tag));
}

#[test]
fn rebuild_xing_seek_table_same() {
    let toc = |seed| {
        let mut t = [0u8; 100];
        t.copy_from_slice(&pseudo_random_bytes(100, seed));
        t.sort();
        t
    };
    let a = track(
        &base_tags(),
        &LameOpts {
            toc: Some(toc(1)),
            ..Default::default()
        },
        &audio(),
        &[],
    );
    let b = track(
        &base_tags(),
        &LameOpts {
            toc: Some(toc(2)),
            ..Default::default()
        },
        &audio(),
        &[],
    );
    assert_ne!(a, b);
    assert_eq!(stream(&a), stream(&b));
    // Dropping the table moves the LAME tag 100 bytes; still the same.
    assert_eq!(stream(&a), stream(&base()));
}

#[test]
fn change_lame_encoder_padding_different() {
    let other = track(
        &base_tags(),
        &LameOpts {
            padding: 1001,
            ..Default::default()
        },
        &audio(),
        &id3v1("Original title"),
    );
    assert_ne!(stream(&base()), stream(&other));
}

#[test]
fn change_lame_encoder_delay_different() {
    let other = track(
        &base_tags(),
        &LameOpts {
            delay: 1105,
            ..Default::default()
        },
        &audio(),
        &id3v1("Original title"),
    );
    assert_ne!(stream(&base()), stream(&other));
}

#[test]
fn modify_encoded_audio_different() {
    let mut a = audio();
    a[MP3_FRAME * 12 + 200] ^= 0x10;
    let other = track(
        &base_tags(),
        &LameOpts::default(),
        &a,
        &id3v1("Original title"),
    );
    assert_ne!(stream(&base()), stream(&other));
}

#[test]
fn apply_mp3gain_directly_different() {
    // mp3gain changes global_gain in every frame, and leaves an undo record
    // in an APE tag.
    let mut a = audio();
    mp3gain_apply(&mut a, 0, 2);
    let mut tail = apev2("MP3GAIN_UNDO", "+002,+002,N");
    tail.extend(id3v1("Original title"));
    let gained = track(&base_tags(), &LameOpts::default(), &a, &tail);
    assert_ne!(stream(&base()), stream(&gained));

    // The undo record on its own is just a tag.
    let undo_only = track(&base_tags(), &LameOpts::default(), &audio(), &tail);
    assert_eq!(stream(&base()), stream(&undo_only));
}

// ---------- the review's other points ----------

#[test]
fn old_lame_versions_gapless_values_still_count() {
    // LAME before 3.90 didn't write gapless values, but FFmpeg and symphonia
    // read the same bytes as if it had and trim the audio by them, so they
    // change what comes out.
    let old = |delay| LameOpts {
        encoder: *b"LAME3.88b",
        delay,
        ..Default::default()
    };
    let a = track(&base_tags(), &old(100), &audio(), &[]);
    let b = track(&base_tags(), &old(900), &audio(), &[]);
    assert_ne!(stream(&a), stream(&b));
}

#[test]
fn unknown_encoder_signatures_are_ignored() {
    let junk = |delay| LameOpts {
        encoder: *b"Junk1.234",
        delay,
        ..Default::default()
    };
    let a = track(&base_tags(), &junk(100), &audio(), &[]);
    let b = track(&base_tags(), &junk(900), &audio(), &[]);
    assert_eq!(stream(&a), stream(&b));
}

#[test]
fn ffmpeg_lavc_tags_count() {
    let lavc = |delay| LameOpts {
        encoder: *b"Lavc60.31",
        delay,
        ..Default::default()
    };
    let a = track(&base_tags(), &lavc(1105), &audio(), &[]);
    let b = track(&base_tags(), &lavc(1106), &audio(), &[]);
    assert_ne!(stream(&a), stream(&b));
}

#[test]
fn layer_ii_frames_are_never_info_frames() {
    // The first Layer II frame has "Xing" where Layer III would keep it, but
    // it's audio: changing bytes after the marker must change the hash.
    let a = mp2_frames(20, 3);
    let mut b = a.clone();
    b[4 + 60] ^= 1;
    assert_ne!(stream(&a), stream(&b));
    // And it isn't dropped from the hash like an info frame would be.
    assert_ne!(stream(&a), stream(&a[MP3_FRAME..]));
}

#[test]
fn truncated_stream_still_hashes() {
    let full = base();
    let cut = &full[..full.len() - 128 - MP3_FRAME / 2]; // drop ID3v1, cut a frame in half
    let h = audiohash::hash_bytes(cut, Options::new()).unwrap();
    assert_ne!(h, stream(&full));
}

#[test]
fn two_sync_words_pointing_at_each_other_arent_enough() {
    // Two plausible headers in a row, then rubbish: not an MP3.
    let mut junk = mp3_frames(2, 9);
    junk.extend(pseudo_random_bytes(5000, 10).iter().map(|b| b & 0x7F));
    let r = audiohash::hash_bytes(&junk, Options::new());
    assert!(matches!(r, Err(Error::UnknownFormat)), "{r:?}");
}

#[test]
fn free_format_is_reported_clearly() {
    let mut v = vec![0xFF, 0xFB, 0x00, 0x00];
    v.extend(pseudo_random_bytes(2000, 1).iter().map(|b| b & 0x7F));
    let r = audiohash::hash_bytes(&v, Options::new());
    assert!(
        matches!(&r, Err(Error::Unsupported(m)) if m.contains("free-format")),
        "{r:?}"
    );
}

#[test]
fn junk_between_tag_and_first_frame_is_skipped() {
    let mut v = id3v2_frames(&base_tags());
    v.extend([0u8; 300]); // padding some taggers leave outside the tag
    v.extend(lame_frame(&LameOpts::default()));
    v.extend(audio());
    let plain = track(&base_tags(), &LameOpts::default(), &audio(), &[]);
    assert_eq!(stream(&v), stream(&plain));
}
