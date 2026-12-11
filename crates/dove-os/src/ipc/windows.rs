//! Named pipes. `CreateNamedPipeW` is declared here rather than through the
//! `windows` crate: its `Win32_System_Pipes` feature would rebuild `windows`
//! and everything on it.

use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt as _, io::FromRawHandle},
    path::{Path, PathBuf},
    ptr,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, LocalFree},
    Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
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
/// What a server may do with a client's identity: learn it, never act as
/// it (`SecurityIdentification << 16`).
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
const SDDL_REVISION_1: u32 = 1;

#[repr(C)]
struct SecurityAttributes {
    length: u32,
    security_descriptor: *mut c_void,
    inherit_handle: i32,
}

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
    fn GetNamedPipeServerProcessId(pipe: *mut c_void, server_process_id: *mut u32) -> i32;
    fn GetNamedPipeClientProcessId(pipe: *mut c_void, client_process_id: *mut u32) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertSidToStringSidW(sid: *mut c_void, string_sid: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string_security_descriptor: *const u16,
        string_sd_revision: u32,
        security_descriptor: *mut *mut c_void,
        security_descriptor_size: *mut u32,
    ) -> i32;
}

pub fn dir() -> PathBuf {
    PathBuf::from(r"\\.\pipe\")
}

pub fn file_name(name: &str) -> String {
    name.to_owned()
}

/// Open the pipe, and keep it only when its server runs as this user.
pub fn connect(path: &Path, wait: Duration) -> io::Result<Stream> {
    let deadline = Instant::now() + wait;
    loop {
        match OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(path) {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{} stayed busy", path.display())));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(pipe) if !super::same_user(server_user(&pipe), current_user()) => {
                return Err(super::served_by_another_user(path));
            }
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
        loop {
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
                }
            };
            if super::same_user(client_user(&instance), current_user()) {
                return Ok(instance);
            }
            log::warn!("pipe {}: rejected client running as another user", String::from_utf16_lossy(&self.name[..self.name.len() - 1]));
        }
    }
}

/// Create an instance of the pipe `name` (NUL-terminated) with a protected
/// owner-only DACL so other local users cannot connect. `first`: fail when
/// another process already owns the name.
fn create(name: &[u16], first: bool) -> io::Result<File> {
    let open_mode = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    let sddl = match current_user() {
        Some(sid) => format!("D:P(A;;GA;;;{sid})"),
        None => "D:P(A;;GA;;;OW)".to_owned(),
    };
    let sddl_wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sd: *mut c_void = ptr::null_mut();
    // SAFETY: `sddl_wide` is NUL-terminated; `sd` is allocated by Windows and freed below.
    let ok =
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl_wide.as_ptr(), SDDL_REVISION_1, &raw mut sd, ptr::null_mut()) };
    if ok == 0 || sd.is_null() {
        return Err(io::Error::last_os_error());
    }
    let sa = SecurityAttributes { length: size_of::<SecurityAttributes>() as u32, security_descriptor: sd, inherit_handle: 0 };
    // SAFETY: `name` is NUL-terminated and `sa` / `sd` outlive the call; `sd` is freed immediately after.
    let handle = unsafe {
        let handle = CreateNamedPipeW(
            name.as_ptr(),
            open_mode,
            PIPE_MODE,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER_SIZE,
            BUFFER_SIZE,
            0,
            (&raw const sa).cast(),
        );
        LocalFree(sd.cast());
        handle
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

/// The signed-in user: their SID, which names one account across machines
/// and domains (the user name only when Windows doesn't tell the SID).
pub fn user() -> String {
    current_user().unwrap_or_else(|| std::env::var("USERNAME").unwrap_or_default())
}

/// The SID of the user this process runs as.
fn current_user() -> Option<String> {
    // SAFETY: the pseudo handle of this process needs no closing.
    process_user(unsafe { GetCurrentProcess() })
}

/// The SID of the user the process serving `pipe` runs as.
fn server_user(pipe: &File) -> Option<String> {
    use std::os::windows::io::AsRawHandle;
    let mut pid = 0u32;
    // SAFETY: a valid pipe handle and a `u32` that outlive the calls; the
    // process handle is opened and closed here.
    unsafe {
        if GetNamedPipeServerProcessId(pipe.as_raw_handle(), &raw mut pid) == 0 {
            return None;
        }
        pid_user(pid)
    }
}

/// The SID of the user the client connected to `pipe` runs as.
fn client_user(pipe: &File) -> Option<String> {
    use std::os::windows::io::AsRawHandle;
    let mut pid = 0u32;
    // SAFETY: a valid connected pipe handle and a `u32` that outlive the call.
    unsafe {
        if GetNamedPipeClientProcessId(pipe.as_raw_handle(), &raw mut pid) == 0 {
            return None;
        }
        pid_user(pid)
    }
}

fn pid_user(pid: u32) -> Option<String> {
    // SAFETY: process handle is opened and closed within this function.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let user = process_user(process);
        CloseHandle(process);
        user
    }
}

/// The SID (`S-1-5-21-...`) of the user `process` runs as.
fn process_user(process: HANDLE) -> Option<String> {
    // SAFETY: the token is opened and closed here; the buffer is as large as
    // said and aligned for a `TOKEN_USER`; the string `ConvertSidToStringSidW`
    // makes ends with a NUL and is freed here.
    unsafe {
        let mut token: HANDLE = ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &raw mut token) == 0 {
            return None;
        }
        // u64s, so that the `TOKEN_USER` in it is aligned.
        let mut buffer = [0u64; 16];
        let mut len = 0u32;
        let read = GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), size_of_val(&buffer) as u32, &raw mut len);
        CloseHandle(token);
        if read == 0 {
            return None;
        }
        let sid = (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut text: *mut u16 = ptr::null_mut();
        if ConvertSidToStringSidW(sid, &raw mut text) == 0 {
            return None;
        }
        let len = (0..).take_while(|&ix| *text.add(ix) != 0).count();
        let user = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Some(user)
    }
}
