//! Hosts dove works on: this PC, SSH hosts and WSL distros. A host is
//! identified by a [`HostKey`], and a project on it by its root path:
//!
//! - this PC: an ordinary path;
//! - a WSL distro: its `\\wsl.localhost\<distro>\…` path, which Windows
//!   serves natively;
//! - an SSH host: `dove-ssh:<alias>/<absolute posix path>`, a path no local
//!   file system resolves, which dove's file layer sends over SFTP.
//!
//! Also here: how a terminal starts on each host, and the latency probe.

use std::{
    fmt,
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs as _},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{ssh_config::SshHost, wsl};

/// The first component of an SSH host's paths: `dove-ssh:<alias>`.
pub const SSH_PATH_SCHEME: &str = "dove-ssh:";

/// Which host something lives on.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HostKey {
    Local,
    Ssh(String),
    Wsl(String),
}

impl HostKey {
    /// The host a path lives on.
    pub fn of_path(path: &Path) -> HostKey {
        if let Some((alias, _)) = split_ssh_path(path) {
            return HostKey::Ssh(alias);
        }
        if let Some((distro, _)) = wsl::split_unc(path) {
            return HostKey::Wsl(distro);
        }
        HostKey::Local
    }

    /// The stored form: `local`, `ssh:<alias>`, `wsl:<distro>`.
    pub fn id(&self) -> String {
        self.to_string()
    }

    /// Parse [`HostKey::id`].
    pub fn parse(id: &str) -> Option<HostKey> {
        match id.split_once(':') {
            None if id == "local" => Some(HostKey::Local),
            Some(("ssh", alias)) if !alias.is_empty() => Some(HostKey::Ssh(alias.into())),
            Some(("wsl", distro)) if !distro.is_empty() => Some(HostKey::Wsl(distro.into())),
            _ => None,
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, HostKey::Local)
    }
}

impl fmt::Display for HostKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostKey::Local => f.write_str("local"),
            HostKey::Ssh(alias) => write!(f, "ssh:{alias}"),
            HostKey::Wsl(distro) => write!(f, "wsl:{distro}"),
        }
    }
}

/// The local path standing for `posix_path` on SSH host `alias`.
pub fn ssh_path(alias: &str, posix_path: &str) -> PathBuf {
    let mut path = PathBuf::from(format!("{SSH_PATH_SCHEME}{alias}"));
    for part in posix_path.split('/').filter(|part| !part.is_empty()) {
        path.push(part);
    }
    path
}

/// The alias and absolute posix path of a [`ssh_path`].
pub fn split_ssh_path(path: &Path) -> Option<(String, String)> {
    let mut components = path.components();
    let Some(Component::Normal(first)) = components.next() else {
        return None;
    };
    let alias = first.to_str()?.strip_prefix(SSH_PATH_SCHEME)?;
    if alias.is_empty() {
        return None;
    }
    let mut posix = String::new();
    for component in components {
        if let Component::Normal(part) = component {
            posix.push('/');
            posix.push_str(&part.to_string_lossy());
        }
    }
    if posix.is_empty() {
        posix.push('/');
    }
    Some((alias.to_string(), posix))
}

/// The local machine's name ("studio"), as hosts list it.
pub fn local_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|name| !name.is_empty())
        .map(|name| name.to_lowercase())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|name| name.trim().to_lowercase()))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "this pc".into())
}

/// What network a host is reached over, from its address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Network {
    /// Tailscale's CGNAT range (100.64.0.0/10) or fd7a:115c:a1e0::/48.
    Tailscale,
    Loopback,
    Lan,
    Internet,
}

impl Network {
    pub fn of(ip: IpAddr) -> Network {
        match ip {
            IpAddr::V4(v4) => {
                let [a, b, ..] = v4.octets();
                if a == 100 && (64..128).contains(&b) {
                    Network::Tailscale
                } else if v4.is_loopback() {
                    Network::Loopback
                } else if v4.is_private() || v4.is_link_local() {
                    Network::Lan
                } else {
                    Network::Internet
                }
            }
            IpAddr::V6(v6) => {
                let segments = v6.segments();
                if segments[0] == 0xfd7a && segments[1] == 0x115c && segments[2] == 0xa1e0 {
                    Network::Tailscale
                } else if v6.is_loopback() {
                    Network::Loopback
                } else if (segments[0] & 0xfe00) == 0xfc00 || (segments[0] & 0xffc0) == 0xfe80 {
                    Network::Lan
                } else {
                    Network::Internet
                }
            }
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Network::Tailscale => "Tailscale",
            Network::Loopback => "loopback",
            Network::Lan => "LAN",
            Network::Internet => "internet",
        }
    }
}

