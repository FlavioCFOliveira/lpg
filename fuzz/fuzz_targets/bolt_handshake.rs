//! Reads arbitrary bytes as a handshake, for both roles
//! (`src/bolt/handshake.rs`): no panic, a supported version or a refusal, and
//! the same one when the bytes arrive one by one.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    lpg::fuzz::bolt_handshake(data);
});
