//! Checks against a folder of real music. Off by default because it needs
//! files that can't ship with the crate:
//!
//! ```text
//! AUDIOHASH_CORPUS=~/Music cargo test --release --test corpus -- --ignored --nocapture
//! ```
//!
//! Files are only read. Every change happens on a copy in memory.
//!
//! For each file it checks:
//! - every mode runs without a panic
//! - hashing the path and hashing the bytes agree
//! - tags added in memory leave the stream hash alone
//! - a byte flipped in the middle of the audio changes it (reported, not
//!   failed, since some files have unused space there)
//! - cut-off copies don't panic

mod common;

use std::path::{Path, PathBuf};

use audiohash::{Error, Format, Mode, Options};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// Add tags the way a tagger would, for formats where that's easy to do
/// safely in memory.
fn retag(bytes: &[u8], format: Format) -> Option<Vec<u8>> {
    match format {
        Format::Mp3 | Format::Flac | Format::Ogg => {
            let mut v = common::id3v2_frames(&[
                (b"TIT2", common::id3_text("audiohash corpus check")),
                (
                    b"APIC",
                    common::id3_apic(&common::pseudo_random_bytes(4000, 1)),
                ),
            ]);
            if format != Format::Mp3 {
                // Only MP3 has ID3v2 in front as standard; the others just
                // need to survive tags glued on the end.
                v.clear();
            }
            v.extend(bytes);
            v.extend(common::apev2("REPLAYGAIN_TRACK_GAIN", "-3.21 dB"));
            v.extend(common::id3v1("audiohash corpus check"));
            Some(v)
        }
        Format::Wav => {
            // A LIST chunk at the end of the RIFF, with the RIFF size fixed.
            if bytes.len() < 12 || &bytes[..4] != b"RIFF" {
                return None;
            }
            let riff = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
            if riff + 8 != bytes.len() {
                return None;
            }
            let mut info = b"INFO".to_vec();
            info.extend(common::chunk_le(b"INAM", b"audiohash corpus check\0"));
            let list = common::chunk_le(b"LIST", &info);
            let mut v = bytes.to_vec();
            v.extend(&list);
            v[4..8].copy_from_slice(&((riff + list.len()) as u32).to_le_bytes());
            Some(v)
        }
        Format::Mp4 => {
            // A free box on the end: what a tag editor leaves behind.
            let mut v = bytes.to_vec();
            v.extend(common::bx(b"free", &[0u8; 1000]));
            Some(v)
        }
        _ => None,
    }
}

#[test]
#[ignore = "needs AUDIOHASH_CORPUS pointing at a folder of audio"]
fn real_files() {
    let Some(root) = std::env::var_os("AUDIOHASH_CORPUS") else {
        eprintln!("AUDIOHASH_CORPUS isn't set, nothing to do");
        return;
    };
    let mut files = Vec::new();
    walk(Path::new(&root), &mut files);
    files.sort();

    let mut hashed = 0;
    let mut by_format = std::collections::BTreeMap::<String, usize>::new();
    let mut failures = Vec::new();
    let mut notes = Vec::new();

    for path in &files {
        let stream = match audiohash::hash(path) {
            Ok(h) => h,
            Err(Error::UnknownFormat | Error::NoAudio) => continue,
            Err(e) => {
                notes.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        let format = stream.format().unwrap();
        hashed += 1;
        *by_format.entry(format.to_string()).or_default() += 1;
        let bytes = std::fs::read(path).unwrap();

        if audiohash::hash_bytes(&bytes, Options::new()).ok() != Some(stream.clone()) {
            failures.push(format!("{}: path and bytes disagree", path.display()));
        }
        for mode in [Mode::Pcm, Mode::File] {
            let _ = audiohash::hash_bytes(&bytes, Options::new().mode(mode));
        }

        if let Some(retagged) = retag(&bytes, format) {
            match audiohash::hash_bytes(&retagged, Options::new()) {
                Ok(h) if h == stream => {}
                Ok(_) => failures.push(format!("{}: new tags changed the hash", path.display())),
                Err(e) => failures.push(format!("{}: retagged copy failed: {e}", path.display())),
            }
        }

        let mut flipped = bytes.clone();
        let mid = bytes.len() / 2;
        flipped[mid] ^= 0x01;
        if audiohash::hash_bytes(&flipped, Options::new()).ok() == Some(stream.clone()) {
            notes.push(format!(
                "{}: flipping byte {mid} didn't change the hash",
                path.display()
            ));
        }

        for cut in [bytes.len() / 3, bytes.len() - 1] {
            for mode in [Mode::Stream, Mode::Pcm] {
                let _ = audiohash::hash_bytes(&bytes[..cut], Options::new().mode(mode));
            }
        }
    }

    eprintln!("hashed {hashed} files: {by_format:?}");
    for n in &notes {
        eprintln!("note: {n}");
    }
    for f in &failures {
        eprintln!("FAIL: {f}");
    }
    assert!(failures.is_empty(), "{} failures", failures.len());
}
