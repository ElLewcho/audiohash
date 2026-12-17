//! MP4 / M4A: AAC, ALAC and FLAC.

mod common;

use std::time::{Duration, Instant};

use audiohash::{AudioHash, Error, Format, Mode, Options};
use common::*;

fn h(bytes: &[u8], mode: Mode) -> AudioHash {
    audiohash::hash_bytes(bytes, Options::new().mode(mode)).unwrap()
}

fn try_hash(bytes: &[u8], mode: Mode) -> audiohash::Result<AudioHash> {
    audiohash::hash_bytes(bytes, Options::new().mode(mode))
}

#[track_caller]
fn assert_malformed(bytes: &[u8], mode: Mode) {
    let r = try_hash(bytes, mode);
    assert!(matches!(r, Err(Error::Malformed(_))), "{r:?}");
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

// ---------------------------------------------------------------- builders
//
// `common::mp4` only does one well-formed track. The audit findings need more
// than one track, odd handlers, a lying mdhd, hand-written stts and so on.

fn full_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; 4];
    b.extend(body);
    bx(kind, &b)
}

struct Trak {
    /// `None` leaves the `hdlr` box out.
    hdlr: Option<[u8; 4]>,
    entries: Vec<Vec<u8>>,
    /// Overrides the entry count in `stsd`.
    entry_count: Option<u32>,
    samples: Vec<Vec<u8>>,
    timescale: u32,
    /// `(count, delta)`.
    stts: Vec<(u32, u32)>,
    /// Overrides mdhd's duration, which is the stts sum otherwise.
    mdhd_duration: Option<u32>,
    /// `(segment duration in movie timescale, media time)`.
    edits: Vec<(u32, i32)>,
    samples_per_chunk: usize,
    description_index: u32,
}

fn trak(entry: Vec<u8>, samples: Vec<Vec<u8>>, timescale: u32, sample_duration: u32) -> Trak {
    Trak {
        hdlr: Some(*b"soun"),
        entries: vec![entry],
        entry_count: None,
        stts: vec![(samples.len() as u32, sample_duration)],
        samples,
        timescale,
        mdhd_duration: None,
        edits: vec![],
        samples_per_chunk: 5,
        description_index: 1,
    }
}

fn alac_trak(p: &Pcm) -> Trak {
    trak(alac_entry(p, 256), alac_packets(p, 256), p.rate, 256)
}

fn trak_box(t: &Trak, offsets: &[u32]) -> Vec<u8> {
    let length: u64 = t.stts.iter().map(|&(n, d)| n as u64 * d as u64).sum();
    let mut mdhd = vec![0u8; 8];
    mdhd.extend(t.timescale.to_be_bytes());
    mdhd.extend(t.mdhd_duration.unwrap_or(length as u32).to_be_bytes());
    mdhd.extend([0x55, 0xC4, 0, 0]);

    let mut stsd = t
        .entry_count
        .unwrap_or(t.entries.len() as u32)
        .to_be_bytes()
        .to_vec();
    stsd.extend(t.entries.concat());
    let mut stts = (t.stts.len() as u32).to_be_bytes().to_vec();
    for &(n, d) in &t.stts {
        stts.extend(n.to_be_bytes());
        stts.extend(d.to_be_bytes());
    }
    let mut stsc = 1u32.to_be_bytes().to_vec();
    stsc.extend(1u32.to_be_bytes());
    stsc.extend((t.samples_per_chunk as u32).to_be_bytes());
    stsc.extend(t.description_index.to_be_bytes());
    let mut stsz = 0u32.to_be_bytes().to_vec();
    stsz.extend((t.samples.len() as u32).to_be_bytes());
    for s in &t.samples {
        stsz.extend((s.len() as u32).to_be_bytes());
    }
    let mut stco = (offsets.len() as u32).to_be_bytes().to_vec();
    for o in offsets {
        stco.extend(o.to_be_bytes());
    }
    let mut stbl = full_box(b"stsd", &stsd);
    stbl.extend(full_box(b"stts", &stts));
    stbl.extend(full_box(b"stsc", &stsc));
    stbl.extend(full_box(b"stsz", &stsz));
    stbl.extend(full_box(b"stco", &stco));

    let mut minf = full_box(b"smhd", &[0u8; 4]);
    minf.extend(bx(b"stbl", &stbl));
    let mut mdia = full_box(b"mdhd", &mdhd);
    if let Some(kind) = &t.hdlr {
        let mut hdlr = vec![0u8; 4];
        hdlr.extend(kind);
        hdlr.extend([0u8; 13]);
        mdia.extend(full_box(b"hdlr", &hdlr));
    }
    mdia.extend(bx(b"minf", &minf));

    let mut trak = full_box(b"tkhd", &[0u8; 80]);
    if !t.edits.is_empty() {
        let mut elst = (t.edits.len() as u32).to_be_bytes().to_vec();
        for (d, m) in &t.edits {
            elst.extend(d.to_be_bytes());
            elst.extend(m.to_be_bytes());
            elst.extend(0x0001_0000u32.to_be_bytes());
        }
        trak.extend(bx(b"edts", &full_box(b"elst", &elst)));
    }
    trak.extend(bx(b"mdia", &mdia));
    bx(b"trak", &trak)
}

