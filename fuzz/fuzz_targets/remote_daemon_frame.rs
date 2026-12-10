//! Bytes on a connection to or from the terminal daemon: frames, and the
//! control messages in them (dove-remote, `daemon/protocol.rs`).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| dove_remote::daemon::fuzz::stream(data));
