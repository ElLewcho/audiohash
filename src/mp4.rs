//! MP4 and M4A (ISO base media and QuickTime layouts).
//!
//! Tags live in `moov/udta/meta/ilst` and cover art can be anywhere, and a
//! tag edit can move the audio (`mdat`) to a different offset. So stream mode
//! doesn't hash byte ranges. For each audio track it hashes:
//!
//! - the codec and its decoder setup: AAC's AudioSpecificConfig, ALAC's
//!   decoding parameters, Opus's `dOps`, FLAC's STREAMINFO essentials;
//! - the `chan` speaker layout, if there is one;
//! - the edit list, which is where MP4 keeps gapless start and end trimming,
//!   converted to the track's own timescale so a remux that changes the movie
//!   timescale doesn't count. Unless it's a no-op, the sample durations from
//!   `stts` go with it, because that's the timeline it's measured on;
//! - the size of every sample (run-length coded) and the sample bytes, read
//!   through the sample tables in decode order.
//!
//! A track is audio if its handler is `soun` or its sample entry is an audio
//! codec. Players go by the sample entry, so a `meta` track holding AAC still
//! gets played by some of them. Anything players could read two ways, like a
//! second sample description, a second copy of any box there should only be
//! one of (`mvhd`, `elst`, `stts`, `stsz`, `esds` and so on) or two chunks
//! sharing bytes, is `Malformed`: I'd rather refuse the file than hash one
//! reading of it.
//!
//! Bitrate fields, buffer sizes, vendor codes and `btrt` boxes are muxer
//! bookkeeping and don't count. Neither does iTunes' `iTunSMPB`: it's a tag,
//! and tags never count. Fragmented MP4 and encrypted tracks aren't supported.

use std::io::{Read, Seek};

use crate::digest::Digest;
use crate::pcm::{Kind, PcmWriter, Spec};
use crate::source::Source;
use crate::{Error, Result, flac, guard};

#[derive(Clone, Copy, Debug)]
struct Atom {
    kind: [u8; 4],
    body: u64,
    end: u64,
}

impl Atom {
    fn len(&self) -> u64 {
        self.end - self.body
    }
}

