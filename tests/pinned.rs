//! Exact hashes for one file of each kind, so a change to what goes into an
//! `ah1` hash can't get through without anyone noticing.
//!
//! If one of these fails, check the file hash first. If that's moved too, a
//! builder in `tests/common` changed and the numbers just need updating. If
//! only the stream or PCM hash moved, the hash format changed, and that means
//! a new `ah` prefix and a line in the changelog, not new numbers here.

mod common;

use std::io::Cursor;

use audiohash::{Algorithm, Mode, Options};
use common::*;

struct Case {
    name: &'static str,
    bytes: Vec<u8>,
}

fn case(name: &'static str, bytes: Vec<u8>) -> Case {
    Case { name, bytes }
}

fn chan_box(body: &[u8]) -> Vec<u8> {
    let mut b = vec![0u8; 4]; // version and flags
    b.extend(body);
    bx(b"chan", &b)
}

/// The builders in `tests/common` fill Vorbis and Opus with random bytes.
/// These make the bits audiohash reads valid, the same way `tests/ogg.rs`
/// does.
fn vorbis(serial: u32, seed: u64) -> Vec<u8> {
    let mut packets = vorbis_packets(30, seed, "t");
    let mut setup = b"\x05vorbis".to_vec();
    setup.extend(pseudo_random_bytes(700, seed));
    setup.push(0xFF);
    setup.extend([0x01, 0, 0, 0, 0, 0x80, 0, 0, 0, 0, 0, 0x01]);
    packets[2].0 = setup;
    for (p, _) in &mut packets[3..] {
        p[0] = (p[0] & 0xF8) | 0b110; // long block after a long block
    }
    ogg_bytes(&ogg_stream(serial, &packets, 2, 4000))
}

fn opus(serial: u32, seed: u64) -> Vec<u8> {
    let mut packets = opus_packets(30, seed, opus_head(312, -256), opus_tags(&["t"]), 100);
    for (p, _) in &mut packets[2..] {
        p[0] = 0xFC; // config 31, stereo, code 0
    }
    ogg_bytes(&ogg_stream(serial, &packets, 1, 3000))
}

fn cases() -> Vec<Case> {
    let p16 = pcm(2, 44100, 16, 600, 1);
    let p24 = pcm(2, 48000, 24, 600, 2);

    let mut aiff_chan = 0x0001_0000u32.to_be_bytes().to_vec(); // use the bitmap
    aiff_chan.extend(0x30u32.to_be_bytes()); // back left, back right
    aiff_chan.extend(0u32.to_be_bytes());

    let mut mp3 = id3v2("a title");
    mp3.extend(mp3_frames(20, 3));
    let mut lame = id3v2("a title");
    lame.extend(lame_info_frame(20, 576, 1000, 0));
    lame.extend(mp3_frames(20, 3));
    let mut lame_wrong_count = lame_info_frame(25, 576, 1000, 0);
    lame_wrong_count.extend(mp3_frames(20, 3));

    let mut chained = vorbis(7, 4);
    chained.extend(opus(11, 5));
    let ogg_flac = ogg_bytes(&ogg_stream(5, &ogg_flac_packets(&p16, "t"), 1, 4000));

    let aac = |edits| Mp4Track {
        entry: aac_entry(128_000, 1, false, b"\0\0\0\0"),
        samples: aac_samples(40, 6),
        timescale: 44100,
        sample_duration: 1024,
        edits,
    };
    let mut stereo = ((101u32 << 16) | 2).to_be_bytes().to_vec();
    stereo.extend([0u8; 8]); // channel bitmap, number of descriptions
    let pa = pcm(2, 44100, 16, 256 * 8, 7);
    let mut alac_children = {
        let mut cookie = vec![0u8; 4];
        cookie.extend(alac_cookie(&pa, 256));
        bx(b"alac", &cookie)
    };
    alac_children.extend(chan_box(&stereo));
    let alac = Mp4Track {
        entry: sample_entry(b"alac", 2, 16, 44100, b"appl", &alac_children),
        samples: alac_packets(&pa, 256),
        timescale: 44100,
        sample_duration: 256,
        edits: vec![],
    };

    vec![
        case("wav 16-bit", wav(&p16, WavOpts::default())),
        case(
            "wav 24-bit extensible with a channel mask",
            wav(
                &p24,
                WavOpts {
                    extensible: true,
                    mask: 3,
                    ..Default::default()
                },
            ),
        ),
        case(
            "wav float",
            wav_f32(2, 44100, &[0.0, 0.25, -0.5, 1.0, -1.0, 0.125]),
        ),
        case("aiff", aiff(&p16, false, &[])),
        case("aiff-c sowt", aiff(&p24, true, &[])),
        case(
            "aiff with CHAN",
            aiff(&p16, false, &[(b"CHAN", &aiff_chan)]),
        ),
        case("flac", flac(&p16, FlacOpts::default())),
        case("mp3", mp3),
        case("mp3 with a LAME header", lame),
        case("mp3 with a wrong frame count", lame_wrong_count),
        case("ogg vorbis", vorbis(7, 4)),
        case("ogg opus", opus(11, 5)),
        case("ogg vorbis chained to opus", chained),
        case("ogg flac", ogg_flac),
        case("mp4 aac", mp4(&aac(vec![]), &Mp4Opts::default())),
        case(
            "mp4 aac with an edit list",
            mp4(&aac(vec![(900, 1024)]), &Mp4Opts::default()),
        ),
        case("mp4 alac with chan", mp4(&alac, &Mp4Opts::default())),
    ]
}