/// ftyp, one mdat with every track's samples in order, then moov. `tweak`
/// gets each track's chunk offsets before they're written.
fn movie_with(
    tracks: &[Trak],
    movie_timescale: u32,
    tweak: impl FnOnce(&mut [Vec<u32>]),
) -> Vec<u8> {
    let ftyp = bx(b"ftyp", b"M4A \0\0\0\0M4A mp42isom");
    let mut at = ftyp.len() as u32 + 8;
    let mut offsets: Vec<Vec<u32>> = Vec::new();
    for t in tracks {
        let mut o = Vec::new();
        for chunk in t.samples.chunks(t.samples_per_chunk) {
            o.push(at);
            at += chunk.iter().map(|s| s.len() as u32).sum::<u32>();
        }
        offsets.push(o);
    }
    tweak(&mut offsets);

    let mut moov = mvhd(movie_timescale, tracks.len() as u32 + 1);
    for (t, o) in tracks.iter().zip(&offsets) {
        moov.extend(trak_box(t, o));
    }
    let mdat: Vec<u8> = tracks.iter().flat_map(|t| t.samples.concat()).collect();
    [ftyp, bx(b"mdat", &mdat), bx(b"moov", &moov)].concat()
}

fn mvhd(timescale: u32, next_track_id: u32) -> Vec<u8> {
    let mut b = vec![0u8; 8];
    b.extend(timescale.to_be_bytes());
    b.extend(0u32.to_be_bytes());
    b.extend([0, 1, 0, 0, 1, 0]);
    b.extend([0u8; 10 + 36 + 24]);
    b.extend(next_track_id.to_be_bytes());
    full_box(b"mvhd", &b)
}

fn movie(tracks: &[Trak]) -> Vec<u8> {
    movie_with(tracks, 1000, |_| {})
}

/// Rewrite the box at `path` (box types from the top level down, through
/// plain container boxes) with `f`, and fix the sizes of the boxes around
/// it. The builders put mdat before moov, so nothing inside moov moves the
/// samples.
fn edit_box(bytes: &[u8], path: &[&[u8; 4]], f: &dyn Fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
    let mut pos = 0;
    while pos + 8 <= bytes.len() {
        let size = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        if &bytes[pos + 4..pos + 8] == path[0] {
            let this = &bytes[pos..pos + size];
            let new = match path {
                [_] => f(this),
                _ => bx(path[0], &edit_box(&this[8..], &path[1..], f)),
            };
            return [&bytes[..pos], &new[..], &bytes[pos + size..]].concat();
        }
        pos += size;
    }
    panic!("no '{}' box", String::from_utf8_lossy(path[0]));
}

/// The box at `path`, twice in a row.
fn twice(bytes: &[u8], path: &[&[u8; 4]]) -> Vec<u8> {
    edit_box(bytes, path, &|b| [b, b].concat())
}

/// `child` added to the end of the box at `parent`.
fn add_child(bytes: &[u8], parent: &[&[u8; 4]], child: &[u8]) -> Vec<u8> {
    edit_box(bytes, parent, &|b| {
        let mut v = [b, child].concat();
        let size = v.len() as u32;
        v[..4].copy_from_slice(&size.to_be_bytes());
        v
    })
}

const STBL: [&[u8; 4]; 5] = [b"moov", b"trak", b"mdia", b"minf", b"stbl"];

fn elst_box(edits: &[(u32, i32)]) -> Vec<u8> {
    let mut b = (edits.len() as u32).to_be_bytes().to_vec();
    for (d, m) in edits {
        b.extend(d.to_be_bytes());
        b.extend(m.to_be_bytes());
        b.extend(0x0001_0000u32.to_be_bytes());
    }
    full_box(b"elst", &b)
}

fn stts_box(runs: &[(u32, u32)]) -> Vec<u8> {
    let mut b = (runs.len() as u32).to_be_bytes().to_vec();
    for (n, d) in runs {
        b.extend(n.to_be_bytes());
        b.extend(d.to_be_bytes());
    }
    full_box(b"stts", &b)
}

#[track_caller]
fn assert_refused_as_twice(bytes: &[u8], mode: Mode) {
    let r = try_hash(bytes, mode);
    assert!(
        matches!(&r, Err(Error::Malformed(m)) if m.contains("two")),
        "{r:?}"
    );
}

// ---------------------------------------------------------------- audit fixes

/// F-03: players go by the sample entry, not the handler, so audio in a
/// `meta` or `text` track (or one with no handler at all) counts.
#[test]
fn audio_track_with_another_handler_counts() {
    let approved = pcm(2, 44100, 16, 256 * 40, 31);
    let other = pcm(2, 44100, 16, 256 * 40, 32);
    let base = movie(&[alac_trak(&approved)]);
    for hdlr in [Some(*b"meta"), Some(*b"text"), None] {
        let mut hidden = alac_trak(&other);
        hidden.hdlr = hdlr;
        let x = movie(&[hidden, alac_trak(&approved)]);
        assert_ne!(stream(&x), stream(&base), "{hdlr:?}");
        // Two audio tracks, so there's no one right answer in PCM mode.
        let r = try_hash(&x, Mode::Pcm);
        assert!(matches!(r, Err(Error::Unsupported(_))), "{hdlr:?}: {r:?}");

        // On its own, it's just an audio track.
        let mut alone = alac_trak(&other);
        alone.hdlr = hdlr;
        assert_eq!(
            h(&movie(&[alone]), Mode::Pcm),
            h(&movie(&[alac_trak(&other)]), Mode::Pcm)
        );
    }

    // An encrypted entry is still audio, whatever the handler.
    let mut enca = alac_trak(&other);
    enca.hdlr = Some(*b"meta");
    enca.entries = vec![sample_entry(b"enca", 2, 16, 44100, b"\0\0\0\0", &[])];
    let r = try_hash(&movie(&[enca, alac_trak(&approved)]), Mode::Stream);
    assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");
}

