//! A Live Share frame's body from a peer: the hello a host reads first, then
//! any frame either side reads (dove-share, `frame.rs`).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|body: &[u8]| dove_share::fuzz::frame(body));