fn hash(bytes: &[u8], mode: Mode, algorithm: Algorithm) -> String {
    match audiohash::hash_reader(
        Cursor::new(bytes),
        Options::new().mode(mode).algorithm(algorithm),
    ) {
        Ok(h) => h.to_string(),
        Err(e) => format!("error: {e}"),
    }
}

/// (name, file hash, stream hash, PCM hash or the error PCM mode gives)
const PINNED: &[(&str, &str, &str, &str)] = &[
    (
        "wav 16-bit",
        "ah1:file:blake3:6c0034d4fe860de4ac95a0160fae0da73a4e615a6adb726b2516ebe9bbb9e2dd",
        "ah1:stream:blake3:9d7c3cf409e15e92fde827bd8d3d9d65000076d0e61490a03eb2f0fb15e0f86c",
        "ah1:pcm:blake3:ba04a1f8399bb0ef3df0a8ccaeea8aa0982d8284a563ab4cee1fbff66276acfa",
    ),
    (
        "wav 24-bit extensible with a channel mask",
        "ah1:file:blake3:d5893589a3165787ec3c0699ef05d0b80ca33e712c54ab9632056d0ee7ca389c",
        "ah1:stream:blake3:69a262ca7fdbafdffc4a7c3be50010cfd841f36b2f15acc56b0868693bf8580e",
        "ah1:pcm:blake3:0f21378cc29d293381733e0c53d5dba3861398b3dce3c8399100e03ec76a11c3",
    ),
    (
        "wav float",
        "ah1:file:blake3:3ce24aaec041198990766f1eecc25e0b3ce9c3254ce3f15e4284a75fb61fbef1",
        "ah1:stream:blake3:b997f85f4566157ae464e628eadee23b2103e87c670fc8b53588fb315c90f96f",
        "ah1:pcm:blake3:512bc420bfa52cfbcfcb6a9fabad5bf192420ba4ca528dbfd40218dcb28a9c54",
    ),
    (
        "aiff",
        "ah1:file:blake3:cec13e22c98dc3519c9a2accfc02ea04fb03c9c81294796c3a6b65b9994bac06",
        "ah1:stream:blake3:6f293c1fb05933cb7fdc16124bb49e622e29fc9bf75b9968655628cf66cacc83",
        "ah1:pcm:blake3:ba04a1f8399bb0ef3df0a8ccaeea8aa0982d8284a563ab4cee1fbff66276acfa",
    ),
    (
        "aiff-c sowt",
        "ah1:file:blake3:4173d5be3be3d02a85ae016664de8e20d02aa9237572adbbf7216e557808fe81",
        "ah1:stream:blake3:c78b569c591c439117ed81ae4603a41a045ce691072dc6bd85cb01e8ef4e2303",
        "ah1:pcm:blake3:0f21378cc29d293381733e0c53d5dba3861398b3dce3c8399100e03ec76a11c3",
    ),
    (
        "aiff with CHAN",
        "ah1:file:blake3:235a8ef70ff596432cb705b0a194f0473fa2cc01b1bb338eafcbf96f74c0d549",
        "ah1:stream:blake3:77ea6793c308e6afe44c9242e38cd57f64ea4e5d821e95d01e4ec7d8c9dc1a48",
        "ah1:pcm:blake3:ba04a1f8399bb0ef3df0a8ccaeea8aa0982d8284a563ab4cee1fbff66276acfa",
    ),
    (
        "flac",
        "ah1:file:blake3:d0d5e167dc8e7aa35757b45fbbb21122807749d960d1438652c597f4c636a1b7",
        "ah1:stream:blake3:989a5e8fd4f7a4fd61e55f49aa726858601845a55affe206d7a89f4952954ebd",
        "ah1:pcm:blake3:ba04a1f8399bb0ef3df0a8ccaeea8aa0982d8284a563ab4cee1fbff66276acfa",
    ),
    (
        "mp3",
        "ah1:file:blake3:a51de2afac3e5226252098422d87fd655c4e930f17790b3541cb3138fa2fb727",
        "ah1:stream:blake3:992f11574d923e61bb97ff752eab068a791f32278f956c3bf4715f66a1534486",
        "error: MP3 is lossy, and decoded hashing only works on lossless audio",
    ),
    (
        "mp3 with a LAME header",
        "ah1:file:blake3:8dd616a7f025e75723ea5ee64bf53329b004da8a6b200e5b772c3e488686ffc5",
        "ah1:stream:blake3:2ad64023ba1b411f91d3b78888139a71851fc5b838cb7b09238e0462b2bfb95b",
        "error: MP3 is lossy, and decoded hashing only works on lossless audio",
    ),
    (
        "mp3 with a wrong frame count",
        "ah1:file:blake3:7e90b27703825f5dede073ad175fb46d33a0ba70cd5afd5739fe20cdf51c7b37",
        "ah1:stream:blake3:84299a1227e3c8e8a3585ff4b1107e1d469ea7d06320ab25fe7efd5af86acc0e",
        "error: MP3 is lossy, and decoded hashing only works on lossless audio",
    ),
    (
        "ogg vorbis",
        "ah1:file:blake3:1c23261d992a6429b817b8d7916c9e415eb931efd70be2ebd559c795d7197fff",
        "ah1:stream:blake3:b15b59cf90f8daca4aa58ddec545bdb170612d083077d954d0c619d567d1a1f0",
        "error: Vorbis is lossy, and decoded hashing only works on lossless audio",
    ),
    (
        "ogg opus",
        "ah1:file:blake3:a9475f1f1db1fb9084978eadbbb0650d81ae82b69602ebeb6e972a03fdafdea5",
        "ah1:stream:blake3:16a6a1a8790290603b5e432db4c489eda4178a91384eff9b3b99dda0fedd9478",
        "error: Opus is lossy, and decoded hashing only works on lossless audio",
    ),
    (
        "ogg vorbis chained to opus",
        "ah1:file:blake3:dfb3439a159f29f54dbf9f66f732ae7f0a4f54022256f55e62cba63fdf90ac72",
        "ah1:stream:blake3:53a8db00566bdef63ea0905af3d7f1b32e5a5d0a61675a48439b45e67106cba3",
        "error: Vorbis is lossy, and decoded hashing only works on lossless audio",
    ),
    (
        "ogg flac",
        "ah1:file:blake3:7ba9f55042ce87356500fcf24647a81d053f7900a4b95875a68353e35905b3b3",
        "ah1:stream:blake3:867c395f356d9b6062318ae4476236a4fa1d3fb2c41df6f8bbf00721577e1896",
        "ah1:pcm:blake3:ba04a1f8399bb0ef3df0a8ccaeea8aa0982d8284a563ab4cee1fbff66276acfa",
    ),
    (
        "mp4 aac",
        "ah1:file:blake3:38f858036e454967bb515edd08c6cf40b5a406f3f796fdf9c487ef31939baac3",
        "ah1:stream:blake3:551bfac1afdde3924b779a159eca5aa925cc65c975c4a042211f5e290b9e0390",
        "error: AAC is lossy, and decoded hashing only works on lossless audio",
    ),
    (
        "mp4 aac with an edit list",
        "ah1:file:blake3:9acd1aaf58be6e5bf88e63065d77c5c6a997082dc97e9c22c4025111164316f1",
        "ah1:stream:blake3:001ee0a9fcbfec715322ac7dcb562f799ab03f37d24ae1824339a63bad960a3b",
        "error: AAC is lossy, and decoded hashing only works on lossless audio",
    ),
    (
        "mp4 alac with chan",
        "ah1:file:blake3:fc1615227c168d5242c0cc2cac7d6fcfa9fb3984b7847a6d5973b0a9cc9f53e3",
        "ah1:stream:blake3:5ac97d460b9500c6e07d359ce2d73239ec532f2aceaf53f3664f09c3a3622869",
        "ah1:pcm:blake3:eb25866bf8d4c76ec0fb65521a775e0e5d7a5d08d74d20e4eb17796eba030db6",
    ),
];

