//! Reads arbitrary bytes as PackStream (`src/bolt/`): an error or a value,
//! never a panic, and a parameter is written and read back unchanged. The
//! first byte picks the version and the limits.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    lpg::fuzz::bolt_packstream(data);
});
