# Fuzzing

This needs nightly Rust and cargo-fuzz:

```sh
cargo install cargo-fuzz
```

There are two targets. `hash` throws bytes at every mode, and `parse` throws strings at the hash parser.

Seed the corpus first. From the repo root, this writes a valid file of every format into `fuzz/corpus/hash`, and a few real files from your own library help too:

```sh
cargo test --test robustness -- --ignored write_fuzz_seeds
cp ~/Music/some-album/*.flac fuzz/corpus/hash/
```

Then, from `fuzz/`:

```sh
cargo +nightly fuzz run -O hash corpus/hash -- -max_len=65536 -timeout=10 -malloc_limit_mb=256
```

Use `-O` so the profile in `Cargo.toml` sets the checks. Overflow checks are on for everything apart from the alac crate, which overflows on corrupt packets in a way that's harmless in a release build.

`-timeout` turns anything slow into a reported hang, and `-malloc_limit_mb` turns any single big allocation into a crash, so small files that cost a lot of time or memory get caught as well as panics.

On Windows the AddressSanitizer runtime DLL has to be on `PATH`. It comes with Visual Studio's C++ tools, in `VC\Tools\MSVC\<version>\bin\Hostx64\x64`.

Windows needs one more thing. cargo-fuzz builds with coverage level 4, which also traces indirect calls, and on Windows that tracing breaks `catch_unwind`. So when alac panics on a broken packet, audiohash can't catch it and the fuzzer stops with `Rust panics must be rethrown`. Level 3 doesn't do that and still gives full edge coverage, and a second level flag overrides cargo-fuzz's:

```sh
RUSTFLAGS="-Cllvm-args=-sanitizer-coverage-level=3" cargo +nightly fuzz run -O hash corpus/hash -- -max_len=65536 -timeout=10 -malloc_limit_mb=256
```

Linux doesn't need this.

To check everything the fuzzer has found against a normal debug build:

```sh
cargo test --test robustness -- --ignored replay_fuzz_corpus --nocapture
```

There's also a mutation fuzzer that runs on stable as a normal test, in `tests/robustness.rs`. It runs a short pass with every `cargo test`, and a long one with `AUDIOHASH_FUZZ_ITERS=200000 cargo test --release --test robustness`.
