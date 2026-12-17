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
- MP3 info frames only count through LAME's encoder delay and padding, read whenever the encoder name is LAME, Lavf or Lavc, on Layer III, and through a Xing or VBRI frame count that doesn't match the frames in the file. The first frame isn't trusted until four whole frames line up behind each other, or the chain ends exactly at the end of the file, but bytes before it count if a frame header turns up in them.
- Files built to fool the hash, found by a security audit before release, hash differently or are refused: fake tag footers hiding audio, audio hidden inside tags, AIFF audio past the frame count, MP4 audio tracks with the wrong handler, overlapping MP4 chunks, Ogg pages with bad checksums or out of sequence, Ogg streams that used to be skipped, moved Ogg start and end trims, wrong MP3 frame counts, and chunks, boxes or pages that players would read two ways. Stream mode counts the speaker layout (WAV channel mask, AIFF `CHAN`, MP4 `chan`).
- Ogg files padded out with zeros after the last page hash the same as without them, and so does an Ogg FLAC stream ending with the empty packet FFmpeg writes.
- A panic anywhere while hashing, in a decoder or in audiohash, comes back as `Error::Malformed`.

Command line:

- `audiohash` hashes files and folders, finds duplicates with `--dupes` and checks saved hashes with `--check`.
- `-r` doesn't follow links, so a link loop can't send it round forever, and names with newlines or control characters are escaped the way `sha256sum` does it, so a file name can't forge lines in a hash list.