fn fourcc(k: &[u8; 4]) -> String {
    k.iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

/// The boxes in `[start, end)`. A box cut short by the end of its parent
/// keeps what's there.
fn atoms<R: Read + Seek>(src: &mut Source<R>, start: u64, end: u64) -> Result<Vec<Atom>> {
    let mut out = Vec::new();
    let mut pos = start;
    while end.saturating_sub(pos) >= 8 {
        let mut h = [0u8; 8];
        src.read_exact_at(pos, &mut h)?;
        let kind: [u8; 4] = h[4..8].try_into().unwrap();
        let (header, size) = match u32::from_be_bytes(h[0..4].try_into().unwrap()) {
            0 => (8, end - pos),
            1 => {
                if end - pos < 16 {
                    break;
                }
                let mut l = [0u8; 8];
                src.read_exact_at(pos + 8, &mut l)?;
                (16, u64::from_be_bytes(l))
            }
            n => (8, n as u64),
        };
        if size < header {
            return Err(Error::Malformed(format!(
                "MP4 box '{}' is smaller than its header",
                fourcc(&kind)
            )));
        }
        out.push(Atom {
            kind,
            body: pos + header,
            end: pos.saturating_add(size).min(end),
        });
        pos = pos.saturating_add(size);
    }
    Ok(out)
}

/// Whether there's a box of `kind` in `list`, for boxes that can repeat.
fn find(list: &[Atom], kind: &[u8; 4]) -> Option<Atom> {
    list.iter().find(|a| &a.kind == kind).copied()
}

/// The box of `kind` in `list`, if there is one. Two of them where the spec
/// allows one is `Malformed`, because players don't agree on which counts.
/// FFmpeg and mp4parse mostly take the last one, and we'd take the first.
fn one(list: &[Atom], kind: &[u8; 4]) -> Result<Option<Atom>> {
    let mut found = list.iter().filter(|a| &a.kind == kind);
    let first = found.next().copied();
    if found.next().is_some() {
        return Err(Error::Malformed(format!(
            "MP4 has two '{}' boxes where there should be one",
            fourcc(kind)
        )));
    }
    Ok(first)
}

/// The child of `parent` of `kind`, refusing a second one (see [`one`]).
fn child<R: Read + Seek>(
    src: &mut Source<R>,
    parent: Atom,
    kind: &[u8; 4],
) -> Result<Option<Atom>> {
    one(&atoms(src, parent.body, parent.end)?, kind)
}

/// Follow a path of boxes down from `parent`, refusing a second box of the
/// same kind at any level.
fn path<R: Read + Seek>(
    src: &mut Source<R>,
    parent: Atom,
    kinds: &[&[u8; 4]],
) -> Result<Option<Atom>> {
    let mut at = parent;
    for k in kinds {
        match child(src, at, k)? {
            Some(a) => at = a,
            None => return Ok(None),
        }
    }
    Ok(Some(at))
}

fn read_body<R: Read + Seek>(src: &mut Source<R>, a: Atom, cap: u64) -> Result<Vec<u8>> {
    Ok(src.read_vec(a.body, a.len().min(cap))?)
}

fn be16(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(i..i + 2)?.try_into().ok()?))
}
fn be32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}
fn be64(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

fn short(what: &str) -> Error {
    Error::Malformed(format!("MP4 {what} box is too short"))
}

/// One entry of an edit list, in the movie's timescale.
struct Edit {
    duration: u64,
    media_time: i64,
    rate: i32,
}

struct Track {
    timescale: u32,
    edits: Vec<Edit>,
    /// `stts` as `(count, delta)` runs, see [`timing`].
    timing: Vec<(u64, u32)>,
    entry: Atom,
    stbl: Atom,
}

/// Sample entries that hold audio: everything FFmpeg's or symphonia's MP4
/// demuxer reads as audio, and the ISO ones. A track with one of these is
/// audio whatever its handler says, because symphonia doesn't look at the
/// handler at all.
const AUDIO_ENTRIES: &[&[u8; 4]] = &[
    // AAC, ALAC, FLAC, Opus and MPEG audio
    b"mp4a", b"alac", b"fLaC", b"Opus", b"opus", b".mp1", b".mp2", b".mp3", b"mp3 ",
    // Dolby, DTS, MPEG-H and Apple's APAC
    b"ac-3", b"sac3", b"ec-3", b"ac-4", b"mlpa", b"dtsc", b"dtsh", b"dtsl", b"dtse", b"DTS ",
    b"mha1", b"mha2", b"mhm1", b"mhm2", b"apac", // PCM
    b"lpcm", b"sowt", b"twos", b"raw ", b"NONE", b"in24", b"in32", b"42ni", b"23ni", b"fl32",
    b"fl64", b"ulaw", b"alaw", b"ipcm", b"fpcm",
    // Speech codecs and old QuickTime ones
    b"ima4", b"samr", b"sawb", b"sevc", b"ssmv", b"sqcp", b"Qclp", b"Qclq", b"QDM2", b"QDMC",
    b"MAC3", b"MAC6", b"agsm", b"ilbc", b"nmos", b"NELL", b"vdva", b"dvca", b"spex", b"SPXN",
    b"vorb",
    // symphonia reads a bare QuickTime `wave` box as a sample entry, taking
    // the codec from the `esds` inside it.
    b"wave",
];

/// Encrypted audio entries. They're audio too, so a track holding one comes
/// back as unsupported rather than getting skipped.
const ENCRYPTED_ENTRIES: &[&[u8; 4]] = &[b"enca", b"drms"];

/// Whether a sample entry holds audio. On top of the list, FFmpeg reads `ms`
/// or `TS` followed by a WAV format tag as audio, unless the handler says
/// video (that keeps TechSmith's `TSCC` video out).
fn is_audio_entry(kind: &[u8; 4], video_handler: bool) -> bool {
    AUDIO_ENTRIES.contains(&kind)
        || ENCRYPTED_ENTRIES.contains(&kind)
        || (!video_handler && matches!(&kind[..2], b"ms" | b"TS"))
}

struct Movie {
    timescale: u32,
    tracks: Vec<Track>,
}

fn movie<R: Read + Seek>(src: &mut Source<R>, start: u64) -> Result<Movie> {
    let top = atoms(src, start, src.len())?;
    if find(&top, b"moof").is_some() {
        return Err(Error::Unsupported("fragmented MP4".into()));
    }
    // We don't read ftyp, but FFmpeg's brand check decides how it reads a
    // QuickTime sound description.
    one(&top, b"ftyp")?;
    let moov = one(&top, b"moov")?.ok_or_else(|| Error::Malformed("MP4 has no moov box".into()))?;
    let boxes = atoms(src, moov.body, moov.end)?;
    if find(&boxes, b"mvex").is_some() {
        return Err(Error::Unsupported("fragmented MP4".into()));
    }

    let mvhd =
        one(&boxes, b"mvhd")?.ok_or_else(|| Error::Malformed("MP4 has no mvhd box".into()))?;
    let b = read_body(src, mvhd, 32)?;
    let timescale = match b.first() {
        Some(1) => be32(&b, 20),
        _ => be32(&b, 12),
    }
    .ok_or_else(|| short("mvhd"))?;

    let mut tracks = Vec::new();
    for trak in boxes.iter().filter(|a| &a.kind == b"trak") {
        let kids = atoms(src, trak.body, trak.end)?;
        let Some(mdia) = one(&kids, b"mdia")? else {
            continue;
        };
        let handler = match child(src, mdia, b"hdlr")? {
            Some(hdlr) => read_body(src, hdlr, 12)?.get(8..12).map(<[u8]>::to_vec),
            None => None,
        };
        let sound = handler.as_deref() == Some(b"soun".as_slice());
        let video = handler.as_deref() == Some(b"vide".as_slice());
        let stbl = path(src, mdia, &[b"minf", b"stbl"])?;
        let stsd = match stbl {
            Some(stbl) => child(src, stbl, b"stsd")?,
            None => None,
        };
        let entries = match stsd {
            Some(stsd) => atoms(src, stsd.body + 8, stsd.end)?,
            None => Vec::new(),
        };
        // Any entry counts here, not just the first, because a player can
        // switch descriptions per chunk. Below, more than one is refused.
        if !sound && !entries.iter().any(|e| is_audio_entry(&e.kind, video)) {
            continue;
        }
        // Players read tkhd, even though we don't.
        one(&kids, b"tkhd")?;
        let stbl = stbl.ok_or_else(|| short("stbl"))?;
        let stsd = stsd.ok_or_else(|| short("stsd"))?;
        let declared = be32(&read_body(src, stsd, 8)?, 4).ok_or_else(|| short("stsd"))?;
        let entry = match entries.as_slice() {
            [] => return Err(short("stsd")),
            [e] if declared == 1 => *e,
            _ => {
                return Err(Error::Malformed(
                    "MP4 audio track doesn't have exactly one sample description".into(),
                ));
            }
        };
        if ENCRYPTED_ENTRIES.contains(&&entry.kind) {
            return Err(Error::Unsupported("encrypted MP4 audio".into()));
        }

        // Only the timescale. mdhd's duration isn't hashed and nothing checks
        // it against the samples, so the stts sum stands in for it.
        let mdhd = child(src, mdia, b"mdhd")?.ok_or_else(|| short("mdhd"))?;
        let b = read_body(src, mdhd, 24)?;
        let ts = match b.first() {
            Some(1) => be32(&b, 20),
            _ => be32(&b, 12),
        }
        .ok_or_else(|| short("mdhd"))?;

        let mut edits = Vec::new();
        let elst = match one(&kids, b"edts")? {
            Some(edts) => child(src, edts, b"elst")?,
            None => None,
        };
        if let Some(elst) = elst {
            let b = read_body(src, elst, 1 << 20)?;
            let v1 = b.first() == Some(&1);
            let count = be32(&b, 4).ok_or_else(|| short("elst"))? as usize;
            let step = if v1 { 20 } else { 12 };
            for i in 0..count {
                let at = 8 + i * step;
                let edit = if v1 {
                    be64(&b, at)
                        .zip(be64(&b, at + 8))
                        .zip(be32(&b, at + 16))
                        .map(|((d, t), r)| Edit {
                            duration: d,
                            media_time: t as i64,
                            rate: r as i32,
                        })
                } else {
                    be32(&b, at)
                        .zip(be32(&b, at + 4))
                        .zip(be32(&b, at + 8))
                        .map(|((d, t), r)| Edit {
                            duration: d as u64,
                            media_time: t as i32 as i64,
                            rate: r as i32,
                        })
                };
                edits.push(edit.ok_or_else(|| short("elst"))?);
            }
        }
        // With a zero timescale on either side an edit list doesn't mean
        // anything, and players each make up their own answer.
        if !edits.is_empty() && (timescale == 0 || ts == 0) {
            return Err(Error::Malformed(
                "MP4 edit list with a zero timescale".into(),
            ));
        }
        // FFmpeg moves samples by their composition offsets before it cuts
        // them to the edit list, and symphonia ignores the offsets. Audio
        // doesn't have them, so any that do something get refused.
        if !edits.is_empty() && composition_offsets(src, stbl)? {
            return Err(Error::Malformed(
                "MP4 audio track has composition offsets (ctts) under an edit list".into(),
            ));
        }

        tracks.push(Track {
            timescale: ts,
            edits,
            timing: timing(src, stbl)?,
            entry,
            stbl,
        });
    }
    if tracks.is_empty() {
        return Err(Error::NoAudio);
    }
    Ok(Movie { timescale, tracks })
}

/// Whether `ctts` moves any sample.
fn composition_offsets<R: Read + Seek>(src: &mut Source<R>, stbl: Atom) -> Result<bool> {
    let Some(ctts) = child(src, stbl, b"ctts")? else {
        return Ok(false);
    };
    let b = read_body(src, ctts, 8)?;
    let n = be32(&b, 4).ok_or_else(|| short("ctts"))? as u64;
    if n * 8 > ctts.len().saturating_sub(8) {
        return Err(short("ctts"));
    }
    let mut moved = false;
    src.visit(ctts.body + 8, n * 8, 8, |entries| {
        moved |= entries
            .chunks_exact(8)
            .any(|e| e[..4] != [0; 4] && e[4..] != [0; 4]);
        Ok(())
    })?;
    Ok(moved)
}

/// The sample durations in `stts`, as `(count, delta)` runs. Empty entries
/// go and neighbours with the same delta get merged, so the same timing with
/// its runs split up differently comes out the same.
fn timing<R: Read + Seek>(src: &mut Source<R>, stbl: Atom) -> Result<Vec<(u64, u32)>> {
    let stts = child(src, stbl, b"stts")?
        .ok_or_else(|| Error::Malformed("MP4 track has no sample durations".into()))?;
    let b = read_body(src, stts, 8)?;
    let n = be32(&b, 4).ok_or_else(|| short("stts"))? as u64;
    if n * 8 > stts.len().saturating_sub(8) {
        return Err(short("stts"));
    }
    let mut runs: Vec<(u64, u32)> = Vec::new();
    for e in src.read_vec(stts.body + 8, n * 8)?.chunks_exact(8) {
        let count = u32::from_be_bytes(e[0..4].try_into().unwrap()) as u64;
        let delta = u32::from_be_bytes(e[4..8].try_into().unwrap());
        if count == 0 {
            continue;
        }
        match runs.last_mut() {
            Some((n, d)) if *d == delta && n.checked_add(count).is_some() => *n += count,
            _ => runs.push((count, delta)),
        }
    }
    Ok(runs)
}

/// Where the child boxes of a sound sample entry start, which depends on the
/// QuickTime sound description version.
fn entry_children<R: Read + Seek>(src: &mut Source<R>, entry: Atom) -> Result<Vec<Atom>> {
    let b = read_body(src, entry, 28)?;
    let at = match be16(&b, 8) {
        Some(1) => 44,
        Some(2) => 64,
        _ => 28,
    };
    atoms(src, entry.body + at, entry.end)
}

/// Find a codec config box among the entry's children, or inside a QuickTime
/// `wave` box. More than one is `Malformed`: we'd only hash one of them, and
/// FFmpeg lets the last one win.
fn config<R: Read + Seek>(
    src: &mut Source<R>,
    children: &[Atom],
    kind: &[u8; 4],
) -> Result<Option<Atom>> {
    let twice = |k: &[u8; 4]| {
        Error::Malformed(format!(
            "MP4 sample entry has more than one '{}' box",
            fourcc(k)
        ))
    };
    let mut found: Vec<Atom> = children
        .iter()
        .filter(|a| &a.kind == kind)
        .copied()
        .collect();
    let waves: Vec<Atom> = children
        .iter()
        .filter(|a| &a.kind == b"wave")
        .copied()
        .collect();
    match waves.as_slice() {
        [] => {}
        [wave] => found.extend(
            atoms(src, wave.body, wave.end)?
                .into_iter()
                .filter(|a| &a.kind == kind),
        ),
        _ => return Err(twice(b"wave")),
    }
    match found.as_slice() {
        [] => Ok(None),
        [a] => Ok(Some(*a)),
        _ => Err(twice(kind)),
    }
}

/// An MPEG-4 descriptor: tag, then a length in up to four 7-bit bytes.
fn descriptor(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *b.first()?;
    let mut len = 0usize;
    let mut i = 1;
    loop {
        let byte = *b.get(i)?;
        len = len << 7 | (byte & 0x7F) as usize;
        i += 1;
        if byte & 0x80 == 0 || i > 4 {
            break;
        }
    }
    let rest = &b[i..];
    let len = len.min(rest.len());
    Some((tag, &rest[..len], &rest[len..]))
}

/// The object type and AudioSpecificConfig from an `esds` body. The bitrate
/// and buffer fields around them get rewritten by remuxers, so they're left
/// out.
fn esds_config(b: &[u8]) -> Option<Vec<u8>> {
    let (tag, es, _) = descriptor(b.get(4..)?)?;
    if tag != 3 {
        return None;
    }
    let flags = *es.get(2)?;
    let mut p = 3;
    if flags & 0x80 != 0 {
        p += 2;
    }
    if flags & 0x40 != 0 {
        p += 1 + *es.get(p)? as usize;
    }
    if flags & 0x20 != 0 {
        p += 2;
    }
    let mut rest = es.get(p..)?;
    while let Some((tag, body, next)) = descriptor(rest) {
        if tag == 4 {
            let object_type = *body.first()?;
            let mut out = vec![object_type];
            let mut sub = body.get(13..).unwrap_or(&[]);
            while let Some((tag, dsi, next)) = descriptor(sub) {
                if tag == 5 {
                    out.extend_from_slice(dsi);
                    break;
                }
                sub = next;
            }
            return Some(out);
        }
        rest = next;
    }
    None
}

/// ALAC's magic cookie (after the `alac` box's version and flags).
fn alac_cookie<R: Read + Seek>(src: &mut Source<R>, children: &[Atom]) -> Result<Vec<u8>> {
    let a = config(src, children, b"alac")?.ok_or_else(|| short("alac"))?;
    let b = read_body(src, a, 4 + 24)?;
    b.get(4..28)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| short("alac"))
}

