//! Hash the audio, not the tags.
//!
//! Two copies of a track with different tags, artwork or padding are different
//! files, but they've got the same audio in them. `audiohash` hashes the audio
//! and skips the rest.
//!
//! ```no_run
//! let hash = audiohash::hash("track.flac")?;
//! println!("{hash}"); // ah1:stream:blake3:…
//! # Ok::<(), audiohash::Error>(())
//! ```
//!
//! There are three modes:
//!
//! | Mode             | Same hash when…                                          |
//! |------------------|----------------------------------------------------------|
//! | [`Mode::File`]   | the files match byte for byte (same output as `b3sum`)   |
//! | [`Mode::Stream`] | the encoded audio matches, whatever the tags say         |
//! | [`Mode::Pcm`]    | the decoded samples match, across lossless formats       |
//!
//! It handles WAV (including RF64 and WAVE_FORMAT_EXTENSIBLE), AIFF and AIFF-C,
//! FLAC and MP3. Files get read in fixed-size chunks, so memory use stays flat
//! however big the file is.
#![forbid(unsafe_code)]

mod aiff;
mod digest;
mod flac;
mod mp3;
mod pcm;
mod source;
mod tags;
mod wav;

use std::fmt;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{self, Read, Seek};
use std::path::Path;

pub use digest::Algorithm;
use digest::Digest;
use source::Source;

/// What the hash covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Every byte of the file. Finds exact duplicates.
    File,
    /// The encoded audio and what's needed to play it, without the tags.
    #[default]
    Stream,
    /// The decoded samples, in one standard layout. Lossless formats only.
    Pcm,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::File => "file",
            Mode::Stream => "stream",
            Mode::Pcm => "pcm",
        }
    }
}

/// A file format `audiohash` can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Format {
    Wav,
    Aiff,
    Flac,
    Mp3,
}

impl Format {
    /// Short lowercase name, as used inside stream hashes.
    pub fn name(self) -> &'static str {
        match self {
            Format::Wav => "wav",
            Format::Aiff => "aiff",
            Format::Flac => "flac",
            Format::Mp3 => "mp3",
        }
    }
}

/// How to hash.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    pub algorithm: Algorithm,
}

impl Options {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    pub fn algorithm(mut self, algorithm: Algorithm) -> Self {
        self.algorithm = algorithm;
        self
    }
}

/// A finished hash.
///
/// Prints as `ah1:<mode>:<algorithm>:<hex>`. The `ah1` is the version of what
/// goes into the hash. If that ever changes, the prefix changes too, so hashes
/// you've stored won't quietly stop matching.
///
/// Two hashes are equal when the mode, algorithm and digest match. The
/// detected [`format`](AudioHash::format) doesn't count, because in
/// [`Mode::Pcm`] a WAV and a FLAC of the same audio are meant to match.
#[derive(Clone, Debug)]
pub struct AudioHash {
    mode: Mode,
    algorithm: Algorithm,
    format: Option<Format>,
    digest: Vec<u8>,
}

impl AudioHash {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn algorithm(&self) -> Algorithm {
        self.algorithm
    }

    /// The detected format. `None` in [`Mode::File`], which doesn't look inside the file.
    pub fn format(&self) -> Option<Format> {
        self.format
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.digest
    }

    pub fn to_hex(&self) -> String {
        self.digest.iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl PartialEq for AudioHash {
    fn eq(&self, other: &Self) -> bool {
        self.mode == other.mode && self.algorithm == other.algorithm && self.digest == other.digest
    }
}

impl Eq for AudioHash {}

impl Hash for AudioHash {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.mode.hash(state);
        self.algorithm.hash(state);
        self.digest.hash(state);
    }
}

impl fmt::Display for AudioHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ah1:{}:{}:{}",
            self.mode.as_str(),
            self.algorithm.as_str(),
            self.to_hex()
        )
    }
}

