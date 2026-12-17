//! Throw any bytes at every mode. A hash or an error is fine; a panic, a
//! hang or a huge allocation isn't.
//!
//! cargo +nightly fuzz run -O hash

#![no_main]

use audiohash::{Mode, Options};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    for mode in [Mode::Stream, Mode::Pcm] {
        let _ = audiohash::hash_bytes(data, Options::new().mode(mode));
    }
});