/// F-03, the other side: a track that isn't audio still doesn't count.
#[test]
fn video_track_still_doesnt_count() {
    let p = pcm(2, 44100, 16, 256 * 40, 31);
    let mut video = trak(
        bx(b"avc1", &[0u8; 78]),
        (0..10).map(|i| pseudo_random_bytes(900, i)).collect(),
        90000,
        3000,
    );
    video.hdlr = Some(*b"vide");
    let with_video = movie(&[video, alac_trak(&p)]);
    let without = movie(&[alac_trak(&p)]);
    assert_eq!(stream(&with_video), stream(&without));
    assert_eq!(h(&with_video, Mode::Pcm), h(&without, Mode::Pcm));
}

/// F-07: an edit that cuts playback short used to look trivial if mdhd's
/// duration was cut to match. Now the stts sum is the media length.
#[test]
fn mdhd_duration_cant_hide_a_truncating_edit() {
    let p = pcm(2, 44100, 16, 256 * 200, 33); // about 1.16 s
    let base = movie(&[alac_trak(&p)]);

    let mut cut = alac_trak(&p);
    cut.edits = vec![(250, 0)]; // play the first 0.25 s, then stop
    cut.mdhd_duration = Some(44100 / 4);
    assert_ne!(stream(&movie(&[cut])), stream(&base));

    // mdhd's duration still doesn't count on its own: a full-length edit is
    // a no-op whatever mdhd says.
    let full_ms = (256 * 200 * 1000 / 44100) as u32 + 1;
    for mdhd in [None, Some(1), Some(44100 / 4), Some(u32::MAX)] {
        let mut t = alac_trak(&p);
        t.edits = vec![(full_ms, 0)];
        t.mdhd_duration = mdhd;
        assert_eq!(stream(&movie(&[t])), stream(&base), "{mdhd:?}");
    }
}

/// F-07, a way round the stts sum: if stts only covers some of the samples,
/// a "full-length" edit can still cut the rest off.
#[test]
fn edit_list_counts_when_stts_doesnt_cover_every_sample() {
    let p = pcm(2, 44100, 16, 256 * 200, 33);
    let mut short_stts = alac_trak(&p);
    short_stts.stts = vec![(10, 256)];
    let no_edit = movie(&[short_stts]);

    let mut edited = alac_trak(&p);
    edited.stts = vec![(10, 256)];
    edited.edits = vec![((10 * 256 * 1000 / 44100) as u32 + 1, 0)];
    assert_ne!(stream(&movie(&[edited])), stream(&no_edit));
}

/// F-07: an edit list with a zero movie or media timescale has no meaning
/// players agree on.
#[test]
fn zero_timescale_with_an_edit_list_is_malformed() {
    let p = pcm(2, 44100, 16, 256 * 40, 33);
    let edited = || {
        let mut t = alac_trak(&p);
        t.edits = vec![(100, 0)];
        t
    };
    assert_malformed(&movie_with(&[edited()], 0, |_| {}), Mode::Stream);
    let mut t = edited();
    t.timescale = 0;
    assert_malformed(&movie(&[t]), Mode::Stream);

    // Without an edit list there's nothing to convert, so that's fine.
    assert_eq!(
        stream(&movie_with(&[alac_trak(&p)], 0, |_| {})),
        stream(&movie(&[alac_trak(&p)]))
    );
}

/// A QuickTime sound description, version 2: the real format lives at bytes
/// 28 to 64 of the entry body, and the version 0 slots hold constants.
fn lpcm_v2_entry(rate: f64, channels: u32, bits: u32, flags: u32) -> Vec<u8> {
    let mut b = vec![0u8; 6];
    b.extend(1u16.to_be_bytes()); // data reference index
    b.extend(2u16.to_be_bytes()); // version
    b.extend([0u8; 6]); // revision, vendor
    b.extend(3u16.to_be_bytes());
    b.extend(16u16.to_be_bytes());
    b.extend(0xFFFEu16.to_be_bytes());
    b.extend(0u16.to_be_bytes());
    b.extend(65536u32.to_be_bytes());
    b.extend(72u32.to_be_bytes()); // size of the struct
    b.extend(rate.to_bits().to_be_bytes());
    b.extend(channels.to_be_bytes());
    b.extend(0x7F00_0000u32.to_be_bytes());
    b.extend(bits.to_be_bytes());
    b.extend(flags.to_be_bytes()); // 1 float, 2 big-endian, 4 signed
    b.extend(4u32.to_be_bytes()); // bytes per packet
    b.extend(1u32.to_be_bytes()); // frames per packet
    bx(b"lpcm", &b)
}