const PINNED_SHA256: &[(&str, &str, &str)] = &[
    (
        "wav 16-bit",
        "ah1:stream:sha256:5b2c55adb67a47b8da6bd3ae46257371a263138ff1c1f6bff1b74d13421718e5",
        "ah1:pcm:sha256:b42b4114a03a7022f154afcce4bcc98d1d9d3d70d04292f113ee697e3607f53b",
    ),
    (
        "flac",
        "ah1:stream:sha256:55ff4174c1fbd209609177a4e54088643c3ae06d2e68286ece78a6a8c233f5b4",
        "ah1:pcm:sha256:b42b4114a03a7022f154afcce4bcc98d1d9d3d70d04292f113ee697e3607f53b",
    ),
    (
        "mp3 with a LAME header",
        "ah1:stream:sha256:75057a83b4d73a91ea95f704172e316793516ae3d8795c5987efc8cd20808755",
        "error: MP3 is lossy, and decoded hashing only works on lossless audio",
    ),
    (
        "ogg opus",
        "ah1:stream:sha256:ab7a69a681e29500647672f34b7f35779907265ea465db72b09bf7402f06bb0f",
        "error: Opus is lossy, and decoded hashing only works on lossless audio",
    ),
    (
        "mp4 aac with an edit list",
        "ah1:stream:sha256:99285d1472ae5864aa7eab0a090fa62b0f93665941a265a978029cccaa00e663",
        "error: AAC is lossy, and decoded hashing only works on lossless audio",
    ),
];

