//! Named pipes. `CreateNamedPipeW` is declared here rather than through the
//! `windows` crate: its `Win32_System_Pipes` feature would rebuild `windows`
//! and everything on it.

use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io,
    os::windows::{ffi::OsStrExt, io::FromRawHandle},
    path::{Path, PathBuf},
    ptr,
    time::{Duration, Instant},
};

pub type Stream = File;

/// Pipes have no suffix; the pipe namespace lists only served ones.
pub const SUFFIX: &str = "";
pub const LISTING_IS_LIVE: bool = true;

const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
/// Byte stream, blocking, local clients only.
const PIPE_MODE: u32 = 0x0000_0008;
const PIPE_UNLIMITED_INSTANCES: u32 = 255;
const BUFFER_SIZE: u32 = 64 * 1024;
const ERROR_PIPE_CONNECTED: i32 = 535;
/// Every instance of the pipe is serving another client.
const ERROR_PIPE_BUSY: i32 = 231;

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

pub fn dir() -> PathBuf {
    PathBuf::from(r"\\.\pipe\")
}

pub fn file_name(name: &str) -> String {
    name.to_owned()
}

pub fn connect(path: &Path, wait: Duration) -> io::Result<Stream> {
    let deadline = Instant::now() + wait;
    loop {
        match OpenOptions::new().read(true).write(true).open(path) {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{} stayed busy", path.display())));
                }
                std::thread::sleep(Duration::from_millis(25));
            },
            opened => return opened,
        }
    }
}

/// Wait for the client to read everything (`FlushFileBuffers`).
pub fn drain(stream: &Stream) -> io::Result<()> {
    stream.sync_all()
}

#[derive(Debug)]
pub struct Listener {
    name: Vec<u16>,
    /// The instance the next client connects to.
    pending: Option<File>,
}

impl Listener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        let name: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // The first instance claims the name: another process owning it fails here.
        let first = create(&name, true)?;
        Ok(Self { name, pending: Some(first) })
    }

    pub fn accept(&mut self) -> io::Result<File> {
        let instance = match self.pending.take() {
            Some(instance) => instance,
            None => create(&self.name, false)?,
        };
        connect_instance(&instance)?;
        // The next instance is up before this client is served.
        self.pending = match create(&self.name, false) {
            Ok(next) => Some(next),
            Err(error) => {
                log::warn!("pipe {}: {error}", String::from_utf16_lossy(&self.name[..self.name.len() - 1]));
                None
            },
        };
        Ok(instance)
    }
}

/// Create an instance of the pipe `name` (NUL-terminated). `first`: fail
/// when another process already owns the name.
fn create(name: &[u16], first: bool) -> io::Result<File> {
    let open_mode = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call.
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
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
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Wait for a client to connect to `instance`.
fn connect_instance(instance: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    // SAFETY: a valid pipe handle, opened for synchronous I/O.
    if unsafe { ConnectNamedPipe(instance.as_raw_handle(), ptr::null_mut()) } == 0 {
        let error = io::Error::last_os_error();
        // The client connected between create and connect.
        if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED) {
            return Err(error);
        }
    }
    Ok(())
}

/// The signed-in user's name.
pub fn user() -> String {
    std::env::var("USERNAME").unwrap_or_default()
}