/// A probe's result: the TCP connect time (one round trip) and the
/// network the address is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    pub latency: Duration,
    pub network: Network,
}

/// Time a TCP connect to `host`'s SSH port. Hosts behind a jump host or
/// proxy command aren't reachable directly and aren't probed.
pub fn probe(host: &SshHost, timeout: Duration) -> std::io::Result<Probe> {
    if !host.is_direct() {
        return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "reached through a proxy"));
    }
    let name = host.host_name.trim_start_matches('[').trim_end_matches(']');
    let addresses: Vec<SocketAddr> = (name, host.port).to_socket_addrs()?.collect();
    let mut last_error = std::io::Error::new(std::io::ErrorKind::NotFound, "no address");
    for address in addresses {
        let start = Instant::now();
        match TcpStream::connect_timeout(&address, timeout) {
            Ok(stream) => {
                let latency = start.elapsed();
                drop(stream);
                let network =
                    if host.host_name.to_ascii_lowercase().ends_with(".ts.net") { Network::Tailscale } else { Network::of(address.ip()) };
                return Ok(Probe { latency, network });
            }
            Err(err) => last_error = err,
        }
    }
    Err(last_error)
}

/// "18 ms", "0.4 ms", "1.2 s".
pub fn format_latency(latency: Duration) -> String {
    let ms = latency.as_secs_f64() * 1000.;
    if ms < 1. {
        format!("{ms:.1} ms")
    } else if ms < 1000. {
        format!("{} ms", ms.round() as u64)
    } else {
        format!("{:.1} s", ms / 1000.)
    }
}

/// The transport line of an SSH host: "ssh · 18 ms · Tailscale", "ssh via
/// bastion", "ssh · unreachable".
pub fn ssh_transport_label(host: &SshHost, probe: Option<&std::io::Result<Probe>>) -> String {
    if let Some(jump) = host.proxy_jump.as_deref().filter(|jump| !jump.eq_ignore_ascii_case("none")) {
        let first = jump.split(',').next().unwrap_or(jump);
        return format!("ssh via {first}");
    }
    if !host.is_direct() {
        return "ssh via proxy command".into();
    }
    match probe {
        None => "ssh".into(),
        Some(Ok(probe)) => match probe.network {
            Network::Tailscale => format!("ssh · {} · Tailscale", format_latency(probe.latency)),
            _ => format!("ssh · {}", format_latency(probe.latency)),
        },
        Some(Err(_)) => "ssh · unreachable".into(),
    }
}

