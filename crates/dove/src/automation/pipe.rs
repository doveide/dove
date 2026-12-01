//! The server end of a Windows named pipe, one connected client per call.
//!
//! Declared here rather than through the `windows` crate: its
//! `Win32_System_Pipes` feature would rebuild `windows` and everything on it.

use std::{
    ffi::{OsStr, c_void},
    fs::File,
    io,
    iter,
    os::windows::{ffi::OsStrExt, io::FromRawHandle},
    ptr,
};

const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
/// Byte stream, blocking, local clients only.
const PIPE_MODE: u32 = 0x0000_0008;
const PIPE_UNLIMITED_INSTANCES: u32 = 255;
const BUFFER_SIZE: u32 = 64 * 1024;
const ERROR_PIPE_CONNECTED: i32 = 535;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateNamedPipeW(
        name: *const u16,
        open_mode: u32,
        pipe_mode: u32,
        max_instances: u32,
        out_buffer_size: u32,
        in_buffer_size: u32,
        default_timeout: u32,
        security_attributes: *const c_void,
    ) -> *mut c_void;
    fn ConnectNamedPipe(pipe: *mut c_void, overlapped: *mut c_void) -> i32;
}

/// Create an instance of the pipe `name` (`\\.\pipe\…`) and wait for a client
/// to connect to it. `first`: fail when another process already owns the name.
pub fn accept(name: &str, first: bool) -> io::Result<File> {
    let wide: Vec<u16> = OsStr::new(name).encode_wide().chain(iter::once(0)).collect();
    let open_mode = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call.
    let handle = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            open_mode,
            PIPE_MODE,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER_SIZE,
            BUFFER_SIZE,
            0,
            ptr::null(),
        )
    };
    if handle.is_null() || handle as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh handle we own; the `File` closes it.
    let file = unsafe { File::from_raw_handle(handle) };
    // SAFETY: a valid pipe handle, opened for synchronous I/O.
    if unsafe { ConnectNamedPipe(handle, ptr::null_mut()) } == 0 {
        let error = io::Error::last_os_error();
        // The client connected between create and connect.
        if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED) {
            return Err(error);
        }
    }
    Ok(file)
}
