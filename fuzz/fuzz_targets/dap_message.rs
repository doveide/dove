//! A debug adapter's output: `Content-Length` framed messages (dove-dap,
//! `transport.rs`).
#![no_main]

use dove_dap::transport::{read_message, write_message};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut stream = data;
    // Each message read writes back to one that reads the same.
    while let Ok(Some(body)) = read_message(&mut stream) {
        let mut wire = Vec::new();
        write_message(&mut wire, &body).unwrap();
        assert_eq!(read_message(&mut wire.as_slice()).unwrap(), Some(body));
    }
});