fn flac_streaminfo<R: Read + Seek>(src: &mut Source<R>, children: &[Atom]) -> Result<Vec<u8>> {
    let a = config(src, children, b"dfLa")?.ok_or_else(|| short("dfLa"))?;
    let b = read_body(src, a, 4 + 4 + 34)?;
    // Version and flags, then a metadata block header, then STREAMINFO.
    b.get(8..42)
        .filter(|_| b[4] & 0x7F == 0)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| short("dfLa"))
}

/// The codec and its decoder setup, as it goes into the hash.
fn codec_header<R: Read + Seek>(src: &mut Source<R>, entry: Atom) -> Result<Vec<u8>> {
    let children = entry_children(src, entry)?;
    if find(&children, b"sinf").is_some() {
        return Err(Error::Unsupported("encrypted MP4 audio".into()));
    }
    let mut out = entry.kind.to_vec();
    match &entry.kind {
        b"mp4a" => {
            if let Some(esds) = config(src, &children, b"esds")? {
                let b = read_body(src, esds, 1 << 16)?;
                match esds_config(&b) {
                    Some(c) => out.extend(c),
                    None => out.extend(b),
                }
                return Ok(out);
            }
        }
        b"alac" => {
            let c = alac_cookie(src, &children)?;
            // Everything but maxFrameBytes (12..16) and avgBitRate (16..20),
            // which are encoder statistics.
            out.extend_from_slice(&c[0..12]);
            out.extend_from_slice(&c[20..24]);
            return Ok(out);
        }
        b"Opus" => {
            if let Some(d) = config(src, &children, b"dOps")? {
                out.extend(read_body(src, d, 1 << 12)?);
                return Ok(out);
            }
        }
        b"fLaC" => {
            let si = flac_streaminfo(src, &children)?;
            out.extend(flac::canonical_streaminfo(&si)?);
            return Ok(out);
        }
        _ => {}
    }
    // Anything else: the sound description's own format fields, then every
    // child box apart from the bitrate box.
    //
    // QuickTime's version 1 and 2 descriptions carry more after the version 0
    // fields: v1 has its packet and frame sizes, and v2 has the real rate,
    // channel count, bit depth and LPCM flags (the old slots just hold
    // constants). Those count too. The version goes in first and every child
    // goes in with its length, so one layout can't pass for another.
    let b = read_body(src, entry, 64)?;
    let version = be16(&b, 8).unwrap_or(0);
    out.extend(version.to_le_bytes());
    if let Some(fields) = b.get(16..28) {
        out.extend_from_slice(&fields[..4]); // channels, sample size
        out.extend_from_slice(&fields[8..12]); // sample rate
    }
    let extra = match version {
        1 => 28..44,
        2 => 28..64,
        _ => 0..0,
    };
    out.extend_from_slice(b.get(extra).ok_or_else(|| short("sound sample entry"))?);
    for c in children.iter().filter(|c| &c.kind != b"btrt") {
        out.extend(c.kind);
        out.extend(c.len().to_le_bytes());
        out.extend(read_body(src, *c, 1 << 16)?);
    }
    Ok(out)
}

