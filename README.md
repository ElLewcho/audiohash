# audiohash

Hash the audio, not the tags.

Retag an MP3, swap the artwork on a FLAC or stick a `LIST` chunk on a WAV, and a normal file hash thinks it's a different file. audiohash knows it's the same track.

It's a Rust library and a command-line tool. It's pure Rust with no FFmpeg, and it handles WAV, AIFF, FLAC, MP3, Ogg (Vorbis, Opus and FLAC) and MP4/M4A (AAC, ALAC and more).

## The library

```toml
[dependencies]
audiohash = "0.1"
```

```rust
let hash = audiohash::hash("track.flac")?;
println!("{hash}"); // ah1:stream:blake3:5f0c…
```

There are three modes:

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

`hash_reader` takes anything that's `Read + Seek` and `hash_bytes` takes a slice, so the audio doesn't have to be in a file.

An `AudioHash` prints as `ah1:<mode>:<algorithm>:<hex>` and parses back with `str::parse`. It's `Eq` and `Hash`, so it can go straight into a `HashMap`. Turn on the `serde` feature and it serialises as that same string.

## The command line

```sh
cargo install audiohash
```

Hash some files:

```console
$ audiohash *.flac
ah1:stream:blake3:9b1f…  01 Intro.flac
ah1:stream:blake3:40ce…  02 Second Track.flac
```

Find the same track saved twice anywhere in a library, even when the tags don't match:

```sh
audiohash -r --dupes ~/Music
```

Save hashes now and check them later, like `sha256sum -c`. The mode and algorithm are read back from each hash, so there's nothing to remember:

```sh
audiohash -r ~/Music > music.ah
audiohash --check --quiet music.ah
```

Check a master survived a conversion to FLAC:

```sh
audiohash -m pcm master.wav master.flac
```

It hashes files on every CPU at once and prints them in the order given. When it walks a folder with `-r` it skips anything that isn't audio. In PCM mode it also skips lossy files and says how many it skipped. It exits with 1 if anything failed or didn't match, and `audiohash --help` has the rest.

## Formats

| Format | What stream mode skips | PCM mode |
|---|---|---|
| WAV, RF64, WAVE_FORMAT_EXTENSIBLE | every chunk apart from `fmt ` and `data`, and the `fmt ` fields that are only bookkeeping, like the byte rate | integer 8 to 32 bit, float 32 and 64 bit |
| AIFF, AIFF-C | every chunk apart from `COMM`, `SSND` and `CHAN`, plus the compression name | integer 1 to 32 bit, float 32 and 64 bit |
| FLAC | every metadata block apart from STREAMINFO, the MD5 and frame size stats in STREAMINFO, and ID3 tags stuck on either end | yes |
| MP3 (MPEG 1, 2 and 2.5, layers I to III) | ID3v2, ID3v1, APE and Lyrics3 tags, and the Xing/Info/VBRI frame apart from LAME's gapless values and a frame count that doesn't match the file | no |
| Ogg Vorbis, Opus and FLAC | comment headers, how packets are split into pages, serial numbers, Skeleton and video streams, and zeros padding out the end | FLAC |
| MP4/M4A: AAC, ALAC, FLAC, Opus | tags (`ilst`), where the boxes sit, how samples are grouped into chunks, sample timing when there's no edit list, and bitrate stats | ALAC and FLAC |

Other codecs inside MP4 work in stream mode too. Chained and multiplexed Ogg files work, and every audio stream in them counts, along with where each one starts. A stream that isn't Vorbis, Opus or FLAC is an error, not skipped, unless it's one that's known not to be audio, like Skeleton, Theora video or Kate subtitles. Ogg pages have to have the right checksums and run in sequence, so a damaged Ogg file comes back as `Malformed`.

PCM mode only does lossless audio. Lossy decoders don't agree with each other down to the last bit, so there's no single right answer to hash. Asking for it on an MP3 gives `Error::Lossy`.

