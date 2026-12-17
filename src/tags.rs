//! Tag formats that get bolted onto the front or back of MP3 and FLAC files.

use std::io::{self, Read, Seek};

use crate::source::Source;

fn syncsafe(b: &[u8]) -> u64 {
    b.iter().fold(0, |acc, &x| (acc << 7) | (x & 0x7F) as u64)
}

/// Skip any ID3v2 tags at `pos` (there can be more than one). Returns where the
/// next thing starts.
pub(crate) fn skip_id3v2<R: Read + Seek>(src: &mut Source<R>, mut pos: u64) -> io::Result<u64> {
    loop {
        let mut h = [0u8; 10];
        if src.read_upto(pos, &mut h)? < 10 {
            return Ok(pos);
        }
        let valid = &h[0..3] == b"ID3"
            && h[3] != 0xFF
            && h[4] != 0xFF
            && h[6..10].iter().all(|b| b & 0x80 == 0);
        if !valid {
            return Ok(pos);
        }
        let footer = if h[5] & 0x10 != 0 { 10 } else { 0 };
        pos = (pos + 10 + syncsafe(&h[6..10]) + footer).min(src.len());
    }
}

/// Strip tags from the end of `[start, end)`: ID3v1, APEv1/v2, Lyrics3v2 and
/// appended ID3v2, in any order and any number. Returns the new end.
///
/// A footer on its own isn't enough. Anyone can write `APETAGEX` and a big
/// size after some extra audio, and players would still play that audio, so
/// every tag has to hold together: an APE tag's header and items, a Lyrics3
/// tag's fields, an ID3v2 tag's header. Anything that doesn't stays in the
/// audio and gets hashed. The formats then check that what's left over holds
/// no audio either (`mp3::stream`, `flac::layout`, `ogg`).
pub(crate) fn trailing_tags_start<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    mut end: u64,
) -> io::Result<u64> {
    loop {
        let avail = end.saturating_sub(start);

        if avail >= 128 {
            let mut b = [0u8; 3];
            src.read_exact_at(end - 128, &mut b)?;
            if &b == b"TAG" {
                end -= 128;
                continue;
            }
        }

        if let Some(total) = ape_tag(src, end, avail)? {
            end -= total;
            continue;
        }
        if let Some(total) = lyrics3_tag(src, end, avail)? {
            end -= total;
            continue;
        }
        if let Some(total) = appended_id3v2(src, end, avail)? {
            end -= total;
            continue;
        }
        return Ok(end);
    }
}

/// The length of an APEv1 or APEv2 tag ending at `end`, if there's a real one.
fn ape_tag<R: Read + Seek>(src: &mut Source<R>, end: u64, avail: u64) -> io::Result<Option<u64>> {
    if avail < 32 {
        return Ok(None);
    }
    let mut f = [0u8; 32];
    src.read_exact_at(end - 32, &mut f)?;
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    if &f[0..8] != b"APETAGEX" {
        return Ok(None);
    }
    let version = u32_at(&f, 8);
    let size = u32_at(&f, 12) as u64; // items plus this footer
    let count = u32_at(&f, 16);
    let flags = u32_at(&f, 20);
    const HAS_HEADER: u32 = 1 << 31;
    const IS_HEADER: u32 = 1 << 29;
    if !matches!(version, 1000 | 2000) || size < 32 || flags & IS_HEADER != 0 {
        return Ok(None);
    }
    let header = version == 2000 && flags & HAS_HEADER != 0;
    let total = size + if header { 32 } else { 0 };
    if total > avail {
        return Ok(None);
    }

    if header {
        let mut h = [0u8; 32];
        src.read_exact_at(end - total, &mut h)?;
        let same = &h[0..8] == b"APETAGEX"
            && u32_at(&h, 8) == version
            && u32_at(&h, 12) as u64 == size
            && u32_at(&h, 16) == count
            && u32_at(&h, 20) & IS_HEADER != 0;
        if !same {
            return Ok(None);
        }
    }

    // The items have to fill the space between header and footer exactly.
    let items_len = size - 32;
    let mut r = io::BufReader::new(src.reader_at(end - size)?.take(items_len));
    let mut used = 0u64;
    for _ in 0..count {
        let mut head = [0u8; 8];
        if r.read_exact(&mut head).is_err() {
            return Ok(None);
        }
        let value_len = u32_at(&head, 0) as u64;
        let mut key_len = 0u64;
        loop {
            let mut c = [0u8; 1];
            if r.read_exact(&mut c).is_err() {
                return Ok(None);
            }
            match c[0] {
                0 => break,
                0x20..=0x7E if key_len < 255 => key_len += 1,
                _ => return Ok(None),
            }
        }
        if key_len == 0 {
            return Ok(None);
        }
        used += 8 + key_len + 1;
        if value_len > items_len - used {
            return Ok(None);
        }
        // Skip the value without reading it all into memory.
        if io::copy(&mut (&mut r).take(value_len), &mut io::sink())? != value_len {
            return Ok(None);
        }
        used += value_len;
    }
    Ok((used == items_len).then_some(total))
}

/// The length of a Lyrics3v2 tag ending at `end`, if there's a real one.
fn lyrics3_tag<R: Read + Seek>(
    src: &mut Source<R>,
    end: u64,
    avail: u64,
) -> io::Result<Option<u64>> {
    if avail < 15 {
        return Ok(None);
    }
    let mut f = [0u8; 15];
    src.read_exact_at(end - 15, &mut f)?;
    if &f[6..15] != b"LYRICS200" || !f[0..6].iter().all(u8::is_ascii_digit) {
        return Ok(None);
    }
    let size: u64 = std::str::from_utf8(&f[0..6]).unwrap().parse().unwrap();
    let total = size + 15;
    if total > avail || size < 11 {
        return Ok(None);
    }
    // At most 999,999 bytes, so it's fine to read it whole.
    let body = src.read_vec(end - total, size)?;
    if &body[0..11] != b"LYRICSBEGIN" {
        return Ok(None);
    }
    // Then fields: a three-letter name, five digits of length, the data.
    let mut p = 11;
    while p < body.len() {
        let Some(head) = body.get(p..p + 8) else {
            return Ok(None);
        };
        if !head[0..3].iter().all(u8::is_ascii_uppercase)
            || !head[3..8].iter().all(u8::is_ascii_digit)
        {
            return Ok(None);
        }
        let len: usize = std::str::from_utf8(&head[3..8]).unwrap().parse().unwrap();
        p += 8 + len;
    }
    Ok((p == body.len()).then_some(total))
}

/// The length of an ID3v2.4 tag with a footer ending at `end`, if its header
/// is there to match.
fn appended_id3v2<R: Read + Seek>(
    src: &mut Source<R>,
    end: u64,
    avail: u64,
) -> io::Result<Option<u64>> {
    if avail < 20 {
        return Ok(None);
    }
    let mut f = [0u8; 10];
    src.read_exact_at(end - 10, &mut f)?;
    if &f[0..3] != b"3DI" || f[3] != 4 || f[6..10].iter().any(|b| b & 0x80 != 0) {
        return Ok(None);
    }
    let total = syncsafe(&f[6..10]) + 20;
    if total > avail {
        return Ok(None);
    }
    let mut h = [0u8; 10];
    src.read_exact_at(end - total, &mut h)?;
    // The header is the footer with `ID3` in place of `3DI`, and its flags
    // have to say there's a footer.
    let ok = &h[0..3] == b"ID3" && h[3..10] == f[3..10] && h[5] & 0x10 != 0;
    Ok(ok.then_some(total))
}