/// Everything that can go wrong.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Io(io::Error),
    /// Not a format `audiohash` knows.
    UnknownFormat,
    /// A format it knows but can't hash yet, or can't hash in this mode.
    Unsupported(String),
    /// The file looks like a known format, but it's broken inside.
    Malformed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::UnknownFormat => f.write_str("unrecognised audio format"),
            Error::Unsupported(what) => write!(f, "unsupported: {what}"),
            Error::Malformed(what) => write!(f, "malformed file: {what}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Hash a file's audio stream with BLAKE3, using the default [`Options`].
pub fn hash(path: impl AsRef<Path>) -> Result<AudioHash> {
    hash_with(path, Options::default())
}

/// Hash a file with the given options.
pub fn hash_with(path: impl AsRef<Path>, options: Options) -> Result<AudioHash> {
    hash_reader(File::open(path)?, options)
}

/// Hash anything that's `Read + Seek`, like a `File` or a `Cursor<Vec<u8>>`.
pub fn hash_reader<R: Read + Seek>(reader: R, options: Options) -> Result<AudioHash> {
    let mut src = Source::new(reader)?;
    let mut digest = Digest::new(options.algorithm);

    let format = match options.mode {
        Mode::File => {
            let len = src.len();
            src.copy_to(0, len, &mut digest)?;
            None
        }
        Mode::Stream => {
            let (format, start) = detect(&mut src)?;
            digest.update(b"audiohash/1/stream/");
            digest.update(format.name().as_bytes());
            digest.update(&[0]);
            match format {
                Format::Wav => wav::stream(&mut src, start, &mut digest)?,
                Format::Aiff => aiff::stream(&mut src, start, &mut digest)?,
                Format::Flac => flac::stream(&mut src, start, &mut digest)?,
                Format::Mp3 => mp3::stream(&mut src, start, &mut digest)?,
            }
            Some(format)
        }
        Mode::Pcm => {
            let (format, start) = detect(&mut src)?;
            let mut out = pcm::PcmWriter::new(&mut digest);
            match format {
                Format::Wav => wav::pcm(&mut src, start, &mut out)?,
                Format::Aiff => aiff::pcm(&mut src, start, &mut out)?,
                Format::Flac => flac::pcm(&mut src, start, &mut out)?,
                Format::Mp3 => {
                    return Err(Error::Unsupported(
                        "decoded PCM hashing is only defined for lossless formats, and MP3 is lossy"
                            .into(),
                    ));
                }
            }
            out.finish();
            Some(format)
        }
    };

    Ok(AudioHash {
        mode: options.mode,
        algorithm: options.algorithm,
        format,
        digest: digest.finalize(),
    })
}

/// Work out the format from magic bytes. Returns the format and the offset its
/// container starts at (after any leading ID3v2 tags).
fn detect<R: Read + Seek>(src: &mut Source<R>) -> Result<(Format, u64)> {
    let start = tags::skip_id3v2(src, 0)?;
    let mut head = [0u8; 12];
    let n = src.read_upto(start, &mut head)?;
    let head = &head[..n];

    if n >= 12 && matches!(&head[0..4], b"RIFF" | b"RF64") && &head[8..12] == b"WAVE" {
        return Ok((Format::Wav, start));
    }
    if n >= 12 && &head[0..4] == b"FORM" && matches!(&head[8..12], b"AIFF" | b"AIFC") {
        return Ok((Format::Aiff, start));
    }
    if n >= 4 && &head[0..4] == b"fLaC" {
        return Ok((Format::Flac, start));
    }
    if n >= 4 && &head[0..4] == b"OggS" {
        return Err(Error::Unsupported(
            "Ogg (Vorbis/Opus) isn't supported yet".into(),
        ));
    }
    if n >= 8 && &head[4..8] == b"ftyp" {
        return Err(Error::Unsupported("MP4/M4A isn't supported yet".into()));
    }

    let end = tags::trailing_tags_start(src, start, src.len())?;
    if mp3::find_first_frame(src, start, end)?.is_some() {
        return Ok((Format::Mp3, start));
    }
    Err(Error::UnknownFormat)
}