## What changes the hash

Stream mode hashes what's in the audio stream: the encoded audio, the format details a decoder needs, and the trims a decoder applies itself, like LAME's encoder delay and padding, Opus pre-skip and output gain, and MP4 edit lists.

It skips everything stored as a tag, even tags a player can act on. ReplayGain, R128, iTunes' `iTunSMPB` gapless tag and FLAC's channel mask comment can all change playback in players that read them, but they're still tags, so retagging a file never changes its hash. The ReplayGain fields inside LAME's header get skipped the same way, since only its delay and padding count. If you need to know whether two files will sound the same in a particular player, check those tags as well.

Each row here has a test.

| Change | Stream hash |
|---|---|
| New ID3 artwork, artist or title | same |
| ReplayGain tags added (ID3, APE, Vorbis comment, OpusTags or the LAME header) | same |
| Xing seek table rebuilt | same |
| Ogg file rewritten with different page sizes | same |
| MP4 `moov` moved to the front, samples regrouped or iTunes tags rewritten | same |
| LAME encoder delay or padding changed | different |
| Opus pre-skip or output gain changed | different |
| Ogg start or end trimmed (granule positions changed) | different |
| MP4 edit list (the gapless trim) changed | different |
| MP3Gain applied directly to the audio | different |
| Any encoded audio byte changed | different |
| Sample rate, channel count or bit depth changed | different |
| Speaker layout changed (WAV channel mask, AIFF `CHAN`, MP4 `chan`) | different |
| Audio added behind a fake APE, Lyrics3 or ID3 tag footer | different |

ReplayGain tags change the volume in players that read them, but they sit outside the audio, so they don't count. MP3Gain in its default mode rewrites the gain in every frame, so that changes the audio itself. The undo record it leaves is only an APE tag.

iTunes also writes gapless info into an `iTunSMPB` tag, and players that read it trim the track by it. It's still a tag, so it doesn't count. The MP4 edit list is part of the file's structure, so that does.

### Files built to fool it

Before the first release I had the code audited for ways to make two files that play differently hash the same. Everything it found is fixed, and each one has a test in `tests/hostile.rs`, `tests/mp4.rs` or `tests/ogg.rs`. The rules that came out of it:

- Nothing that could be audio gets skipped. Players find MP3 frames by looking for sync words and FLAC decoders skip junk until they find a frame, so a tag at the end of a file only gets skipped if its whole structure holds together, and a tag with audio hidden in it is an error. Bytes between an MP3's ID3v2 tag and its first frame count if a frame header turns up in them. All of an AIFF's sound data counts, whatever its frame count says. So does every MP4 track that holds audio, whatever its handler says, and every Ogg stream that isn't known to be something else.
- Where players read a file in different ways, it's an error rather than a guess. That covers things like an empty WAV `data` chunk with more file after it (FFmpeg plays the rest, other players don't), WAV chunks that line up differently depending on whether the pad byte after an odd-sized chunk is skipped, a second `fmt `, `data`, `COMM` or `SSND` chunk, a second copy of any MP4 box that should only be there once, MP4 chunks that overlap, MP4 composition offsets (`ctts`) under an edit list, and an Ogg page with no audio finishing on it whose granule doesn't match the audio before it.
- Stream mode counts the speaker layout. PCM mode compares samples, so it doesn't.

## Hashes you can store

Hashes are meant to live in a database, so they need to stay put. Every one starts with `ah1`, the version of what goes into it. If that ever changes, the prefix changes too, so old hashes won't quietly stop matching. New formats, and files that give an error today, can still be added later without moving any hash that already works. `tests/pinned.rs` checks the exact hash of one file of each kind, so a change can't get in by accident.

