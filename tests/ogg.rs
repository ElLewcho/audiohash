//! Ogg Vorbis, Opus and FLAC.

mod common;

use audiohash::{AudioHash, Error, Format, Mode, Options};
use common::*;

fn h(bytes: &[u8], mode: Mode) -> AudioHash {
    audiohash::hash_bytes(bytes, Options::new().mode(mode)).unwrap()
}

fn stream(bytes: &[u8]) -> AudioHash {
    h(bytes, Mode::Stream)
}

fn vorbis(comment: &str, max_body: usize) -> Vec<u8> {
    ogg_bytes(&ogg_stream(7, &vorbis_packets(60, 1, comment), 2, max_body))
}

#[test]
fn vorbis_comment_edit_same() {
    let a = vorbis("Title one", 4000);
    let b = vorbis("A much longer title that pushes everything along", 4000);
    assert_ne!(a, b);
    assert_eq!(stream(&a), stream(&b));
    assert_eq!(stream(&a).format(), Some(Format::Ogg));
}

#[test]
fn vorbis_repaginated_same() {
    // Same packets, split into pages differently (a tag editor that rewrites
    // the whole file does this).
    let a = vorbis("Title", 4000);
    let b = vorbis("Title", 700);
    assert_ne!(a, b);
    assert_eq!(stream(&a), stream(&b));
}

#[test]
fn vorbis_audio_change_different() {
    let mut packets = vorbis_packets(60, 1, "Title");
    packets[30].0[10] ^= 1;
    let b = ogg_bytes(&ogg_stream(7, &packets, 2, 4000));
    assert_ne!(stream(&vorbis("Title", 4000)), stream(&b));
}

#[test]
fn vorbis_end_trim_counts() {
    // The last granule position is where playback stops.
    let mut packets = vorbis_packets(60, 1, "Title");
    packets.last_mut().unwrap().1 -= 300;
    let b = ogg_bytes(&ogg_stream(7, &packets, 2, 4000));
    assert_ne!(stream(&vorbis("Title", 4000)), stream(&b));
}

#[test]
fn vorbis_serial_number_doesnt_count() {
    let a = ogg_bytes(&ogg_stream(7, &vorbis_packets(60, 1, "T"), 2, 4000));
    let b = ogg_bytes(&ogg_stream(99, &vorbis_packets(60, 1, "T"), 2, 4000));
    assert_eq!(stream(&a), stream(&b));
}

#[test]
fn tags_glued_onto_either_end_same() {
    let plain = vorbis("Title", 4000);
    let mut tagged = id3v2("Title");
    tagged.extend(&plain);
    tagged.extend(apev2("Artist", "Someone"));
    tagged.extend(id3v1("Title"));
    assert_eq!(stream(&plain), stream(&tagged));
}

#[test]
fn skeleton_stream_doesnt_count() {
    let audio = ogg_stream(7, &vorbis_packets(60, 1, "T"), 2, 4000);
    let mut fishead = b"fishead\0".to_vec();
    fishead.extend([0u8; 56]);
    let skeleton = ogg_stream(3, &[(fishead, 0), (vec![], 0)], 1, 4000);
    let muxed = ogg_bytes(&ogg_mux(vec![skeleton, audio]));
    assert_eq!(stream(&vorbis("T", 4000)), stream(&muxed));
}

#[test]
fn chained_streams_all_count_in_order() {
    let a = ogg_stream(1, &vorbis_packets(30, 1, "A"), 2, 4000);
    let b = ogg_stream(2, &vorbis_packets(30, 2, "B"), 2, 4000);
    let ab = [ogg_bytes(&a), ogg_bytes(&b)].concat();
    let a2 = ogg_stream(1, &vorbis_packets(30, 1, "A"), 2, 4000);
    let b2 = ogg_stream(2, &vorbis_packets(30, 2, "B"), 2, 4000);
    let ba = [ogg_bytes(&b2), ogg_bytes(&a2)].concat();
    assert_ne!(stream(&ab), stream(&ba));
    assert_ne!(
        stream(&ab),
        stream(&ogg_bytes(&ogg_stream(
            1,
            &vorbis_packets(30, 1, "A"),
            2,
            4000
        )))
    );
}

fn opus(head: Vec<u8>, tags: &[&str], end_trim: u64) -> Vec<u8> {
    let packets = opus_packets(100, 5, head, opus_tags(tags), end_trim);
    ogg_bytes(&ogg_stream(11, &packets, 1, 3000))
}

#[test]
fn opus_r128_tags_same() {
    let a = opus(opus_head(312, 0), &["TITLE=x"], 0);
    let b = opus(opus_head(312, 0), &["TITLE=y", "R128_TRACK_GAIN=-1234"], 0);
    assert_eq!(stream(&a), stream(&b));
}

#[test]
fn opus_output_gain_and_preskip_count() {
    let base = opus(opus_head(312, 0), &[], 0);
    assert_ne!(stream(&base), stream(&opus(opus_head(312, -1234), &[], 0)));
    assert_ne!(stream(&base), stream(&opus(opus_head(356, 0), &[], 0)));
    assert_ne!(stream(&base), stream(&opus(opus_head(312, 0), &[], 120)));
}

#[test]
fn opus_and_vorbis_have_no_pcm_mode() {
    for file in [vorbis("T", 4000), opus(opus_head(312, 0), &[], 0)] {
        let r = audiohash::hash_bytes(&file, Options::new().mode(Mode::Pcm));
        assert!(matches!(r, Err(Error::Lossy(_))), "{r:?}");
    }
}

#[test]
fn ogg_flac_comment_same_and_pcm_matches_native_flac() {
    let p = pcm(2, 44100, 16, 256, 6);
    let a = ogg_bytes(&ogg_stream(5, &ogg_flac_packets(&p, "one"), 1, 2000));
    let b = ogg_bytes(&ogg_stream(5, &ogg_flac_packets(&p, "two, longer"), 1, 500));
    assert_eq!(stream(&a), stream(&b));

    let native = flac(&p, FlacOpts::default());
    let w = wav(&p, WavOpts::default());
    assert_eq!(h(&a, Mode::Pcm), h(&native, Mode::Pcm));
    assert_eq!(h(&a, Mode::Pcm), h(&w, Mode::Pcm));
}

#[test]
fn ogg_without_audio_says_so() {
    let mut fishead = b"fishead\0".to_vec();
    fishead.extend([0u8; 56]);
    let only = ogg_bytes(&ogg_stream(3, &[(fishead, 0)], 0, 4000));
    for mode in [Mode::Stream, Mode::Pcm] {
        let r = audiohash::hash_bytes(&only, Options::new().mode(mode));
        assert!(matches!(r, Err(Error::NoAudio)), "{r:?}");
    }
    let mut speex = b"Speex   1.2".to_vec();
    speex.resize(80, 0);
    let s = ogg_bytes(&ogg_stream(3, &[(speex, 0)], 0, 4000));
    let r = audiohash::hash_bytes(&s, Options::new());
    assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");
}
