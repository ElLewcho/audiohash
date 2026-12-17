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
//! FLAC, MP3, Ogg (Vorbis, Opus and FLAC) and MP4/M4A (AAC, ALAC, Opus, FLAC
//! and more). Files get read in fixed-size chunks, so memory use stays flat
//! however big the file is.
//!
//! Stream mode hashes what's in the audio stream: the encoded audio, the format
//! details a decoder needs, and the trims a decoder applies itself (LAME's
//! encoder delay and padding, Opus pre-skip and output gain, MP4 edit lists).
//! It skips tags, artwork and padding. That includes tags a player can act on,
//! like ReplayGain (including the fields in LAME's header), R128 and iTunes'
//! `iTunSMPB` gapless tag, so two files with the same stream hash can still
//! play back differently in a player that reads those tags.
//!
//! Hashes are meant to be stored. They print as `ah1:<mode>:<algorithm>:<hex>`
//! and parse back with [`str::parse`], and with the `serde` feature they
//! serialise as that same string.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod aiff;
mod digest;
mod flac;
mod mp3;
mod mp4;
mod ogg;
mod pcm;
mod source;
mod tags;
mod wav;

use std::fmt;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{self, Cursor, Read, Seek};
use std::path::Path;
use std::str::FromStr;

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
    /// The name used in hash strings: `file`, `stream` or `pcm`.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::File => "file",
            Mode::Stream => "stream",
            Mode::Pcm => "pcm",
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Mode {
    type Err = ParseError;

    fn from_str(s: &str) -> std::result::Result<Self, ParseError> {
        match s {
            "file" => Ok(Mode::File),
            "stream" => Ok(Mode::Stream),
            "pcm" => Ok(Mode::Pcm),
            _ => Err(ParseError(format!("unknown mode {s:?}"))),
        }
    }
}

impl fmt::Display for Algorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Algorithm {
    type Err = ParseError;

    fn from_str(s: &str) -> std::result::Result<Self, ParseError> {
        match s {
            "blake3" => Ok(Algorithm::Blake3),
            "sha256" => Ok(Algorithm::Sha256),
            _ => Err(ParseError(format!("unknown algorithm {s:?}"))),
        }
    }
}

/// A file format `audiohash` can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Format {
    /// WAV, RF64 and WAVE_FORMAT_EXTENSIBLE.
    Wav,
    /// AIFF and AIFF-C.
    Aiff,
    /// Native FLAC.
    Flac,
    /// MPEG audio, layers I to III.
    Mp3,
    /// Ogg Vorbis, Opus or FLAC.
    Ogg,
    /// MP4, M4A and QuickTime audio.
    Mp4,
}

impl Format {
    /// Short lowercase name, as used inside stream hashes.
    pub fn name(self) -> &'static str {
        match self {
            Format::Wav => "wav",
            Format::Aiff => "aiff",
            Format::Flac => "flac",
            Format::Mp3 => "mp3",
            Format::Ogg => "ogg",
            Format::Mp4 => "mp4",
        }
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// How to hash.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Options {
    /// What the hash covers. Defaults to [`Mode::Stream`].
    pub mode: Mode,
    /// The hash function. Defaults to [`Algorithm::Blake3`].
    pub algorithm: Algorithm,
}

impl Options {
    /// The defaults: stream mode, BLAKE3.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the mode.
    pub fn mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    /// Set the hash function.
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
    /// The mode it was made with.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The hash function it was made with.
    pub fn algorithm(&self) -> Algorithm {
        self.algorithm
    }

    /// The detected format. `None` in [`Mode::File`], which doesn't look
    /// inside the file, and for hashes parsed from a string.
    pub fn format(&self) -> Option<Format> {
        self.format
    }

    /// The raw digest: 32 bytes for both algorithms.
    pub fn as_bytes(&self) -> &[u8] {
        &self.digest
    }

    /// The digest as lowercase hex.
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
        write!(f, "ah1:{}:{}:{}", self.mode, self.algorithm, self.to_hex())
    }
}

/// A string that isn't a valid hash, mode or algorithm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError(String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

impl FromStr for AudioHash {
    type Err = ParseError;