- Stream mode hashes a label (`audiohash/1/stream/<format>`), then each piece that matters with its length in front, so two pieces can't run into each other.
- PCM mode boils everything down to the sample rate, channel count, real bit depth, whether the samples are integers or floats, then the samples. Integers go in as right-justified little-endian `i32`, and floats as their own bits. That's why a 20-bit recording in 24-bit WAV slots matches the same recording as a 20-bit FLAC. If the bits below the real bit depth aren't all zero, though, players hear them, so then the whole container counts. Bit depth and sample rate count as part of the audio, so a 16-bit and a 24-bit copy won't match.
- An MP3's header frame only counts through LAME's encoder delay and padding, because those change what a gapless player outputs, and through its frame count if that doesn't match the frames in the file, because gapless players stop where it says. A count that matches changes nothing, so stripping the header frame from a file without a LAME tag leaves the hash alone. I read LAME's values whenever the header says it's from LAME or FFmpeg (`Lavf`/`Lavc`), whatever the version, because that's when players apply them, and only on Layer III. That header lives inside the first MP3 frame, so it's part of the stream and not an ID3 tag.

BLAKE3 is the default because it's quick. SHA-256 is there for when something else needs to check the hash.

## Errors

| Error | When |
|---|---|
| `UnknownFormat` | it isn't a format audiohash knows |
| `NoAudio` | it's a container audiohash knows with no audio in it, like a silent video |
| `Lossy` | PCM mode on lossy audio |
| `Unsupported` | audiohash knows the format but can't hash this one yet (see below) |
| `Malformed` | the file's broken, or players would read it in different ways |
| `Io` | reading failed |

Not supported yet: free-format MP3, fragmented MP4 (`moof`), encrypted MP4, Ogg Speex, CELT and PCM, the old Ogg FLAC mapping, and PCM mode on chained Ogg FLAC. WavPack, Monkey's Audio, Musepack, WMA and DSD aren't recognised at all yet.

## Speed

Stream mode only reads what it needs. On my machine it hashes 1.2 to 1.5 GB a second per thread with BLAKE3, and about 0.85 to 1.15 with SHA-256. The command line got through my music folder (439 files, 4.7 GB) in about 1.6 seconds once it was in the disk cache.

PCM mode is slower because it's decoding. WAV does about 400 MB a second, and FLAC and ALAC go as fast as their decoders. `cargo bench` runs the numbers on your machine.

## Testing

- The test files are built byte by byte in `tests/common`, so there are no binary fixtures and every field is known.
- `tests/robustness.rs` breaks a valid file of every kind in hundreds of ways and checks nothing panics or hangs. A short pass runs with every `cargo test`. For a long one, run `AUDIOHASH_FUZZ_ITERS=200000 cargo test --release --test robustness`.
- `tests/pinned.rs` checks exact `ah1` hashes for one file of each kind. If one moves, the format's changed.
- `tests/hostile.rs` (and parts of `tests/mp4.rs` and `tests/ogg.rs`) holds files built to fool the hash, from the pre-release audit.
- `fuzz/` has cargo-fuzz targets for nightly.
- `tests/corpus.rs` runs against a folder of real music. It retags each file in memory, checks the hash holds, and checks truncated copies don't panic. It never writes to the files: `AUDIOHASH_CORPUS=~/Music cargo test --release --test corpus -- --ignored --nocapture`.

Before this release I ran the long fuzz pass (about 17 million broken files) and the corpus test on my own library. Nothing failed.

## How it's built

- Pure Rust with no `unsafe`, and no FFmpeg. FLAC decoding comes from [claxon](https://crates.io/crates/claxon) and ALAC from [alac](https://crates.io/crates/alac).
- It reads in 64 KiB chunks, so a huge file doesn't need a huge amount of memory.
- It treats every file as possibly broken or hostile. Sizes get checked against the real file length before anything's allocated, and if anything panics on a bad file, a decoder or my own code, that comes back as `Error::Malformed` and doesn't take your program down. That needs the default `panic = "unwind"`.
- It needs Rust 1.85 or later.

## Licence

MIT or Apache-2.0, whichever suits you.