/// A QuickTime sound description, version 1: four more u32s after the
/// version 0 fields.
fn sowt_v1_entry(bytes_per_frame: u32) -> Vec<u8> {
    let mut b = vec![0u8; 6];
    b.extend(1u16.to_be_bytes()); // data reference index
    b.extend(1u16.to_be_bytes()); // version
    b.extend([0u8; 6]); // revision, vendor
    b.extend(2u16.to_be_bytes()); // channels
    b.extend(16u16.to_be_bytes()); // sample size
    b.extend([0u8; 4]); // compression id, packet size
    b.extend((44100u32 << 16).to_be_bytes());
    b.extend(1u32.to_be_bytes()); // samples per packet
    b.extend(2u32.to_be_bytes()); // bytes per packet
    b.extend(bytes_per_frame.to_be_bytes());
    b.extend(2u32.to_be_bytes()); // bytes per sample
    bx(b"sowt", &b)
}

fn pcm_movie(entry: Vec<u8>) -> Vec<u8> {
    let frames: Vec<Vec<u8>> = (0..441).map(|i| pseudo_random_bytes(4, i)).collect();
    movie(&[trak(entry, frames, 44100, 1)])
}

/// F-11: the version 1 and 2 fields hold the real format, so they count.
#[test]
fn quicktime_v1_and_v2_format_fields_count() {
    let v2 = [
        pcm_movie(lpcm_v2_entry(44100.0, 2, 16, 4)), // stereo s16le
        pcm_movie(lpcm_v2_entry(11025.0, 2, 16, 4)), // a quarter of the rate
        pcm_movie(lpcm_v2_entry(44100.0, 2, 16, 6)), // big-endian
        pcm_movie(lpcm_v2_entry(44100.0, 1, 32, 1)), // mono float
    ];
    for (i, a) in v2.iter().enumerate() {
        for b in &v2[i + 1..] {
            assert_ne!(stream(a), stream(b));
        }
    }
    assert_eq!(
        stream(&pcm_movie(lpcm_v2_entry(44100.0, 2, 16, 4))),
        stream(&v2[0])
    );
    assert_ne!(
        stream(&pcm_movie(sowt_v1_entry(4))),
        stream(&pcm_movie(sowt_v1_entry(2)))
    );

    // Version 0 is as it was: its rate still counts.
    let v0 = |rate| pcm_movie(sample_entry(b"sowt", 2, 16, rate, b"\0\0\0\0", &[]));
    assert_ne!(stream(&v0(44100)), stream(&v0(48000)));

    // A v2 description too short to hold its fields is broken.
    let mut cut = lpcm_v2_entry(44100.0, 2, 16, 4);
    cut.truncate(cut.len() - 8);
    let size = cut.len() as u32;
    cut[..4].copy_from_slice(&size.to_be_bytes());
    assert_malformed(&pcm_movie(cut), Mode::Stream);
}

/// One track whose `n` chunk offsets all point at `data`, the only thing in
/// mdat, read as `sample_size`-byte samples. From the audit (F-12).
fn repeated_chunks(entry: Vec<u8>, data: &[u8], sample_size: u32, n: u32, delta: u32) -> Vec<u8> {
    let per = data.len() as u32 / sample_size;
    let ftyp = bx(b"ftyp", b"M4A \0\0\0\0M4A mp42isom");
    let data_at = ftyp.len() as u32 + 8;
    let mdat = bx(b"mdat", data);

    let mut stsd = 1u32.to_be_bytes().to_vec();
    stsd.extend(entry);
    let mut stts = 1u32.to_be_bytes().to_vec();
    stts.extend((n * per).to_be_bytes());
    stts.extend(delta.to_be_bytes());
    let mut stsc = 1u32.to_be_bytes().to_vec();
    stsc.extend(1u32.to_be_bytes());
    stsc.extend(per.to_be_bytes());
    stsc.extend(1u32.to_be_bytes());
    let mut stsz = sample_size.to_be_bytes().to_vec();
    stsz.extend((n * per).to_be_bytes());
    let mut stco = n.to_be_bytes().to_vec();
    for _ in 0..n {
        stco.extend(data_at.to_be_bytes());
    }
    let mut stbl = full_box(b"stsd", &stsd);
    stbl.extend(full_box(b"stts", &stts));
    stbl.extend(full_box(b"stsc", &stsc));
    stbl.extend(full_box(b"stsz", &stsz));
    stbl.extend(full_box(b"stco", &stco));
    let mut minf = full_box(b"smhd", &[0u8; 4]);
    minf.extend(bx(b"stbl", &stbl));
    let mut mdhd = vec![0u8; 8];
    mdhd.extend(44100u32.to_be_bytes());
    mdhd.extend(0u32.to_be_bytes());
    mdhd.extend([0x55, 0xC4, 0, 0]);
    let mut hdlr = vec![0u8; 4];
    hdlr.extend(b"soun");
    hdlr.extend([0u8; 13]);
    let mut mdia = full_box(b"mdhd", &mdhd);
    mdia.extend(full_box(b"hdlr", &hdlr));
    mdia.extend(bx(b"minf", &minf));
    let mut trak = full_box(b"tkhd", &[0u8; 80]);
    trak.extend(bx(b"mdia", &mdia));
    let mut mvhd = vec![0u8; 8];
    mvhd.extend(1000u32.to_be_bytes());
    mvhd.extend(0u32.to_be_bytes());
    mvhd.extend([0, 1, 0, 0, 1, 0]);
    mvhd.extend([0u8; 10 + 36 + 24]);
    mvhd.extend(2u32.to_be_bytes());
    let mut moov = full_box(b"mvhd", &mvhd);
    moov.extend(bx(b"trak", &trak));
    [ftyp, mdat, bx(b"moov", &moov)].concat()
}