#[test]
fn hashes_stay_put() {
    let mut got = Vec::new();
    for c in cases() {
        got.push((
            c.name,
            hash(&c.bytes, Mode::File, Algorithm::Blake3),
            hash(&c.bytes, Mode::Stream, Algorithm::Blake3),
            hash(&c.bytes, Mode::Pcm, Algorithm::Blake3),
        ));
    }
    let want: Vec<_> = PINNED
        .iter()
        .map(|&(n, f, s, p)| (n, f.to_string(), s.to_string(), p.to_string()))
        .collect();
    if got != want {
        for (n, f, s, p) in &got {
            println!(
                "    (\n        {n:?},\n        {f:?},\n        {s:?},\n        {p:?},\n    ),"
            );
        }
        panic!("pinned hashes changed (the new values are printed above)");
    }
}

/// SHA-256 goes through the same sections, so a few files are enough.
#[test]
fn sha256_hashes_stay_put() {
    const NAMES: &[&str] = &[
        "wav 16-bit",
        "flac",
        "mp3 with a LAME header",
        "ogg opus",
        "mp4 aac with an edit list",
    ];
    let mut got = Vec::new();
    for c in cases().into_iter().filter(|c| NAMES.contains(&c.name)) {
        got.push((
            c.name,
            hash(&c.bytes, Mode::Stream, Algorithm::Sha256),
            hash(&c.bytes, Mode::Pcm, Algorithm::Sha256),
        ));
    }
    let want: Vec<_> = PINNED_SHA256
        .iter()
        .map(|&(n, s, p)| (n, s.to_string(), p.to_string()))
        .collect();
    if got != want {
        for (n, s, p) in &got {
            println!("    (\n        {n:?},\n        {s:?},\n        {p:?},\n    ),");
        }
        panic!("pinned SHA-256 hashes changed (the new values are printed above)");
    }
}
