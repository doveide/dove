//! The processes a recorder can attach to.

pub use dove_os::process::Process;

/// The processes one could attach to (not dove itself), largest first.
pub fn processes() -> Vec<Process> {
    let mut list = dove_os::process::list().unwrap_or_else(|err| {
        log::warn!("could not list the processes: {err}");
        Vec::new()
    });
    let me = std::process::id();
    list.retain(|process| process.pid != 0 && process.pid != me);
    list.sort_by(|a, b| b.memory_kb.cmp(&a.memory_kb).then_with(|| a.name.cmp(&b.name)));
    list
}
