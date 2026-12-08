//! Remote hosts for dove, without any UI:
//!
//! - [`ssh_config`]: the hosts in `~/.ssh/config` (with `Include`s);
//! - [`wsl`]: paths between Windows and a WSL distro;
//! - [`host`]: host keys, transports and latency probes;
//! - [`sftp`]: browsing and editing files on SSH hosts;
//! - [`daemon`]: the persistence daemon (`dove --daemon`) that owns terminal
//!   PTYs, so blocks keep running and keep their scrollback with the window
//!   closed.

pub mod daemon;
pub mod host;
pub mod sftp;
pub mod ssh_config;
pub mod wsl;