/// `text` quoted for a POSIX shell.
pub fn sh_quote(text: &str) -> String {
    if !text.is_empty() && text.chars().all(|ch| ch.is_ascii_alphanumeric() || "-_./=+,:@%".contains(ch)) {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The program and arguments of a terminal on SSH host `alias` in `dir`:
/// the system OpenSSH with a forced TTY, so keys, agents and the user's
/// config just work, starting a login shell in `dir`.
pub fn ssh_terminal_command(alias: &str, dir: Option<&str>) -> (String, Vec<String>) {
    let mut args = vec!["-tt".to_string(), "--".to_string(), alias.to_string()];
    if let Some(dir) = dir.filter(|dir| !dir.is_empty()) {
        let cd = match dir.strip_prefix("~/") {
            Some(rest) => format!("~/{}", sh_quote(rest)),
            None if dir == "~" => "~".into(),
            None => sh_quote(dir),
        };
        args.push(format!("cd {cd} 2>/dev/null; exec \"${{SHELL:-/bin/sh}}\" -l"));
    }
    ("ssh".into(), args)
}

/// The program and arguments of a terminal in WSL distro `distro`,
/// starting in Linux path `dir` (the user's home when `None`).
pub fn wsl_terminal_command(distro: &str, dir: Option<&str>) -> (String, Vec<String>) {
    let dir = dir.filter(|dir| !dir.is_empty()).unwrap_or("~");
    ("wsl.exe".into(), vec!["-d".into(), distro.into(), "--cd".into(), dir.into()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh_config::SshConfig;

    #[test]
    fn host_keys_roundtrip_and_follow_paths() {
        for key in [HostKey::Local, HostKey::Ssh("build-box".into()), HostKey::Wsl("Ubuntu-24.04".into())] {
            assert_eq!(HostKey::parse(&key.id()), Some(key));
        }
        assert_eq!(HostKey::parse("ssh:"), None);
        assert_eq!(HostKey::of_path(&ssh_path("build-box", "/home/can")), HostKey::Ssh("build-box".into()));
        assert_eq!(HostKey::of_path(Path::new(r"\\wsl.localhost\Ubuntu\home")), HostKey::Wsl("Ubuntu".into()));
        assert_eq!(HostKey::of_path(Path::new("/home/can/kestrel")), HostKey::Local);
    }

    #[test]
    fn ssh_paths_roundtrip_through_joins() {
        let root = ssh_path("build-box", "/home/can/kestrel");
        let file = root.join("src").join("render").join("queue.cpp");
        assert_eq!(file.file_name().unwrap(), "queue.cpp");
        assert_eq!(file.extension().unwrap(), "cpp");
        assert_eq!(split_ssh_path(&file), Some(("build-box".into(), "/home/can/kestrel/src/render/queue.cpp".into())));
        assert_eq!(split_ssh_path(&ssh_path("box", "/")), Some(("box".into(), "/".into())));
        assert!(file.starts_with(&root));
        assert_eq!(split_ssh_path(Path::new("dove-ssh:")), None);
        assert_eq!(split_ssh_path(Path::new("src/main.rs")), None);
    }

    #[test]
    fn networks_from_addresses() {
        assert_eq!(Network::of("100.101.7.12".parse().unwrap()), Network::Tailscale);
        assert_eq!(Network::of("100.128.0.1".parse().unwrap()), Network::Internet);
        assert_eq!(Network::of("192.168.1.4".parse().unwrap()), Network::Lan);
        assert_eq!(Network::of("127.0.0.1".parse().unwrap()), Network::Loopback);
        assert_eq!(Network::of("fd7a:115c:a1e0::1".parse().unwrap()), Network::Tailscale);
    }

    #[test]
    fn latency_formatting() {
        assert_eq!(format_latency(Duration::from_micros(400)), "0.4 ms");
        assert_eq!(format_latency(Duration::from_micros(18_400)), "18 ms");
        assert_eq!(format_latency(Duration::from_millis(1_240)), "1.2 s");
    }

    #[test]
    fn transport_labels() {
        let home = Path::new("/home/can");
        let config = SshConfig::parse("Host a\n HostName 10.0.0.2\nHost j\n ProxyJump bastion,inner\n", home);
        let probe = Probe { latency: Duration::from_millis(18), network: Network::Tailscale };
        assert_eq!(ssh_transport_label(&config.resolve("a"), Some(&Ok(probe))), "ssh · 18 ms · Tailscale");
        assert_eq!(ssh_transport_label(&config.resolve("j"), None), "ssh via bastion");
        let refused = Err(std::io::Error::other("refused"));
        assert_eq!(ssh_transport_label(&config.resolve("a"), Some(&refused)), "ssh · unreachable");
    }

    #[test]
    fn terminal_commands() {
        assert_eq!(
            ssh_terminal_command("build-box", Some("/home/can/my code")),
            (
                "ssh".to_string(),
                vec![
                    "-tt".to_string(),
                    "--".to_string(),
                    "build-box".to_string(),
                    "cd '/home/can/my code' 2>/dev/null; exec \"${SHELL:-/bin/sh}\" -l".to_string()
                ]
            )
        );
        assert_eq!(ssh_terminal_command("b", Some("~/kestrel")).1[3], "cd ~/kestrel 2>/dev/null; exec \"${SHELL:-/bin/sh}\" -l");
        assert_eq!(ssh_terminal_command("b", None).1, ["-tt", "--", "b"]);
        assert_eq!(ssh_terminal_command("-oProxyCommand=evil", None).1, ["-tt", "--", "-oProxyCommand=evil"]);
        assert_eq!(wsl_terminal_command("Ubuntu", Some("/root")).1, ["-d", "Ubuntu", "--cd", "/root"]);
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn probes_a_listening_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let host = SshConfig::parse(&format!("Host me\n HostName 127.0.0.1\n Port {port}\n"), Path::new("/h")).resolve("me");
        let probe = probe(&host, Duration::from_secs(2)).unwrap();
        assert_eq!(probe.network, Network::Loopback);
        assert!(probe.latency < Duration::from_secs(2));
    }
}