/// The quickest of three runs of `f`, so a busy machine can't fail a timing
/// check.
fn quickest(mut f: impl FnMut()) -> Duration {
    (0..3)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .min()
        .unwrap()
}

/// F-12: the audit's 977 KiB file had us hash 62.5 GB (32 s in release).
#[test]
fn chunks_reusing_the_same_bytes_fail_fast() {
    let aac = aac_entry(128_000, 1, false, b"\0\0\0\0");
    let f = repeated_chunks(aac, &vec![0x5A; 500_000], 1000, 125_000, 1024);
    assert!(f.len() < 1 << 20);
    let took = quickest(|| assert_malformed(&f, Mode::Stream));
    assert!(took < Duration::from_millis(500), "{took:?}");

    // The same through PCM mode, where every repeat used to get decoded:
    // 20,000 offsets to one ALAC packet took 2.5 s.
    let p = pcm(2, 44100, 16, 4096, 3);
    let packet = alac_packets(&p, 4096).remove(0);
    let f = repeated_chunks(
        alac_entry(&p, 4096),
        &packet,
        packet.len() as u32,
        20_000,
        4096,
    );
    let took = quickest(|| assert_malformed(&f, Mode::Pcm));
    assert!(took < Duration::from_millis(500), "{took:?}");
}

/// F-12: chunks that overlap at all are refused, in one track or across
/// tracks, even when the total fits in the file.
#[test]
fn overlapping_chunks_are_malformed() {
    let p = pcm(2, 44100, 16, 256 * 40, 35);
    let one_byte_back = movie_with(&[alac_trak(&p)], 1000, |o| o[0][1] -= 1);
    assert_malformed(&one_byte_back, Mode::Stream);
    assert_malformed(&one_byte_back, Mode::Pcm);

    // Two tracks, the second pointed at the first one's bytes. Its own copy
    // is still in mdat, so the total isn't bigger than the file.
    let shared = movie_with(&[alac_trak(&p), alac_trak(&p)], 1000, |o| {
        o[1] = o[0].clone()
    });
    assert_malformed(&shared, Mode::Stream);

    // Two tracks with their own bytes are fine.
    let q = pcm(2, 44100, 16, 256 * 40, 36);
    let two = movie(&[alac_trak(&p), alac_trak(&q)]);
    assert_ne!(stream(&two), stream(&movie(&[alac_trak(&p)])));
}

/// F-15: stts is the timeline the edit list is measured on, so it counts
/// when there's an edit list that isn't a no-op.
#[test]
fn stts_counts_under_an_edit_list() {
    let p = pcm(2, 44100, 16, 256 * 200, 34);
    let make = |stts: Vec<(u32, u32)>, edits: Vec<(u32, i32)>| {
        let mut t = alac_trak(&p);
        t.stts = stts;
        t.edits = edits;
        movie(&[t])
    };
    // Skip 2112 ticks and play 500 ms: with 1024-tick packets that starts
    // somewhere else entirely.
    assert_ne!(
        stream(&make(vec![(200, 256)], vec![(500, 2112)])),
        stream(&make(vec![(200, 1024)], vec![(500, 2112)]))
    );

    // With no edit list the timing doesn't change what's played, so a remux
    // that rewrites it (like the last sample's duration) doesn't count.
    let plain = stream(&make(vec![(200, 256)], vec![]));
    assert_eq!(plain, stream(&make(vec![(200, 1024)], vec![])));
    assert_eq!(plain, stream(&make(vec![(199, 256), (1, 100)], vec![])));
}

/// F-15: the same timing split into runs differently is the same timing.
#[test]
fn stts_run_splits_dont_count() {
    let p = pcm(2, 44100, 16, 256 * 200, 34);
    let make = |stts: Vec<(u32, u32)>| {
        let mut t = alac_trak(&p);
        t.stts = stts;
        t.edits = vec![(500, 2112)];
        movie(&[t])
    };
    let one_run = make(vec![(200, 256)]);
    for split in [
        vec![(50, 256), (150, 256)],
        vec![(0, 999), (50, 256), (0, 1024), (149, 256), (1, 256)],
    ] {
        let other = make(split);
        assert_ne!(one_run, other);
        assert_eq!(stream(&one_run), stream(&other));
    }
    // A run that really does change the timing still counts.
    assert_ne!(stream(&one_run), stream(&make(vec![(199, 256), (1, 255)])));
}

/// F-17: a second sample description could be switched to per chunk, and
/// only the first one would be hashed.
#[test]
fn more_than_one_sample_description_is_malformed() {
    let p = pcm(2, 44100, 16, 256 * 40, 37);
    let other = pcm(2, 48000, 16, 256 * 40, 37);

    let mut two = alac_trak(&p);
    two.entries.push(alac_entry(&other, 256));
    assert_malformed(&movie(&[two]), Mode::Stream);

    // Either way round the count and the boxes disagree, it's broken.
    for count in [0, 2] {
        let mut t = alac_trak(&p);
        t.entry_count = Some(count);
        assert_malformed(&movie(&[t]), Mode::Stream);
    }
    let mut hidden = alac_trak(&p);
    hidden.entries.push(alac_entry(&other, 256));
    hidden.entry_count = Some(1);
    assert_malformed(&movie(&[hidden]), Mode::Stream);

    // stsc pointing anywhere but the first (and only) description.
    for index in [0, 2] {
        let mut t = alac_trak(&p);
        t.description_index = index;
        let f = movie(&[t]);
        assert_malformed(&f, Mode::Stream);
        assert_malformed(&f, Mode::Pcm);
    }
}

