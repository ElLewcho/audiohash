# Fuzzing

This needs nightly Rust and cargo-fuzz:

```sh
cargo install cargo-fuzz
cargo +nightly fuzz run hash
```

It's worth seeding the corpus with real files first, a few of each format:

```sh
mkdir -p corpus/hash
cp ~/Music/some-album/*.flac corpus/hash/
cargo +nightly fuzz run hash corpus/hash
```

There's also a mutation fuzzer that runs on stable as a normal test, in
`tests/robustness.rs`. It runs a short pass with every `cargo test`, and a
long one with `AUDIOHASH_FUZZ_ITERS=200000 cargo test --release --test robustness`.
