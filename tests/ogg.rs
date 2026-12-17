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

fn try_hash(bytes: &[u8], mode: Mode) -> Result<AudioHash, Error> {
    audiohash::hash_bytes(bytes, Options::new().mode(mode))
}

#[track_caller]
fn assert_malformed(bytes: &[u8]) {
    for mode in [Mode::Stream, Mode::Pcm] {
        let r = try_hash(bytes, mode);
        assert!(matches!(r, Err(Error::Malformed(_))), "{mode:?}: {r:?}");
    }
}

// ---------------------------------------------------------------- fixtures
//
// The fake Vorbis and Opus in common have random bytes where a real encoder
// puts what audiohash now reads to work out how long each packet is. These
// wrap common's builders and put real ones in.

/// A Vorbis setup header whose mode table can be read from the end, the way
/// audiohash and FFmpeg do it: filler standing in for the codebooks, then two
/// modes (0 short blocks, 1 long), then the framing bit.
fn vorbis_setup(seed: u64) -> Vec<u8> {
    let mut setup = b"\x05vorbis".to_vec();
    setup.extend(pseudo_random_bytes(700, seed));
    // Not zero, so the filler can't pass for more modes.
    setup.push(0xFF);
    // Packed from the low bit: the mode count less one (6 bits), the two
    // modes (block flag, 16-bit window type, 16-bit transform type, 8-bit
    // mapping), the framing bit.
    setup.extend([0x01, 0, 0, 0, 0, 0x80, 0, 0, 0, 0, 0, 0x01]);
    setup
}

/// The first byte of a Vorbis audio packet in a stream with those two
/// modes: a zero bit for audio, the mode, then for a long block whether the
/// one before was long. The rest is left as it was.
fn vorbis_first_byte(byte: u8, long: bool, previous_long: bool) -> u8 {
    if long {
        (byte & 0xF8) | ((previous_long as u8) << 2) | 0b010
    } else {
        byte & 0xFC
    }
}

/// common's fake Vorbis with a readable setup header, and every audio packet
/// a long block, so each adds 1024 samples after the first. common's
/// granules go up 1024 a packet too, so the stream starts at 1024.
fn vorbis_packets(audio: usize, seed: u64, comment: &str) -> Vec<(Vec<u8>, u64)> {
    let mut v = common::vorbis_packets(audio, seed, comment);
    v[2].0 = vorbis_setup(seed);
    for (p, _) in &mut v[3..] {
        p[0] = vorbis_first_byte(p[0], true, true);
    }
    v
}

/// common's fake Opus with a real TOC byte: CELT, 20 ms, one frame. That's
/// 960 samples a packet, which is what common's granules count.
fn opus_packets(
    audio: usize,
    seed: u64,
    head: Vec<u8>,
    tags: Vec<u8>,
    end_trim: u64,
) -> Vec<(Vec<u8>, u64)> {
    let mut v = common::opus_packets(audio, seed, head, tags, end_trim);
    for (p, _) in &mut v[2..] {
        p[0] = 0xFC; // config 31, stereo, code 0
    }
    v
}

fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Where each page starts, and how long it is.
fn page_offsets(b: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 27 <= b.len() && &b[at..at + 4] == b"OggS" {
        let n = b[at + 26] as usize;
        let body: usize = b[at + 27..at + 27 + n].iter().map(|&x| x as usize).sum();
        out.push((at, 27 + n + body));
        at += 27 + n + body;
    }
    out
}

/// Put the checksum right after editing a page.
fn fix_crc(file: &mut [u8], (at, len): (usize, usize)) {
    file[at + 22..at + 26].fill(0);
    let crc = ogg_crc(&file[at..at + len]);
    file[at + 22..at + 26].copy_from_slice(&crc.to_le_bytes());
}

fn vorbis(comment: &str, max_body: usize) -> Vec<u8> {
    ogg_bytes(&ogg_stream(7, &vorbis_packets(60, 1, comment), 2, max_body))
}