    fn from_str(s: &str) -> std::result::Result<Self, ParseError> {
        let mut parts = s.split(':');
        let (Some(version), Some(mode), Some(algorithm), Some(hex), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(ParseError(format!(
                "expected ah1:<mode>:<algorithm>:<hex>, got {s:?}"
            )));
        };
        if version != "ah1" {
            return Err(ParseError(format!("unknown hash version {version:?}")));
        }
        let mode = mode.parse()?;
        let algorithm = algorithm.parse()?;
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ParseError("expected 64 hex digits".into()));
        }
        let digest = (0..32)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        Ok(AudioHash {
            mode,
            algorithm,
            format: None,
            digest,
        })
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for AudioHash {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for AudioHash {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Everything that can go wrong.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Reading the file failed.
    Io(io::Error),
    /// Not a format `audiohash` knows.
    UnknownFormat,
    /// A container `audiohash` knows, with no audio in it: a silent video,
    /// say.
    NoAudio,
    /// [`Mode::Pcm`] on lossy audio (MP3, AAC, Vorbis, Opus…). Lossy
    /// decoders don't agree with each other down to the bit, so there's no
    /// single right answer to hash. The value names the codec.
    Lossy(&'static str),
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
            Error::NoAudio => f.write_str("no audio in this file"),
            Error::Lossy(codec) => write!(
                f,
                "{codec} is lossy, and decoded hashing only works on lossless audio"
            ),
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

/// `std::result::Result` with this crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Hash a file's audio stream with BLAKE3, using the default [`Options`].
pub fn hash(path: impl AsRef<Path>) -> Result<AudioHash> {
    hash_with(path, Options::default())
}

/// Hash a file with the given options.
pub fn hash_with(path: impl AsRef<Path>, options: Options) -> Result<AudioHash> {
    hash_reader(File::open(path)?, options)
}

/// Hash a file that's already in memory.
pub fn hash_bytes(bytes: &[u8], options: Options) -> Result<AudioHash> {
    hash_reader(Cursor::new(bytes), options)
}

/// Hash anything that's `Read + Seek`, like a `File` or a `Cursor<Vec<u8>>`.
///
/// Seeking is needed because the audio isn't always where a straight read
/// would find it: MP4 keeps its index at the end, and tags get stripped from
/// both ends.
///
/// Files come from anywhere, so this never panics on a bad one. If a decoder
/// (or audiohash itself) panics part way through, you get
/// [`Error::Malformed`] back instead. The panic message still goes through
/// the panic hook, so it shows up on stderr unless you've set your own hook.
/// None of this works if your build uses `panic = "abort"`.
pub fn hash_reader<R: Read + Seek>(reader: R, options: Options) -> Result<AudioHash> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hash_inner(reader, options)))
        .unwrap_or_else(|payload| {
            let msg = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("no message");
            Err(Error::Malformed(format!(
                "this file hit a bug in audiohash or one of its decoders ({msg}), which is worth reporting"
            )))
        })
}

fn hash_inner<R: Read + Seek>(reader: R, options: Options) -> Result<AudioHash> {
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
                Format::Ogg => ogg::stream(&mut src, start, &mut digest, options.algorithm)?,
                Format::Mp4 => mp4::stream(&mut src, start, &mut digest)?,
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
                Format::Ogg => ogg::pcm(&mut src, start, &mut out)?,
                Format::Mp4 => mp4::pcm(&mut src, start, &mut out)?,
                Format::Mp3 => return Err(Error::Lossy("MP3")),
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
        return Ok((Format::Ogg, start));
    }
    if n >= 8 && matches!(&head[4..8], b"ftyp" | b"moov") {
        return Ok((Format::Mp4, start));
    }

    let end = tags::trailing_tags_start(src, start, src.len())?;
    if mp3::find_first_frame(src, start, end)?.is_some() {
        return Ok((Format::Mp3, start));
    }
    if mp3::free_format_at(src, start)? {
        return Err(Error::Unsupported(
            "free-format MP3 (no fixed bitrate in the frame headers)".into(),
        ));
    }
    Err(Error::UnknownFormat)
}

/// Run a third-party decoder, turning a panic on broken input into an error.
/// (This only works with the default `panic = "unwind"`.)
pub(crate) fn guard<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| {
        Err(Error::Malformed(format!(
            "the {what} decoder gave up on a broken packet"
        )))
    })
}