/// The edit list in the track's timescale, or nothing if it's the trivial
/// "play everything from the start" list that some muxers always write.
///
/// "Everything" is the stts sum. If stts doesn't cover exactly the `samples`
/// there are, players have to guess the timing of the rest, so a full-length
/// edit isn't clearly a no-op and it gets hashed.
///
/// A list that counts goes in as its edit count, the edits, then the stts
/// runs they're measured on. Without an edit list on top, the timing doesn't
/// change what's played, and a remux that rewrites the last sample's duration
/// shouldn't change the hash.
fn gapless(movie_timescale: u32, t: &Track, samples: u64) -> Vec<u8> {
    // movie() has already refused an edit list with a zero timescale.
    let to_media = |d: u64| d as u128 * t.timescale as u128 / movie_timescale.max(1) as u128;
    let count: u128 = t.timing.iter().map(|&(n, _)| n as u128).sum();
    let length: u128 = t.timing.iter().map(|&(n, d)| n as u128 * d as u128).sum();
    let trivial = match t.edits.as_slice() {
        [] => true,
        [e] => {
            e.media_time == 0
                && e.rate == 0x10000
                && count == samples as u128
                && to_media(e.duration) >= length
        }
        _ => false,
    };
    if trivial {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(4 + t.edits.len() * 20 + t.timing.len() * 12);
    // elst's own count is a u32, so this can't truncate.
    out.extend((t.edits.len() as u32).to_le_bytes());
    for e in &t.edits {
        out.extend(e.media_time.to_le_bytes());
        out.extend((to_media(e.duration).min(u64::MAX as u128) as u64).to_le_bytes());
        out.extend(e.rate.to_le_bytes());
    }
    for &(n, delta) in &t.timing {
        out.extend(n.to_le_bytes());
        out.extend(delta.to_le_bytes());
    }
    out
}

/// The `chan` box (speaker layout), straight in the sample entry or inside
/// `wave`. A second one is `Malformed`, like any other config box.
fn channel_layout<R: Read + Seek>(src: &mut Source<R>, entry: Atom) -> Result<Option<Atom>> {
    let children = entry_children(src, entry)?;
    config(src, &children, b"chan")
}

enum Sizes {
    Fixed(u32),
    Table(Vec<u32>),
}

/// Where every sample is: `(offset, size)` in decode order, as chunk runs.
struct Samples {
    sizes: Sizes,
    count: u64,
    /// `(offset, first sample, number of samples)` for each chunk.
    chunks: Vec<(u64, u64, u64)>,
}

impl Samples {
    fn size(&self, i: u64) -> u64 {
        match &self.sizes {
            Sizes::Fixed(s) => *s as u64,
            Sizes::Table(t) => t[i as usize] as u64,
        }
    }

    fn bytes(&self, first: u64, n: u64) -> u64 {
        match &self.sizes {
            Sizes::Fixed(s) => *s as u64 * n,
            Sizes::Table(t) => t[first as usize..(first + n) as usize]
                .iter()
                .map(|&s| s as u64)
                .sum(),
        }
    }
}

fn samples<R: Read + Seek>(src: &mut Source<R>, stbl: Atom) -> Result<Samples> {
    let boxes = atoms(src, stbl.body, stbl.end)?;
    // One of each table. stsz and stz2 are two ways of writing the same one,
    // and so are stco and co64, so both of a pair is two tables as well. We
    // don't read ctts, but players time samples with it.
    let (stsz, stz2) = (one(&boxes, b"stsz")?, one(&boxes, b"stz2")?);
    let (stco, co64) = (one(&boxes, b"stco")?, one(&boxes, b"co64")?);
    one(&boxes, b"ctts")?;
    if (stsz.is_some() && stz2.is_some()) || (stco.is_some() && co64.is_some()) {
        return Err(Error::Malformed(
            "MP4 track has two sample size or chunk offset tables".into(),
        ));
    }

    let (sizes, count) = if let Some(stsz) = stsz {
        let b = read_body(src, stsz, 12)?;
        let size = be32(&b, 4).ok_or_else(|| short("stsz"))?;
        let count = be32(&b, 8).ok_or_else(|| short("stsz"))? as u64;
        if size != 0 {
            (Sizes::Fixed(size), count)
        } else {
            if count * 4 > stsz.len().saturating_sub(12) {
                return Err(short("stsz"));
            }
            let t = src.read_vec(stsz.body + 12, count * 4)?;
            let t = t
                .chunks_exact(4)
                .map(|c| u32::from_be_bytes(c.try_into().unwrap()))
                .collect();
            (Sizes::Table(t), count)
        }
    } else if let Some(stz2) = stz2 {
        let b = read_body(src, stz2, 12)?;
        let field = *b.get(7).ok_or_else(|| short("stz2"))? as u64;
        let count = be32(&b, 8).ok_or_else(|| short("stz2"))? as u64;
        if !matches!(field, 4 | 8 | 16) {
            return Err(Error::Malformed(format!("MP4 stz2 field size {field}")));
        }
        let bytes = (count * field).div_ceil(8);
        if bytes > stz2.len().saturating_sub(12) {
            return Err(short("stz2"));
        }
        let raw = src.read_vec(stz2.body + 12, bytes)?;
        let t = (0..count as usize)
            .map(|i| match field {
                4 => ((raw[i / 2] >> if i % 2 == 0 { 4 } else { 0 }) & 0xF) as u32,
                8 => raw[i] as u32,
                _ => u16::from_be_bytes([raw[2 * i], raw[2 * i + 1]]) as u32,
            })
            .collect();
        (Sizes::Table(t), count)
    } else {
        return Err(Error::Malformed("MP4 track has no sample sizes".into()));
    };

    let offsets: Vec<u64> = if let Some(stco) = stco {
        let b = read_body(src, stco, 8)?;
        let n = be32(&b, 4).ok_or_else(|| short("stco"))? as u64;
        if n * 4 > stco.len().saturating_sub(8) {
            return Err(short("stco"));
        }
        src.read_vec(stco.body + 8, n * 4)?
            .chunks_exact(4)
            .map(|c| u32::from_be_bytes(c.try_into().unwrap()) as u64)
            .collect()
    } else if let Some(co64) = co64 {
        let b = read_body(src, co64, 8)?;
        let n = be32(&b, 4).ok_or_else(|| short("co64"))? as u64;
        if n * 8 > co64.len().saturating_sub(8) {
            return Err(short("co64"));
        }
        src.read_vec(co64.body + 8, n * 8)?
            .chunks_exact(8)
            .map(|c| u64::from_be_bytes(c.try_into().unwrap()))
            .collect()
    } else {
        return Err(Error::Malformed("MP4 track has no chunk offsets".into()));
    };

    let stsc = one(&boxes, b"stsc")?.ok_or_else(|| short("stsc"))?;
    let b = read_body(src, stsc, 8)?;
    let n = be32(&b, 4).ok_or_else(|| short("stsc"))? as u64;
    if n * 12 > stsc.len().saturating_sub(8) {
        return Err(short("stsc"));
    }
    let mut runs: Vec<(u64, u64)> = Vec::with_capacity(n as usize);
    for c in src.read_vec(stsc.body + 8, n * 12)?.chunks_exact(12) {
        let field = |i: usize| u32::from_be_bytes(c[i..i + 4].try_into().unwrap()) as u64;
        // There's only ever one sample description (movie() checks), so
        // anything pointing elsewhere is broken.
        if field(8) != 1 {
            return Err(Error::Malformed(
                "MP4 stsc points at a sample description that isn't there".into(),
            ));
        }
        runs.push((field(0), field(4)));
    }

    let mut chunks = Vec::with_capacity(offsets.len());
    let mut sample = 0u64;
    for (i, &(first, per)) in runs.iter().enumerate() {
        let next = runs.get(i + 1).map_or(offsets.len() as u64 + 1, |r| r.0);
        if first == 0 || next < first {
            return Err(Error::Malformed("MP4 stsc entries are out of order".into()));
        }
        for c in first..next.min(offsets.len() as u64 + 1) {
            if sample >= count {
                break;
            }
            let n = per.min(count - sample);
            chunks.push((offsets[(c - 1) as usize], sample, n));
            sample += n;
        }
    }
    let s = Samples {
        sizes,
        count: sample,
        chunks,
    };
    for &(offset, first, n) in &s.chunks {
        if offset.saturating_add(s.bytes(first, n)) > src.len() {
            return Err(Error::Malformed(
                "MP4 sample data runs past the end of the file".into(),
            ));
        }
    }
    Ok(s)
}

/// The sample tables of every track, once it's clear no two chunks share any
/// bytes, in the same track or across tracks. Muxers never do that, and a
/// file that points thousands of chunks at the same bytes would have us hash
/// them thousands of times, which is quadratic in the file size.
fn all_samples<R: Read + Seek>(src: &mut Source<R>, tracks: &[Track]) -> Result<Vec<Samples>> {
    let all = tracks
        .iter()
        .map(|t| samples(src, t.stbl))
        .collect::<Result<Vec<_>>>()?;
    let mut total = 0u64;
    let mut ranges = Vec::new();
    for s in &all {
        for &(offset, first, n) in &s.chunks {
            let bytes = s.bytes(first, n);
            total = total.saturating_add(bytes);
            if bytes > 0 {
                ranges.push((offset, bytes));
            }
        }
    }
    // The cheap check first: there can't be more sample data than file.
    if total > src.len() {
        return Err(Error::Malformed(
            "MP4 sample tables add up to more than the whole file".into(),
        ));
    }
    ranges.sort_unstable();
    // samples() has checked every chunk ends inside the file, so this can't
    // overflow.
    if ranges.windows(2).any(|w| w[0].0 + w[0].1 > w[1].0) {
        return Err(Error::Malformed("MP4 chunks overlap".into()));
    }
    Ok(all)
}

pub(crate) fn stream<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    d: &mut Digest,
) -> Result<()> {
    let m = movie(src, start)?;
    let all = all_samples(src, &m.tracks)?;
    for (t, s) in m.tracks.iter().zip(&all) {
        d.section(&codec_header(src, t.entry)?);
        // The speaker layout only goes in when there is one, so files without
        // it hash as they always have. It's marked with an all-ones length,
        // which no real section can have, so it can't be mistaken for the
        // edit list section that comes next otherwise.
        if let Some(chan) = channel_layout(src, t.entry)? {
            d.update(&u64::MAX.to_le_bytes());
            src.section(chan.body, chan.len(), d)?;
        }
        d.section(&gapless(m.timescale, t, s.count));

        // Sample sizes as runs of (size, count), so a fixed-size table and a
        // full table listing the same sizes hash the same.
        let mut runs = Vec::new();
        let mut run: Option<(u64, u64)> = None;
        for i in 0..s.count {
            let size = s.size(i);
            match &mut run {
                Some((sz, n)) if *sz == size => *n += 1,
                _ => {
                    if let Some((sz, n)) = run {
                        runs.extend(sz.to_le_bytes());
                        runs.extend(n.to_le_bytes());
                    }
                    run = Some((size, 1));
                }
            }
        }
        if let Some((sz, n)) = run {
            runs.extend(sz.to_le_bytes());
            runs.extend(n.to_le_bytes());
        }
        d.section(&runs);

        let total: u64 = s.chunks.iter().map(|&(_, f, n)| s.bytes(f, n)).sum();
        d.update(&total.to_le_bytes());
        for &(offset, first, n) in &s.chunks {
            src.copy_to(offset, s.bytes(first, n), d)?;
        }
    }
    Ok(())
}

