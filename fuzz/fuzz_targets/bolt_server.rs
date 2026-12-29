//! Sends a sequence of requests to a server endpoint (`src/bolt/server.rs`):
//! no panic and no hang, one answer for each request, and no transaction left
//! open. `LPG_FUZZ_DIR` names a directory under `/tmp/lpgram` for the
//! database; the caller deletes it.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    lpg::fuzz::bolt_server(data);
});
