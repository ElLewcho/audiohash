//! Throw any bytes at every mode. A hash or an error is fine; a panic, a
//! hang or a huge allocation isn't.
//!
//! cargo +nightly fuzz run -O hash

#![no_main]

use audiohash::{Mode, Options};
use libfuzzer_sys::fuzz_target;

fuzz_target!(
    init: {
        // libFuzzer stops at the first panic, even one that gets caught. The
        // alac crate panics on some broken packets, and audiohash catches
        // that and returns an error, which is the right result. So let panics
        // from inside alac unwind to that catch, and stop on any other.
        let stop = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let in_alac = info.location().is_some_and(|l| {
                l.file()
                    .split(['/', '\\'])
                    .any(|part| part.starts_with("alac-"))
            });
            if !in_alac {
                stop(info);
            }
        }));
    },
    |data: &[u8]| {
        for mode in [Mode::Stream, Mode::Pcm] {
            let _ = audiohash::hash_bytes(data, Options::new().mode(mode));
        }
    }
);
