//! Reads arbitrary bytes as chunks (`src/bolt/framing.rs`): the same
//! messages whatever the pieces they arrive in, within the limit. The first
//! byte picks the size of the pieces.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    lpg::fuzz::bolt_framing(data);
});