/// An `mp4a` entry, QuickTime style: version 1, with `esds` inside `wave`.
fn quicktime_aac_entry(wave: &[u8], extra: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; 6];
    b.extend(1u16.to_be_bytes()); // data reference index
    b.extend(1u16.to_be_bytes()); // version
    b.extend([0u8; 6]); // revision, vendor
    b.extend(2u16.to_be_bytes());
    b.extend(16u16.to_be_bytes());
    b.extend(0xFFFEu16.to_be_bytes()); // compression id
    b.extend([0u8; 2]);
    b.extend((44100u32 << 16).to_be_bytes());
    b.extend(1024u32.to_be_bytes()); // samples per packet
    b.extend([0u8; 12]);
    b.extend(bx(b"wave", wave));
    b.extend(extra);
    bx(b"mp4a", &b)
}

/// The inside of a `wave` box, with `esds_count` copies of the same `esds`.
fn wave_with(esds_count: usize) -> Vec<u8> {
    let mut w = bx(b"frma", b"mp4a");
    w.extend(bx(b"mp4a", &[0u8; 4]));
    for _ in 0..esds_count {
        w.extend(esds(&[0x12, 0x10], 128_000, 1));
    }
    w.extend([0u8; 8]); // terminator
    w
}

/// F-17: a second codec config box would be ignored by us and used by
/// FFmpeg, where the last one wins.
#[test]
fn second_codec_config_box_is_malformed() {
    let aac_movie = |entry: Vec<u8>| movie(&[trak(entry, aac_samples(20, 1), 44100, 1024)]);

    // The QuickTime layout on its own is fine, and it's the same AAC.
    let qt = aac_movie(quicktime_aac_entry(&wave_with(1), &[]));
    assert_eq!(
        stream(&qt),
        stream(&aac_movie(aac_entry(128_000, 1, false, b"\0\0\0\0")))
    );

    let mut two_esds = esds(&[0x12, 0x10], 128_000, 1);
    two_esds.extend(esds(&[0x12, 0x08], 128_000, 1));
    let cases = [
        // Two esds side by side.
        sample_entry(b"mp4a", 2, 16, 44100, b"\0\0\0\0", &two_esds),
        // Two inside wave.
        quicktime_aac_entry(&wave_with(2), &[]),
        // One inside wave and one next to it.
        quicktime_aac_entry(&wave_with(1), &esds(&[0x12, 0x08], 128_000, 1)),
        // Two wave boxes.
        quicktime_aac_entry(&wave_with(1), &bx(b"wave", &wave_with(1))),
    ];
    for entry in cases {
        assert_malformed(&aac_movie(entry), Mode::Stream);
    }

    // The same for ALAC, in both modes.
    let p = pcm(2, 44100, 16, 256 * 40, 38);
    let mut cookie = vec![0u8; 4];
    cookie.extend(alac_cookie(&p, 256));
    let mut children = bx(b"alac", &cookie);
    children.extend(bx(b"alac", &cookie));
    let entry = sample_entry(b"alac", 2, 16, 44100, b"appl", &children);
    let f = movie(&[trak(entry, alac_packets(&p, 256), 44100, 256)]);
    assert_malformed(&f, Mode::Stream);
    assert_malformed(&f, Mode::Pcm);

    // And for chan.
    let mut two_chans = bx(b"alac", &cookie);
    two_chans.extend(chan(STEREO));
    two_chans.extend(chan(STEREO));
    let entry = sample_entry(b"alac", 2, 16, 44100, b"appl", &two_chans);
    let f = movie(&[trak(entry, alac_packets(&p, 256), 44100, 256)]);
    assert_malformed(&f, Mode::Stream);
}

/// Core Audio layout tags are the layout number in the top 16 bits and the
/// channel count in the bottom 16: 101 is stereo, 102 stereo headphones.
const STEREO: u32 = (101 << 16) | 2;
const HEADPHONES: u32 = (102 << 16) | 2;

/// A `chan` box with a layout tag and no channel descriptions.
fn chan(tag: u32) -> Vec<u8> {
    let mut b = tag.to_be_bytes().to_vec();
    b.extend(0u32.to_be_bytes()); // channel bitmap
    b.extend(0u32.to_be_bytes()); // number of descriptions
    full_box(b"chan", &b)
}

