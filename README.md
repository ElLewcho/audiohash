# audiohash

Hash the audio, not the tags.

Retag an MP3, swap the artwork on a FLAC or stick a `LIST` chunk on a WAV, and a normal file hash thinks it's a different file. audiohash knows it's the same track.

```rust
let hash = audiohash::hash("track.flac")?;
println!("{hash}"); // ah1:stream:blake3:5f0c…
```

## Modes

| Mode | Same hash when… | Handy for |
|---|---|---|
| `Mode::File` | the files match byte for byte (same output as `b3sum` / `sha256sum`) | exact duplicates and backups |
| `Mode::Stream` (default) | the encoded audio matches, whatever the tags say | spotting retagged copies |
| `Mode::Pcm` | the decoded samples match, across lossless formats | a WAV, AIFF and FLAC of the same master |

```rust
use audiohash::{Algorithm, Mode, Options};

let opts = Options::new().mode(Mode::Pcm).algorithm(Algorithm::Sha256);
let hash = audiohash::hash_with("master.wav", opts)?;
```

`hash_reader` takes anything that's `Read + Seek`, so you can hash a buffer in memory as well.

## Formats

| Format | What stream mode skips | PCM mode |
|---|---|---|
| WAV, RF64, WAVE_FORMAT_EXTENSIBLE | every chunk apart from `fmt ` and `data` | integer PCM, 8 to 32 bit |
| AIFF, AIFF-C (`NONE`, `twos`, `sowt`) | every chunk apart from `COMM` and `SSND` | integer PCM, 1 to 32 bit |
| FLAC | every metadata block apart from STREAMINFO, plus ID3 tags stuck on either end | yes |
| MP3 (MPEG 1/2/2.5, layers I to III) | ID3v2, ID3v1, APE and Lyrics3 tags, and the Xing/Info/VBRI frame apart from LAME's gapless values | no, lossy decoders don't agree down to the bit |

Ogg Vorbis, Opus and M4A get recognised and turned away with `Error::Unsupported` for now. They're on the list.

## Hashes you can store

Hashes are meant to live in a database, so they need to stay put. Every one starts with `ah1`, the version of what goes into it. If that ever changes, the prefix changes too, so old hashes won't quietly stop matching.

- Stream mode hashes a label (`audiohash/1/stream/<format>`), then each piece that matters with its length in front, so two pieces can't run into each other.
- PCM mode boils everything down to the sample rate, channel count, real bit depth and the samples themselves as right-justified little-endian `i32`. That's why a 20-bit recording in 24-bit WAV slots matches the same recording as a 20-bit FLAC. Bit depth and sample rate count as part of the audio, so a 16-bit and a 24-bit copy won't match.
- An MP3's header frame only counts through LAME's encoder delay and padding, because those change what a gapless player outputs. ReplayGain tools like mp3gain rewrite the rest of that frame in place, and that won't change the hash.

## How it's built

- Pure Rust with no `unsafe`, and no FFmpeg. FLAC decoding comes from [claxon](https://crates.io/crates/claxon).
- It reads in 64 KiB chunks, so a huge file doesn't need a huge amount of memory.
- It treats every file as possibly broken or hostile. Sizes get checked against the real file length before anything's allocated, and the tests cut short and corrupt files of every format to make sure nothing panics.

## Licence

MIT or Apache-2.0, whichever suits you.