fn opus(head: Vec<u8>, tags: &[&str], end_trim: u64) -> Vec<u8> {
    let packets = opus_packets(100, 5, head, opus_tags(tags), end_trim);
    ogg_bytes(&ogg_stream(11, &packets, 1, 3000))
}

fn ogg_flac(p: &Pcm, max_body: usize) -> Vec<OggPage> {
    ogg_stream(5, &ogg_flac_packets(p, "t"), 1, max_body)
}

// ---------------------------------------------------------------- normal files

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

#[test]
fn multiplexed_audio_streams_all_count() {
    let v = |max_body| ogg_stream(7, &vorbis_packets(40, 1, "T"), 2, max_body);
    let o = |max_body| {
        let packets = opus_packets(60, 2, opus_head(312, 0), opus_tags(&[]), 0);
        ogg_stream(9, &packets, 1, max_body)
    };
    let both = ogg_bytes(&ogg_mux(vec![v(3000), o(3000)]));
    assert_ne!(stream(&both), stream(&ogg_bytes(&v(3000))));
    assert_ne!(stream(&both), stream(&ogg_bytes(&o(3000))));
    // Interleaved differently, same hash.
    let again = ogg_bytes(&ogg_mux(vec![v(900), o(5000)]));
    assert_eq!(stream(&both), stream(&again));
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

// ---------------------------------------------------------------- F-08: page checks

#[test]
fn a_bad_page_checksum_is_malformed() {
    // Players drop a page whose checksum is wrong, so it can't be hashed as
    // if it were fine.
    let p = pcm(2, 44100, 16, 64 * 40, 31);
    let good = ogg_bytes(&ogg_flac(&p, 900));
    h(&good, Mode::Pcm);
    let pages = page_offsets(&good);
    for (at, len) in [pages[1], pages[pages.len() / 2], pages[pages.len() - 1]] {
        let mut bad = good.clone();
        bad[at + 22] ^= 1;
        assert_malformed(&bad);
        // A byte of the body, with the checksum left alone.
        let mut bad = good.clone();
        bad[at + len - 1] ^= 1;
        assert_malformed(&bad);
    }
}

#[test]
fn a_gap_or_repeat_in_the_page_sequence_is_malformed() {
    // libogg calls a jump a hole and drops the packet across it.
    let good = vorbis("T", 700);
    let pages = page_offsets(&good);
    let page = pages[5];
    for sequence in [4u32, 6, 1000] {
        let mut bad = good.clone();
        bad[page.0 + 18..page.0 + 22].copy_from_slice(&sequence.to_le_bytes());
        fix_crc(&mut bad, page);
        assert_malformed(&bad);
    }
    let mut dropped = good[..page.0].to_vec();
    dropped.extend(&good[page.0 + page.1..]);
    assert_malformed(&dropped);
    let mut twice = good[..page.0 + page.1].to_vec();
    twice.extend(&good[page.0..]);
    assert_malformed(&twice);
}

#[test]
fn zero_padding_after_the_last_page_is_skipped() {
    // Some sample packs pad files out to a fixed size with zeros.
    let plain = vorbis("T", 4000);
    for zeros in [1, 3, 6, 254, 100_000] {
        let mut padded = plain.clone();
        padded.extend(vec![0u8; zeros]);
        assert_eq!(stream(&padded), stream(&plain), "{zeros} zeros");
    }
    let mut x = ogg_bytes(&ogg_flac(&pcm(2, 44100, 16, 64 * 10, 3), 4000));
    let plain = x.clone();
    x.extend([0u8; 500]);
    assert_eq!(h(&x, Mode::Pcm), h(&plain, Mode::Pcm));
    // Anything else there still counts.
    let mut junk = plain.clone();
    junk.extend([0u8; 499]);
    junk.push(1);
    assert_malformed(&junk);
}

#[test]
fn an_empty_packet_at_the_end_of_ogg_flac_is_nothing() {
    // FFmpeg's FLAC encoder finishes with an empty packet (the final
    // STREAMINFO rides along on the side), and its Ogg muxer writes it out.
    let p = pcm(2, 44100, 16, 64 * 30, 8);
    let packets = ogg_flac_packets(&p, "t");
    let plain = ogg_bytes(&ogg_stream(5, &packets, 1, 4000));
    let mut ended = packets.clone();
    ended.push((Vec::new(), ended.last().unwrap().1));
    let ffmpeg = ogg_bytes(&ogg_stream(5, &ended, 1, 4000));
    assert_ne!(plain, ffmpeg);
    assert_eq!(stream(&ffmpeg), stream(&plain));
    assert_eq!(h(&ffmpeg, Mode::Pcm), h(&plain, Mode::Pcm));
}

#[test]
fn a_page_that_finishes_nothing_has_to_agree_with_the_audio_before_it() {
    // symphonia works out how much the last page trims from the granule on
    // the page before it, even when no packet finishes there.
    let p = pcm(2, 44100, 16, 64 * 30, 8);
    // One packet a page, and frames over 255 bytes split in two.
    let pages = ogg_flac(&p, 1);
    let n = pages.len();
    let at = n - 2;
    assert!(
        pages[at].lacing.iter().all(|&l| l == 255),
        "the page before the last finishes nothing"
    );
    let before = pages[..at]
        .iter()
        .rev()
        .find(|p| p.granule != u64::MAX)
        .unwrap()
        .granule;
    let good = stream(&ogg_bytes(&pages));
    let with = |granule: u64| {
        let mut x = pages.clone();
        x[at].granule = granule;
        ogg_bytes(&x)
    };
    assert_eq!(stream(&with(before)), good);
    for bad in [before + 1, before + 100_000, before - 64, 0] {
        assert_malformed(&with(bad));
    }
}

#[test]
fn an_empty_end_page_has_to_agree_with_the_last_audio() {
    // symphonia trims the end against an empty end page's granule, and
    // libvorbis and lewton don't, so one that says something new reads two
    // ways when it ends the audio sooner. -1 or a repeat of the last granule
    // is what muxers write.
    let good = vorbis("T", 700);
    let (at, len) = *page_offsets(&good).last().unwrap();
    let last = u64::from_le_bytes(good[at + 6..at + 14].try_into().unwrap());
    let serial = good[at + 14..at + 18].to_vec();
    let sequence = u32::from_le_bytes(good[at + 18..at + 22].try_into().unwrap());
    let with_end_page = |granule: u64| {
        let mut f = good.clone();
        f[at + 5] &= !4; // the old last page isn't the end any more
        fix_crc(&mut f, (at, len));
        let p = f.len();
        f.extend(b"OggS\0\x04");
        f.extend(granule.to_le_bytes());
        f.extend(&serial);
        f.extend((sequence + 1).to_le_bytes());
        f.extend([0u8; 5]); // checksum, then no segments
        fix_crc(&mut f, (p, 27));
        f
    };
    assert_eq!(stream(&with_end_page(last)), stream(&good));
    assert_eq!(stream(&with_end_page(u64::MAX)), stream(&good));
    assert_eq!(stream(&with_end_page(last + 1000)), stream(&good));
    assert_malformed(&with_end_page(last / 4));
    assert_malformed(&with_end_page(last - 1));
}

#[test]
fn a_last_page_cut_short_by_the_end_of_the_file_is_still_ignored() {
    let file = vorbis("T", 700);
    let (at, len) = *page_offsets(&file).last().unwrap();
    for keep in [3, 26, 40, len - 1] {
        let r = try_hash(&file[..at + keep], Mode::Stream);
        assert!(r.is_ok(), "{keep} bytes of the last page: {r:?}");
    }
}

#[test]
fn a_wrong_continued_flag_is_malformed() {
    // libogg drops the start of a page that says it carries on a packet when
    // there's nothing to carry on, and FFmpeg drops a half-finished packet
    // when the next page doesn't carry it on.
    let file = vorbis("T", 300);
    let pages = page_offsets(&file);
    let continued = |i: usize| file[pages[i].0 + 5] & 1 != 0;
    let set = (3..pages.len()).find(|&i| !continued(i)).unwrap();
    let cleared = (3..pages.len()).find(|&i| continued(i)).unwrap();
    for i in [set, cleared] {
        let mut bad = file.clone();
        bad[pages[i].0 + 5] ^= 1;
        fix_crc(&mut bad, pages[i]);
        assert_malformed(&bad);
    }
}

#[test]
fn a_page_for_a_stream_that_isnt_running_is_malformed() {
    // FFmpeg takes a page with a serial number it hasn't seen for a new
    // stream, BOS flag or not.
    let a = ogg_bytes(&ogg_stream(7, &vorbis_packets(30, 1, "T"), 2, 4000));
    let mut b = ogg_stream(8, &vorbis_packets(20, 2, "U"), 2, 4000);
    b[0].flags &= !2;
    assert_malformed(&[a.clone(), ogg_bytes(&b)].concat());

    // A page for a stream after its EOS.
    let mut late = ogg_stream(7, &vorbis_packets(30, 1, "T"), 2, 4000);
    let mut last = late.pop().unwrap();
    last.flags = 0;
    assert_malformed(&[a.clone(), ogg_bytes(&[last])].concat());

    // A second BOS page for a stream that's still going.
    let mut twice = ogg_stream(7, &vorbis_packets(30, 1, "T"), 2, 4000);
    twice[3].flags |= 2;
    assert_malformed(&ogg_bytes(&twice));
}

// ---------------------------------------------------------------- F-01: pages hidden in tags

/// An APE footer claiming the `len` bytes in front of it as its tag.
fn fake_ape_footer(len: usize) -> Vec<u8> {
    let mut v = b"APETAGEX".to_vec();
    v.extend(2000u32.to_le_bytes());
    v.extend(((len + 32) as u32).to_le_bytes());
    v.extend([0u8; 16]);
    v
}

/// An APEv2 tag, header and footer, with one binary item.
fn apev2_binary(key: &str, value: &[u8]) -> Vec<u8> {
    let mut item = (value.len() as u32).to_le_bytes().to_vec();
    item.extend(2u32.to_le_bytes()); // binary
    item.extend(key.as_bytes());
    item.push(0);
    item.extend(value);
    let edge = |flags: u32| {
        let mut v = b"APETAGEX".to_vec();
        v.extend(2000u32.to_le_bytes());
        v.extend(((item.len() + 32) as u32).to_le_bytes());
        v.extend(1u32.to_le_bytes());
        v.extend(flags.to_le_bytes());
        v.extend([0u8; 8]);
        v
    };
    // Bit 31: there's a header. Bit 29: this is it.
    let mut tag = edge((1 << 31) | (1 << 29));
    tag.extend(&item);
    tag.extend(edge(1 << 31));
    tag
}

#[test]
fn pages_hidden_behind_a_fake_tag_footer_are_malformed() {
    // The audit's attack: take EOS off a short file's last page, carry on
    // with more pages and end with an APE footer that claims them. Players
    // play the lot.
    let full = pcm(2, 44100, 16, 64 * 400, 23);
    let all = ogg_bytes(&ogg_flac(&full, 4000));
    let pages = page_offsets(&all);
    let hidden_from = pages[pages.len() / 4].0;
    let mut x = all.clone();
    x.extend(fake_ape_footer(all.len() - hidden_from));
    assert_malformed(&x);
}

#[test]
fn a_page_inside_a_trailing_tag_is_malformed() {
    let file = vorbis("T", 4000);
    let other = ogg_bytes(&ogg_stream(8, &vorbis_packets(10, 5, "x"), 2, 4000));
    let page = &other[..page_offsets(&other)[0].1];
    let mut x = file.clone();
    x.extend(apev2_binary("Cover Art (Front)", page));
    assert_malformed(&x);
    // A tag that only mentions the capture pattern is fine.
    let mut y = file.clone();
    y.extend(apev2("Comment", "OggS OggS OggS"));
    y.extend(id3v1("OggS"));
    assert_eq!(stream(&y), stream(&file));
}

#[test]
fn a_page_inside_a_leading_id3v2_tag_is_malformed() {
    // libogg-based players read from the first byte and take the first good
    // page they find, tag or no tag.
    let file = vorbis("T", 4000);
    let other = ogg_bytes(&ogg_stream(8, &vorbis_packets(10, 5, "x"), 2, 4000));
    let mut private = b"audiohash\0".to_vec();
    private.extend(&other);
    let mut x = id3v2_frames(&[(b"PRIV", private)]);
    x.extend(&file);
    assert_malformed(&x);
}

#[test]
fn something_between_the_pages_and_the_tags_is_malformed() {
    let file = vorbis("T", 4000);
    for junk in [&[0x55u8; 5][..], &[1; 26], &[0xAA; 300]] {
        let mut x = file.clone();
        x.extend(junk);
        x.extend(id3v1("T"));
        assert_malformed(&x);
        // Or after the pages with no tags at all.
        assert_malformed(&[&file[..], junk].concat());
    }
}

#[test]
fn a_page_cut_short_cant_cover_whole_ones() {
    // A last page that claims a body running past the end of the file gets
    // passed over, so it mustn't have a page tucked inside.
    let file = vorbis("T", 4000);
    let other = ogg_bytes(&ogg_stream(8, &vorbis_packets(10, 5, "x"), 2, 4000));
    let page = &other[..page_offsets(&other)[0].1];
    let mut cut = vorbis("U", 4000);
    let (at, _) = *page_offsets(&cut).last().unwrap();
    cut.truncate(at + 27);
    cut[at + 26] = 255;
    let mut x = file.clone();
    x.extend(&cut[at..]);
    x.extend([255; 255]);
    x.extend(page);
    assert_malformed(&x);
}

// ---------------------------------------------------------------- F-05: streams I can't hash

#[test]
fn an_oversized_vorbis_header_is_still_vorbis() {
    // An identification header padded past 64 KiB. Decoders don't mind, so
    // the stream has to count.
    let normal = vorbis("T", 4000);
    let mut packets = vorbis_packets(40, 9, "x");
    packets[0].0.resize(70_000, 0x55);
    let big = ogg_bytes(&ogg_stream(2, &packets, 2, 4000));
    stream(&big);
    assert_ne!(
        stream(&[normal.clone(), big.clone()].concat()),
        stream(&normal)
    );
    let muxed = ogg_bytes(&ogg_mux(vec![
        ogg_stream(7, &vorbis_packets(60, 1, "T"), 2, 4000),
        ogg_stream(2, &packets, 2, 4000),
    ]));
    assert_ne!(stream(&muxed), stream(&normal));
    // The padding counts too.
    packets[0].0[60_000] ^= 1;
    assert_ne!(
        stream(&big),
        stream(&ogg_bytes(&ogg_stream(2, &packets, 2, 4000)))
    );
}

/// Packets, each with the granule position after it.
type Packets = Vec<(Vec<u8>, u64)>;

/// Streams audiohash can't hash, with a word their error should mention.
fn unhashable() -> Vec<(&'static str, Packets)> {
    let with = |first: &[u8]| {
        let mut first = first.to_vec();
        first.resize(80, 0);
        vec![
            (first, 0),
            (b"vendor".to_vec(), 0),
            (vec![1u8; 60], 160),
            (vec![2u8; 60], 320),
        ]
    };
    // The old Ogg FLAC mapping: a bare fLaC and STREAMINFO, then frames.
    let (streaminfo, frames) = flac_parts(&pcm(2, 44100, 16, 64 * 20, 25));
    let mut old = b"fLaC\x80\x00\x00\x22".to_vec();
    old.extend(streaminfo);
    let mut old_flac = vec![(old, 0)];
    for (i, f) in frames.into_iter().enumerate() {
        old_flac.push((f, (i as u64 + 1) * 64));
    }
    vec![
        ("Speex", with(b"Speex   1.2")),
        ("PCM", with(b"PCM     ")),
        ("CELT", with(b"CELT    0.11")),
        ("old mapping", old_flac),
        ("unknown", with(b"\x01audio\0\0\0")),
    ]
}

#[test]
fn a_stream_i_cant_hash_is_an_error_even_next_to_one_i_can() {
    // Chained or multiplexed with a normal stream, these used to be dropped
    // without a word.
    let normal = || ogg_stream(1, &vorbis_packets(30, 1, "A"), 2, 4000);
    for (name, packets) in unhashable() {
        let link = || ogg_stream(2, &packets, 1, 4000);
        let alone = ogg_bytes(&link());
        let chained = [ogg_bytes(&normal()), ogg_bytes(&link())].concat();
        let muxed = ogg_bytes(&ogg_mux(vec![normal(), link()]));
        for file in [alone, chained, muxed] {
            for mode in [Mode::Stream, Mode::Pcm] {
                let r = try_hash(&file, mode);
                assert!(
                    matches!(&r, Err(Error::Unsupported(what)) if what.contains(name)),
                    "{name}, {mode:?}: {r:?}"
                );
            }
        }
    }
}

#[test]
fn streams_known_not_to_be_audio_are_skipped() {
    let alone = stream(&vorbis("T", 4000));
    let magics: [&[u8]; 8] = [
        b"\x80theora",
        b"\x80daala",
        b"BBCD\0",
        b"\x80kate\0\0\0",
        b"OVP80",
        b"CMML\0\0\0\0",
        b"\x01video",
        b"\x01text",
    ];
    for magic in magics {
        let mut first = magic.to_vec();
        first.resize(42, 0);
        let other = ogg_stream(
            3,
            &[(first, 0), (vec![0x11; 300], 0), (vec![0xFF; 300], 0)],
            1,
            4000,
        );
        let audio = ogg_stream(7, &vorbis_packets(60, 1, "T"), 2, 4000);
        let muxed = ogg_bytes(&ogg_mux(vec![other, audio]));
        assert_eq!(stream(&muxed), alone, "{magic:?}");
    }
}

#[test]
fn chained_ogg_flac_isnt_decoded_as_just_the_first_link() {
    // PCM mode used to stop at the first link's EOS and drop the rest.
    let p = pcm(2, 44100, 16, 64 * 10, 3);
    let one = ogg_bytes(&ogg_flac(&p, 4000));
    let two = [one.clone(), ogg_bytes(&ogg_flac(&p, 4000))].concat();
    let r = try_hash(&two, Mode::Pcm);
    assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");
    assert_ne!(stream(&one), stream(&two));
}

#[test]
fn skipped_headers_have_to_be_what_they_say() {
    // The comment header is skipped, so it had better be one.
    let mut v = vorbis_packets(30, 1, "T");
    v[1].0 = v[5].0.clone();
    assert_malformed(&ogg_bytes(&ogg_stream(7, &v, 2, 4000)));
    let mut o = opus_packets(30, 1, opus_head(312, 0), opus_tags(&[]), 0);
    o[1].0 = o[5].0.clone();
    assert_malformed(&ogg_bytes(&ogg_stream(7, &o, 1, 4000)));
}

#[test]
fn ogg_flac_metadata_packets_hold_one_block_and_nothing_else() {
    // libFLAC reads Ogg FLAC as one run of bytes, so a frame tucked in after
    // a metadata block gets played, though it isn't in a frame packet.
    let p = pcm(2, 44100, 16, 64 * 20, 7);
    let (_, frames) = flac_parts(&pcm(2, 44100, 16, 64, 8));
    let mut packets = ogg_flac_packets(&p, "t");
    packets[1].0.extend(&frames[0]);
    assert_malformed(&ogg_bytes(&ogg_stream(5, &packets, 1, 4000)));

    // The same in the header packet.
    let mut packets = ogg_flac_packets(&p, "t");
    packets[0].0.extend(&frames[0]);
    assert_malformed(&ogg_bytes(&ogg_stream(5, &packets, 1, 4000)));

    // A metadata block once the frames have started.
    let mut packets = ogg_flac_packets(&p, "t");
    let granule = packets[4].1;
    packets.insert(5, (vec![0x81, 0, 0, 4, 0, 0, 0, 0], granule));
    assert_malformed(&ogg_bytes(&ogg_stream(5, &packets, 1, 4000)));
}

// ---------------------------------------------------------------- F-13: start and end

/// Move every audio page's granule but the last by `by`, so the stream
/// starts somewhere else and still ends where it did.
fn shift_start(pages: &mut [OggPage], first_audio: usize, by: i64) {
    let n = pages.len();
    for p in &mut pages[first_audio..n - 1] {
        if p.granule != u64::MAX {
            p.granule = p.granule.wrapping_add_signed(by);
        }
    }
}

#[test]
fn moving_the_start_counts() {
    // Players cut a stream's start (or start it later) by its first
    // granule. The last granule stays put here, so only the start can tell
    // these apart.
    let vorbis_pages = || ogg_stream(7, &vorbis_packets(60, 1, "T"), 2, 4000);
    let opus_pages = || {
        let packets = opus_packets(100, 5, opus_head(312, 0), opus_tags(&[]), 0);
        ogg_stream(11, &packets, 1, 3000)
    };
    let p = pcm(2, 44100, 16, 64 * 400, 26);
    let flac_pages = || ogg_flac(&p, 4000);

    for (name, pages) in [
        ("Vorbis", &vorbis_pages as &dyn Fn() -> Vec<OggPage>),
        ("Opus", &opus_pages),
        ("FLAC", &flac_pages),
    ] {
        let a = stream(&ogg_bytes(&pages()));
        let mut later = pages();
        shift_start(&mut later, 2, 2000);
        assert_ne!(stream(&ogg_bytes(&later)), a, "{name}");

        let mut cut = pages();
        shift_start(&mut cut, 2, -2000);
        if name == "Opus" {
            // RFC 7845 doesn't allow it, and libopusfile won't play it.
            assert_malformed(&ogg_bytes(&cut));
        } else {
            assert_ne!(stream(&ogg_bytes(&cut)), a, "{name}");
        }
    }
    // Decoders ignore granules in Ogg FLAC, so PCM mode does too.
    let mut cut = flac_pages();
    shift_start(&mut cut, 2, -2000);
    assert_eq!(
        h(&ogg_bytes(&cut), Mode::Pcm),
        h(&ogg_bytes(&flac_pages()), Mode::Pcm)
    );
}

#[test]
fn moving_one_granule_is_malformed() {
    // The audit's version of the start trim moved only the first audio
    // page's granule, and its end trim raised the one before the last.
    // Players believe each granule, so either changes what they play.
    let p = pcm(2, 44100, 16, 64 * 2000, 26);
    let files = [
        ogg_stream(5, &ogg_flac_packets(&p, "t"), 1, 60_000),
        ogg_stream(7, &vorbis_packets(60, 1, "T"), 2, 4000),
        ogg_stream(
            11,
            &opus_packets(100, 5, opus_head(312, 0), opus_tags(&[]), 0),
            1,
            3000,
        ),
    ];
    for pages in files {
        let n = pages.len();
        assert!(n > 4);
        for (i, by) in [(2, -5000i64), (2, 5000), (n - 2, 3000), (n / 2, -1)] {
            let mut moved: Vec<OggPage> = pages
                .iter()
                .map(|p| OggPage {
                    flags: p.flags,
                    granule: p.granule,
                    serial: p.serial,
                    lacing: p.lacing.clone(),
                    body: p.body.clone(),
                })
                .collect();
            moved[i].granule = moved[i].granule.wrapping_add_signed(by);
            assert_malformed(&ogg_bytes(&moved));
        }
    }
}

#[test]
fn an_end_trim_on_a_one_page_stream_isnt_a_start_trim() {
    // When the first page with a granule is also the last, the spec says a
    // short granule there cuts the end. Taking it as a start trim would make
    // it match a stream that cuts the start instead.
    let mut packets = vorbis_packets(20, 3, "T");
    for (i, (_, g)) in packets[3..].iter_mut().enumerate() {
        // The first packet adds nothing and the rest 1024 each, so this
        // starts 500 samples early and ends 500 short of the last packet.
        *g = (i as i64 * 1024 - 500) as u64;
    }
    let one_page = ogg_bytes(&ogg_stream(7, &packets, 2, 60_000));
    let pages = page_offsets(&one_page);
    assert_eq!(pages.len(), 3, "the audio should all be on one page");
    let start_trimmed = ogg_bytes(&ogg_stream(7, &packets, 2, 1500));
    assert!(page_offsets(&start_trimmed).len() > 4);
    assert_ne!(stream(&one_page), stream(&start_trimmed));
}

#[test]
fn vorbis_packet_lengths_follow_the_block_sizes() {
    // Short (256) and long (2048) blocks mixed. Each packet adds (previous +
    // this) / 4 samples, and the first adds none.
    let sizes = [256u64, 2048];
    let pattern: Vec<bool> = (0..80).map(|i| matches!(i % 7, 0 | 3 | 4)).collect();
    let mut packets = vorbis_packets(80, 4, "T");
    let mut granule = 0;
    let mut previous: Option<bool> = None;
    for ((p, g), &long) in packets[3..].iter_mut().zip(&pattern) {
        p[0] = vorbis_first_byte(p[0], long, previous == Some(true));
        if let Some(prev) = previous {
            granule += (sizes[prev as usize] + sizes[long as usize]) / 4;
        }
        *g = granule;
        previous = Some(long);
    }
    let a = ogg_bytes(&ogg_stream(7, &packets, 2, 3000));
    let b = ogg_bytes(&ogg_stream(7, &packets, 2, 500));
    assert_eq!(stream(&a), stream(&b));

    // A long block that says the one before was short when it wasn't.
    let i = (1..pattern.len())
        .find(|&i| pattern[i] && pattern[i - 1])
        .unwrap();
    let mut lying = packets.clone();
    lying[3 + i].0[0] ^= 0b100;
    assert_malformed(&ogg_bytes(&ogg_stream(7, &lying, 2, 500)));

    // A short block where the granules say long. The packet after it is
    // short too, so it's the granules that give it away.
    let i = 18;
    assert!(pattern[i] && !pattern[i + 1]);
    let mut short = packets.clone();
    short[3 + i].0[0] = vorbis_first_byte(short[3 + i].0[0], false, false);
    assert_malformed(&ogg_bytes(&ogg_stream(7, &short, 2, 500)));
}

#[test]
fn opus_packet_lengths_come_from_the_toc_byte() {
    // (TOC byte, frame count byte for code 3, samples at 48 kHz), from RFC
    // 6716 section 3.1.
    let kinds: [(u8, u8, u64); 6] = [
        (0x00, 0, 480),     // SILK NB 10 ms
        (0x18, 0, 2880),    // SILK NB 60 ms
        (0x69, 0, 1920),    // hybrid SWB 20 ms, two frames (code 1)
        (0x82, 0, 240),     // CELT NB 2.5 ms, two frames (code 2)
        (0xFB, 0x03, 2880), // CELT FB 20 ms, three frames (code 3)
        (0x7B, 0x86, 5760), // hybrid FB 20 ms, six frames, VBR: 120 ms, the most
    ];
    let build = |kinds: &[(u8, u8, u64)]| {
        let mut packets = opus_packets(60, 3, opus_head(312, 0), opus_tags(&[]), 0);
        let mut granule = 0;
        for (i, (p, g)) in packets[2..].iter_mut().enumerate() {
            let (toc, count, samples) = kinds[i % kinds.len()];
            p[0] = toc;
            p[1] = count;
            granule += samples;
            *g = granule;
        }
        packets
    };
    let packets = build(&kinds);
    let a = ogg_bytes(&ogg_stream(9, &packets, 1, 3000));
    let b = ogg_bytes(&ogg_stream(9, &packets, 1, 400));
    assert_eq!(stream(&a), stream(&b));

    // 180 ms in one packet, and a code 3 packet with no frames.
    for bad in [(0x1B, 0x03, 8640), (0xFB, 0x00, 0)] {
        let packets = build(&[kinds[0], bad]);
        assert_malformed(&ogg_bytes(&ogg_stream(9, &packets, 1, 3000)));
    }
}