/// The speaker layout counts in stream mode, like the WAV channel mask and
/// AIFF's CHAN chunk. PCM mode compares samples, not speakers.
#[test]
fn channel_layout_counts() {
    let p = pcm(2, 44100, 16, 256 * 40, 39);
    let alac_with = |extra: &[u8]| {
        let mut cookie = vec![0u8; 4];
        cookie.extend(alac_cookie(&p, 256));
        let mut children = bx(b"alac", &cookie);
        children.extend(extra);
        let entry = sample_entry(b"alac", 2, 16, 44100, b"appl", &children);
        movie(&[trak(entry, alac_packets(&p, 256), 44100, 256)])
    };
    let none = alac_with(&[]);
    let stereo = alac_with(&chan(STEREO));
    let headphones = alac_with(&chan(HEADPHONES));
    assert_ne!(stream(&none), stream(&stereo));
    assert_ne!(stream(&stereo), stream(&headphones));
    assert_eq!(h(&none, Mode::Pcm), h(&stereo, Mode::Pcm));
    assert_eq!(h(&stereo, Mode::Pcm), h(&headphones, Mode::Pcm));

    // AAC, with chan inside a QuickTime wave box.
    let aac_movie = |entry: Vec<u8>| movie(&[trak(entry, aac_samples(20, 1), 44100, 1024)]);
    let mut wave = bx(b"frma", b"mp4a");
    wave.extend(bx(b"mp4a", &[0u8; 4]));
    wave.extend(esds(&[0x12, 0x10], 128_000, 1));
    wave.extend(chan(STEREO));
    wave.extend([0u8; 8]); // terminator
    assert_ne!(
        stream(&aac_movie(quicktime_aac_entry(&wave, &[]))),
        stream(&aac_movie(quicktime_aac_entry(&wave_with(1), &[])))
    );
}

// ---------------------------------------------------------------- grade fixes

/// symphonia reads a bare QuickTime `wave` box as an audio sample entry and
/// plays it as the default track, whatever the handler says.
#[test]
fn wave_sample_entry_counts_as_audio() {
    let approved = pcm(2, 44100, 16, 256 * 40, 65);
    let base = movie(&[alac_trak(&approved)]);
    let inner = bx(b"wave", &esds(&[0x12, 0x10], 128_000, 1));
    let entry = sample_entry(b"wave", 2, 16, 44100, b"\0\0\0\0", &inner);
    let mut hidden = trak(entry, aac_samples(40, 5), 44100, 1024);
    hidden.hdlr = Some(*b"meta");
    let x = movie(&[hidden, alac_trak(&approved)]);
    assert_ne!(stream(&x), stream(&base));
    // Two audio tracks, so there's no one right answer in PCM mode.
    let r = try_hash(&x, Mode::Pcm);
    assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");

    // FFmpeg reads `ms` plus a WAV format tag as audio (0x55 is MP3)...
    let mp3 = sample_entry(b"ms\0\x55", 2, 16, 44100, b"\0\0\0\0", &[]);
    let mut mp3 = trak(mp3, aac_samples(40, 6), 44100, 1152);
    mp3.hdlr = Some(*b"meta");
    assert_ne!(stream(&movie(&[mp3, alac_trak(&approved)])), stream(&base));

    // ...unless the handler says video, which keeps TechSmith's TSCC out.
    let mut tscc = trak(bx(b"TSCC", &[0u8; 78]), aac_samples(10, 7), 600, 20);
    tscc.hdlr = Some(*b"vide");
    assert_eq!(stream(&movie(&[tscc, alac_trak(&approved)])), stream(&base));
}

/// mp4parse and FFmpeg use the last elst they find and we used the first, so
/// a second one could cut playback short behind a no-op first one.
#[test]
fn second_edit_list_is_malformed() {
    let p = pcm(2, 44100, 16, 256 * 200, 61); // about 1.16 s
    let mut t = alac_trak(&p);
    t.edits = vec![(1162, 0)]; // the whole track, so a no-op
    let f = movie(&[t]);
    assert_eq!(stream(&f), stream(&movie(&[alac_trak(&p)])));

    let cut = elst_box(&[(250, 0)]);
    let in_same_edts = add_child(&f, &[b"moov", b"trak", b"edts"], &cut);
    let in_another_edts = add_child(&f, &[b"moov", b"trak"], &bx(b"edts", &cut));
    for x in [in_same_edts, in_another_edts] {
        assert_refused_as_twice(&x, Mode::Stream);
        assert_refused_as_twice(&x, Mode::Pcm);
    }
}

/// FFmpeg moves samples by their ctts offsets before cutting them to the
/// edit list, and symphonia doesn't, so offsets under an edit list are an
/// error. All-zero offsets, or offsets with no edit list, don't move what's
/// played.
#[test]
fn composition_offsets_under_an_edit_list_are_malformed() {
    let p = pcm(2, 44100, 16, 256 * 200, 63);
    let ctts = |offset: u32| {
        let mut body = 1u32.to_be_bytes().to_vec();
        body.extend(200u32.to_be_bytes());
        body.extend(offset.to_be_bytes());
        full_box(b"ctts", &body)
    };
    let stbl: &[&[u8; 4]] = &[b"moov", b"trak", b"mdia", b"minf", b"stbl"];
    let plain = movie(&[alac_trak(&p)]);
    let mut t = alac_trak(&p);
    t.edits = vec![(1000, 1024)];
    let edited = movie(&[t]);

    assert_eq!(
        stream(&add_child(&plain, stbl, &ctts(4096))),
        stream(&plain)
    );
    assert_eq!(stream(&add_child(&edited, stbl, &ctts(0))), stream(&edited));
    let moved = add_child(&edited, stbl, &ctts(4096));
    for mode in [Mode::Stream, Mode::Pcm] {
        let r = try_hash(&moved, mode);
        assert!(matches!(r, Err(Error::Malformed(_))), "{mode:?}: {r:?}");
    }
}

