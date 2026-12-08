use std::{
    ffi::c_void,
    io::{self, PipeWriter, Write},
    os::windows::io::AsRawHandle,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// A read waiting on a pipe is charged to the pipe's quota like data nobody
/// has read yet, and a pipe holds one or the other, never both. So what the
/// pipe dove holds lacks in quota, beyond what dove wrote and may still be
/// unread, is a reader waiting. To know what may be unread, dove writes into
/// waiting reads a read at a time: what a read takes whole leaves nothing
/// behind. (The reading end can't be asked: a query on it waits behind the
/// very read it is about.)
pub(super) struct Stdin {
    pipe: PipeWriter,
    /// At most this many of the bytes written are still unread. Held while
    /// writing and while looking, so neither sees half of the other.
    unread: Mutex<u32>,
}

impl Stdin {
    pub(super) fn new(pipe: PipeWriter) -> Self {
        Self { pipe, unread: Mutex::new(0) }
    }

    pub(super) fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        write(self, bytes)
    }

    pub(super) fn reads(&self, pids: &[u32]) -> bool {
        reads(pids, self)
    }
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtQueryInformationFile(file: *mut c_void, status: *mut IoStatus, info: *mut c_void, length: u32, class: u32) -> i32;
}

/// `IO_STATUS_BLOCK`.
#[repr(C)]
#[derive(Default)]
struct IoStatus {
    status: usize,
    information: usize,
}

/// `FILE_PIPE_LOCAL_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct PipeLocal {
    kind: u32,
    configuration: u32,
    maximum_instances: u32,
    current_instances: u32,
    inbound_quota: u32,
    read_data_available: u32,
    outbound_quota: u32,
    write_quota_available: u32,
    state: u32,
    end: u32,
}

/// `FilePipeLocalInformation`.
const PIPE_LOCAL: u32 = 24;

/// How much of `stdin`'s quota is taken: by unread bytes, or by a read
/// waiting for some. `None` when the pipe can't be asked.
fn taken(stdin: &Stdin) -> Option<u32> {
    let mut pipe = PipeLocal::default();
    let mut status = IoStatus::default();
    // SAFETY: `pipe` is a writable buffer of the size passed, and the
    // handle is open while `stdin` is borrowed. The query doesn't wait
    // on the reader: its end is another file object.
    let queried = unsafe {
        NtQueryInformationFile(
            stdin.pipe.as_raw_handle(),
            &raw mut status,
            (&raw mut pipe).cast(),
            size_of::<PipeLocal>() as u32,
            PIPE_LOCAL,
        )
    };
    (queried >= 0).then(|| pipe.outbound_quota.saturating_sub(pipe.write_quota_available))
}

/// The size of the read waiting on the pipe, when one is, given that
/// at most `unread` of dove's bytes are still in it; `unread` is
/// brought down to what the pipe shows.
fn waiting_read(stdin: &Stdin, unread: &mut u32) -> Option<u32> {
    let taken = taken(stdin)?;
    if taken > *unread {
        // Quota is taken by unread bytes or by a read, never both:
        // more than dove can have left in it is a read, of this size.
        *unread = 0;
        Some(taken)
    } else {
        // Unread bytes, as far as anyone can tell: no more than these.
        *unread = taken;
        None
    }
}

/// Whether a read waits on the other end of `stdin`'s pipe. (The
/// processes are not looked at: whoever reads this pipe reads the
/// stdin dove gave the tree.) Not seen while dove is writing to it.
fn reads(_pids: &[u32], stdin: &Stdin) -> bool {
    stdin.unread.try_lock().is_ok_and(|mut unread| waiting_read(stdin, &mut unread).is_some())
}

/// After a waiting read took what it was given, the reader gets this
/// long to come back for more before the rest is written anyway.
const NEXT_READ: Duration = Duration::from_millis(50);
/// And this many reads are fed one by one before the rest is.
const READS: usize = 64;

/// Write `bytes` to the program. Into reads that wait, a read at a
/// time: a read takes what fits it straight from the writer, so
/// nothing of it stays behind unread, and the next look can tell a
/// waiting read from leftovers (a program that reads a byte at a time
/// and asks again at once would otherwise never be seen reading
/// again). The reader gets the same bytes in the same pieces either
/// way.
fn write(stdin: &Stdin, mut bytes: &[u8]) -> io::Result<()> {
    let mut unread = stdin.unread.lock().unwrap_or_else(PoisonError::into_inner);
    let mut pipe = &stdin.pipe;
    for _ in 0..READS {
        if bytes.is_empty() {
            break;
        }
        let Some(read) = waiting_read(stdin, &mut unread) else { break };
        let (now, rest) = bytes.split_at(bytes.len().min(read as usize));
        pipe.write_all(now)?;
        bytes = rest;
        let until = Instant::now() + NEXT_READ;
        while !bytes.is_empty() && taken(stdin) == Some(0) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    if !bytes.is_empty() {
        *unread = unread.saturating_add(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
        pipe.write_all(bytes)?;
    }
    pipe.flush()
}
