# Changelog

Changes to audiohash go here. Version numbers follow [SemVer](https://semver.org/).

The hash format has its own version, the `ah1` at the start of every hash. If a release changes what any hash comes out as, the prefix moves on and this file says so.

## 0.1.0 (not released yet)

The first release.

Library:

- File, stream and PCM modes, with BLAKE3 or SHA-256.
- Stream mode for WAV (with RF64 and WAVE_FORMAT_EXTENSIBLE), AIFF and AIFF-C, FLAC, MP3, Ogg Vorbis, Opus and FLAC, and MP4/M4A.
- PCM mode for WAV, AIFF, FLAC, Ogg FLAC, and ALAC and FLAC in MP4. Integer and float samples both work.
- Hashes print as `ah1:<mode>:<algorithm>:<hex>` and parse back. With the `serde` feature they serialise as that string.
- MP3 info frames only count through LAME's encoder delay and padding, and only from a real LAME 3.90+ or FFmpeg tag on Layer III. The first frame isn't trusted until four whole frames line up behind each other, or the chain ends exactly at the end of the file.

Command line:

- `audiohash` hashes files and folders, finds duplicates with `--dupes` and checks saved hashes with `--check`.
