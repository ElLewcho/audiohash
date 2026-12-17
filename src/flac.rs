//! FLAC.
//!
//! Stream mode hashes STREAMINFO and the audio frames. Every other metadata
//! block (VORBIS_COMMENT, PICTURE, PADDING, SEEKTABLE, APPLICATION…) is
//! ignored, as are ID3 tags that some tools glue onto either end.

use std::io::{Read, Seek};

use crate::digest::Digest;
use crate::pcm::{PcmWriter, Spec};
use crate::source::Source;
use crate::{Error, Result, tags};

struct Layout {
    streaminfo: (u64, u64),
    audio: (u64, u64),
}

fn layout<R: Read + Seek>(src: &mut Source<R>, start: u64) -> Result<Layout> {
    let mut magic = [0u8; 4];
    src.read_exact_at(start, &mut magic)?;
    if &magic != b"fLaC" {
        return Err(Error::Malformed("missing fLaC marker".into()));
    }

    let mut streaminfo = None;
    let mut pos = start + 4;
    loop {
        let mut h = [0u8; 4];
        src.read_exact_at(pos, &mut h)
            .map_err(|_| Error::Malformed("FLAC metadata runs past the end of the file".into()))?;
        let last = h[0] & 0x80 != 0;
        let kind = h[0] & 0x7F;
        let len = u32::from_be_bytes([0, h[1], h[2], h[3]]) as u64;
        let body = pos + 4;
        if kind == 127 {
            return Err(Error::Malformed("invalid FLAC metadata block type".into()));
        }
        if kind == 0 {
            streaminfo = Some((body, len));
        }
        pos = body + len;
        if pos > src.len() {
            return Err(Error::Malformed(
                "FLAC metadata runs past the end of the file".into(),
            ));
        }
        if last {
            break;
        }
    }

    let end = tags::trailing_tags_start(src, pos, src.len())?;
    Ok(Layout {
        streaminfo: streaminfo.ok_or_else(|| Error::Malformed("FLAC has no STREAMINFO".into()))?,
        audio: (pos, end - pos),
    })
}

pub(crate) fn stream<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    d: &mut Digest,
) -> Result<()> {
    let l = layout(src, start)?;
    src.section(l.streaminfo.0, l.streaminfo.1, d)?;
    src.section(l.audio.0, l.audio.1, d)
}

fn flac_err(e: claxon::Error) -> Error {
    match e {
        claxon::Error::IoError(e) => Error::Io(e),
        other => Error::Malformed(format!("FLAC: {other}")),
    }
}

pub(crate) fn pcm<R: Read + Seek>(
    src: &mut Source<R>,
    start: u64,
    out: &mut PcmWriter,
) -> Result<()> {
    let l = layout(src, start)?;
    // Stop the decoder at the end of the audio, so a trailing ID3v1 tag isn't
    // mistaken for a broken frame.
    let end = l.audio.0 + l.audio.1;
    let reader = src.reader_at(start)?.take(end - start);
    let mut flac = claxon::FlacReader::new(reader).map_err(flac_err)?;

    let info = flac.streaminfo();
    let channels = info.channels;
    out.begin(Spec {
        sample_rate: info.sample_rate,
        channels: channels as u16,
        bits: info.bits_per_sample as u16,
    });

    let mut blocks = flac.blocks();
    let mut buffer = Vec::new();
    while let Some(block) = blocks.read_next_or_eof(buffer).map_err(flac_err)? {
        for i in 0..block.duration() {
            for ch in 0..channels {
                out.push(block.sample(ch, i));
            }
        }
        buffer = block.into_buffer();
    }
    Ok(())
}
