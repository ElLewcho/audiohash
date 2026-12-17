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

        if avail >= 32 {
            let mut f = [0u8; 32];
            src.read_exact_at(end - 32, &mut f)?;
            if &f[0..8] == b"APETAGEX" {
                let size = u32::from_le_bytes(f[12..16].try_into().unwrap()) as u64;
                let flags = u32::from_le_bytes(f[20..24].try_into().unwrap());
                let header = if flags & (1 << 31) != 0 { 32 } else { 0 };
                let total = size + header;
                if size >= 32 && total <= avail {
                    end -= total;
                    continue;
                }
            }
        }

        if avail >= 15 {
            let mut f = [0u8; 15];
            src.read_exact_at(end - 15, &mut f)?;
            if &f[6..15] == b"LYRICS200" {
                let digits = std::str::from_utf8(&f[0..6]).ok();
                if let Some(size) = digits.and_then(|d| d.parse::<u64>().ok()) {
                    let total = size + 15;
                    if total <= avail {
                        end -= total;
                        continue;
                    }
                }
            }
        }

        if avail >= 10 {
            let mut f = [0u8; 10];
            src.read_exact_at(end - 10, &mut f)?;
            if &f[0..3] == b"3DI" && f[6..10].iter().all(|b| b & 0x80 == 0) {
                let total = syncsafe(&f[6..10]) + 20;
                if total <= avail {
                    end -= total;
                    continue;
                }
            }
        }

        return Ok(end);
    }
}
