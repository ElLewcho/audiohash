//! Hash strings come out of databases and files people send each other, so
//! parsing one mustn't panic, and anything that parses must print back the
//! same.
//!
//! cargo +nightly fuzz run -O parse

#![no_main]

use audiohash::AudioHash;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(s) = std::str::from_utf8(data) else { return };
    if let Ok(h) = s.parse::<AudioHash>() {
        assert_eq!(h.to_string(), s.to_ascii_lowercase());
    }
});