/// The same with mvhd: a timescale of 1 in the first makes the edit a no-op,
/// and the 1000 in the second makes it 0.25 s.
#[test]
fn second_mvhd_is_malformed() {
    let p = pcm(2, 44100, 16, 256 * 200, 62);
    let mut t = alac_trak(&p);
    t.edits = vec![(250, 0)];
    let f = movie_with(&[t], 1, |_| {});
    assert_eq!(stream(&f), stream(&movie(&[alac_trak(&p)])));
    assert_refused_as_twice(&add_child(&f, &[b"moov"], &mvhd(1000, 2)), Mode::Stream);
}

/// symphonia plays a second stsz and stts pair, which here lists half the
/// samples, and mp4parse reads a second stts.
#[test]
fn second_sample_table_is_malformed() {
    let p = pcm(2, 44100, 16, 256 * 40, 64);
    let f = movie(&[alac_trak(&p)]);
    let packets = alac_packets(&p, 256);
    let mut sizes = 0u32.to_be_bytes().to_vec();
    sizes.extend(20u32.to_be_bytes());
    for s in &packets[..20] {
        sizes.extend((s.len() as u32).to_be_bytes());
    }
    let half_stsz = add_child(&f, &STBL, &full_box(b"stsz", &sizes));
    let half = add_child(&half_stsz, &STBL, &stts_box(&[(20, 256)]));
    for x in [half_stsz, half] {
        assert_refused_as_twice(&x, Mode::Stream);
        assert_refused_as_twice(&x, Mode::Pcm);
    }

    // A second stts on its own, under an edit list where it matters.
    let mut t = alac_trak(&p);
    t.edits = vec![(100, 2112)];
    let edited = movie(&[t]);
    let x = add_child(&edited, &STBL, &stts_box(&[(40, 1024)]));
    assert_refused_as_twice(&x, Mode::Stream);
}

/// Every box we read, or a player reads, is refused when it's there twice,
/// at every level from the top down to the sample tables.
#[test]
fn any_single_box_twice_is_malformed() {
    let p = pcm(2, 44100, 16, 256 * 40, 66);
    let mut t = alac_trak(&p);
    t.edits = vec![(100, 2112)];
    let f = movie(&[t]);
    assert!(try_hash(&f, Mode::Stream).is_ok());

    let above_stbl: [&[&[u8; 4]]; 11] = [
        &[b"ftyp"],
        &[b"moov"],
        &[b"moov", b"mvhd"],
        &[b"moov", b"trak", b"tkhd"],
        &[b"moov", b"trak", b"edts"],
        &[b"moov", b"trak", b"edts", b"elst"],
        &[b"moov", b"trak", b"mdia"],
        &[b"moov", b"trak", b"mdia", b"mdhd"],
        &[b"moov", b"trak", b"mdia", b"hdlr"],
        &[b"moov", b"trak", b"mdia", b"minf"],
        &STBL,
    ];
    let mut paths: Vec<Vec<&[u8; 4]>> = above_stbl.iter().map(|p| p.to_vec()).collect();
    for kind in [b"stsd", b"stts", b"stsc", b"stsz", b"stco"] {
        paths.push([STBL.as_slice(), &[kind]].concat());
    }
    for path in &paths {
        let x = twice(&f, path);
        assert_refused_as_twice(&x, Mode::Stream);
        assert_refused_as_twice(&x, Mode::Pcm);
    }

    // We don't read ctts, but players time samples with it. One's fine.
    let ctts = full_box(b"ctts", &[0, 0, 0, 1, 0, 0, 0, 40, 0, 0, 0, 0]);
    let with_ctts = add_child(&f, &STBL, &ctts);
    assert_eq!(stream(&with_ctts), stream(&f));
    assert_refused_as_twice(&add_child(&with_ctts, &STBL, &ctts), Mode::Stream);

    // stz2 and co64 are the other ways of writing stsz and stco.
    let stz2 = full_box(b"stz2", &[0, 0, 0, 8, 0, 0, 0, 0]);
    let co64 = full_box(b"co64", &0u32.to_be_bytes());
    for extra in [stz2, co64] {
        assert_refused_as_twice(&add_child(&f, &STBL, &extra), Mode::Stream);
    }
}

/// Boxes that are allowed to repeat still can, and a QuickTime data handler
/// in minf isn't a second media handler.
#[test]
fn repeatable_boxes_still_hash() {
    let p = pcm(2, 44100, 16, 256 * 40, 67);
    let f = movie(&[alac_trak(&p)]);
    let free = bx(b"free", &[0u8; 16]);
    let mut g = add_child(&f, &[b"moov"], &free);
    g = add_child(&g, &[b"moov"], &bx(b"skip", &[0u8; 4]));
    g = add_child(&g, &[b"moov"], &free);
    g = add_child(
        &g,
        &[b"moov", b"trak"],
        &bx(b"udta", &[free.clone(), free.clone()].concat()),
    );
    g = add_child(&g, &STBL, &free);
    g = add_child(&g, &STBL, &free);
    let mut dhlr = b"dhlralis".to_vec();
    dhlr.extend([0u8; 13]);
    g = add_child(
        &g,
        &[b"moov", b"trak", b"mdia", b"minf"],
        &full_box(b"hdlr", &[[0u8; 4].as_slice(), &dhlr].concat()),
    );
    g.extend(bx(b"mdat", &[0u8; 8]));
    g.extend(&free);
    g.extend(&free);
    assert_eq!(stream(&g), stream(&f));
    assert_eq!(h(&g, Mode::Pcm), h(&f, Mode::Pcm));
}