/// Walks the samples in decode order, reading one at a time.
struct SampleCursor {
    chunk: usize,
    /// Which sample of the current chunk is next.
    within: u64,
    at: u64,
}

impl SampleCursor {
    fn new() -> Self {
        Self {
            chunk: 0,
            within: 0,
            at: 0,
        }
    }

    fn next<R: Read + Seek>(
        &mut self,
        src: &mut Source<R>,
        s: &Samples,
    ) -> Result<Option<Vec<u8>>> {
        loop {
            let Some(&(offset, first, n)) = s.chunks.get(self.chunk) else {
                return Ok(None);
            };
            if self.within == n {
                self.chunk += 1;
                self.within = 0;
                continue;
            }
            if self.within == 0 {
                self.at = offset;
            }
            let size = s.size(first + self.within);
            let bytes = src.read_vec(self.at, size)?;
            self.within += 1;
            self.at += size;
            return Ok(Some(bytes));
        }
    }
}

pub(crate) fn pcm<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    out: &mut PcmWriter,
) -> Result<()> {
    let m = movie(src, start)?;
    let [t] = m.tracks.as_slice() else {
        return Err(Error::Unsupported(
            "decoded hashing of MP4 files with more than one audio track".into(),
        ));
    };
    let children = entry_children(src, t.entry)?;
    match &t.entry.kind {
        b"alac" => {
            let cookie = alac_cookie(src, &children)?;
            let info = alac::StreamInfo::from_cookie(&cookie)
                .map_err(|e| Error::Malformed(format!("ALAC: {e:?}")))?;
            let bits = info.bit_depth();
            if info.max_frames_per_packet() > 1 << 16
                || !(1..=8).contains(&info.channels())
                || !matches!(bits, 16 | 20 | 24 | 32)
            {
                return Err(Error::Malformed("ALAC setup has implausible values".into()));
            }
            out.begin(Spec {
                sample_rate: info.sample_rate(),
                channels: info.channels() as u16,
                bits: bits as u16,
                kind: Kind::Int,
            });
            let mut buf = vec![0i32; info.max_samples_per_packet() as usize];
            let mut decoder = alac::Decoder::new(info);
            let s = all_samples(src, &m.tracks)?.remove(0);
            let mut cursor = SampleCursor::new();
            while let Some(packet) = cursor.next(src, &s)? {
                let n = guard("ALAC", || {
                    decoder
                        .decode_packet(&packet, &mut buf)
                        .map(|s| s.len())
                        .map_err(|e| Error::Malformed(format!("ALAC: {e:?}")))
                })?;
                for &v in &buf[..n] {
                    out.push(v >> (32 - bits as u32)); // the decoder left-justifies
                }
            }
            Ok(())
        }
        b"fLaC" => {
            let si = flac_streaminfo(src, &children)?;
            let s = all_samples(src, &m.tracks)?.remove(0);
            let mut cursor = SampleCursor::new();
            flac::decode_frames(&si, || cursor.next(src, &s), out)
        }
        b"mp4a" => Err(Error::Lossy("AAC")),
        b"Opus" => Err(Error::Lossy("Opus")),
        b".mp3" => Err(Error::Lossy("MP3")),
        b"ac-3" => Err(Error::Lossy("AC-3")),
        b"ec-3" => Err(Error::Lossy("E-AC-3")),
        other => Err(Error::Unsupported(format!(
            "decoded hashing of '{}' audio in MP4",
            fourcc(other)
        ))),
    }
}
