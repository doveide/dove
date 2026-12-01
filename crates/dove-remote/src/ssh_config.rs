//! The hosts in `~/.ssh/config`, resolved the way OpenSSH resolves them.
//!
//! Only what dove needs is resolved: `HostName`, `User`, `Port`,
//! `IdentityFile`, `IdentitiesOnly`, `IdentityAgent`, `ProxyJump` and
//! `ProxyCommand`. `Include` is followed (relative to `~/.ssh`, with `*`
//! and `?` globs); `Match` blocks can't be evaluated without a connection,
//! so their directives are skipped.

use std::path::{Path, PathBuf};

/// Nested `Include`s followed at most, as in OpenSSH.
const MAX_INCLUDE_DEPTH: usize = 16;

/// One host from the config, with its directives resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshHost {
    /// The name in the `Host` line, what `ssh <alias>` takes.
    pub alias: String,
    /// `HostName`, with `%h` expanded; the alias when not set.
    pub host_name: String,
    pub user: Option<String>,
    /// `Port`, 22 when not set.
    pub port: u16,
    /// `IdentityFile`s in order, `~` and `%d`/`%h`/`%r`/`%u` expanded.
    pub identity_files: Vec<PathBuf>,
    pub identities_only: bool,
    /// `IdentityAgent`: a socket or pipe path, or `none`.
    pub identity_agent: Option<String>,
    pub proxy_jump: Option<String>,
    pub proxy_command: Option<String>,
}

impl SshHost {
    /// Whether a direct TCP connection to `host_name:port` reaches the host
    /// (no jump host or proxy command in between).
    pub fn is_direct(&self) -> bool {
        self.proxy_jump.as_deref().is_none_or(|jump| jump.eq_ignore_ascii_case("none"))
            && self.proxy_command.as_deref().is_none_or(|command| command.eq_ignore_ascii_case("none"))
    }
}

/// One directive, in file order, with the block it belongs to.
#[derive(Clone, Debug)]
struct Directive {
    /// Index into [`SshConfig::blocks`].
    block: usize,
    keyword: String,
    args: Vec<String>,
}

/// What a directive applies to.
#[derive(Clone, Debug)]
enum Block {
    /// Before any `Host` or `Match`: every host.
    Global,
    /// `Host` patterns (negated ones start with `!`).
    Host(Vec<String>),
    /// A `Match` block: never applied.
    Match,
}

/// A parsed ssh config.
#[derive(Clone, Debug)]
pub struct SshConfig {
    blocks: Vec<Block>,
    directives: Vec<Directive>,
    /// The user's home, for `~` and `%d`.
    home: PathBuf,
}

impl Default for SshConfig {
    fn default() -> Self {
        Self { blocks: vec![Block::Global], directives: Vec::new(), home: PathBuf::new() }
    }
}

impl SshConfig {
    /// `~/.ssh/config`, or an empty config when there is none.
    pub fn load_default() -> Self {
        let Some(home) = dove_home::home_dir() else {
            return Self::default();
        };
        Self::load(&home.join(".ssh").join("config"), &home)
    }

    /// The config at `path`, following `Include`s relative to `home/.ssh`.
    pub fn load(path: &Path, home: &Path) -> Self {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let ssh_dir = home.join(".ssh");
        Self::parse_with(&text, home, &mut |pattern| read_include(pattern, &ssh_dir, home))
    }

    /// Parse `text` without following `Include`s.
    pub fn parse(text: &str, home: &Path) -> Self {
        Self::parse_with(text, home, &mut |_| Vec::new())
    }

    /// Parse `text`; `include` returns the texts an `Include` argument names.
    pub fn parse_with(text: &str, home: &Path, include: &mut dyn FnMut(&str) -> Vec<String>) -> Self {
        let mut config = Self { home: home.to_path_buf(), ..Self::default() };
        let mut current = 0;
        config.parse_into(text, &mut current, include, 0);
        config
    }

    fn parse_into(
        &mut self,
        text: &str,
        current: &mut usize,
        include: &mut dyn FnMut(&str) -> Vec<String>,
        depth: usize,
    ) {
        for line in text.lines() {
            let Some((keyword, args)) = split_line(line) else {
                continue;
            };
            match keyword.as_str() {
                "host" => {
                    self.blocks.push(Block::Host(args));
                    *current = self.blocks.len() - 1;
                }
                "match" => {
                    self.blocks.push(Block::Match);
                    *current = self.blocks.len() - 1;
                }
                "include" => {
                    if depth >= MAX_INCLUDE_DEPTH {
                        continue;
                    }
                    for pattern in args {
                        for text in include(&pattern) {
                            // An included file's directives stay in the block
                            // that includes it until it opens its own.
                            self.parse_into(&text, current, include, depth + 1);
                        }
                    }
                }
                _ => self.directives.push(Directive { block: *current, keyword, args }),
            }
        }
    }

    /// The concrete host names in `Host` lines, in file order, without
    /// patterns (`*`, `?`) or negations.
    pub fn aliases(&self) -> Vec<String> {
        let mut aliases: Vec<String> = Vec::new();
        for block in &self.blocks {
            let Block::Host(patterns) = block else {
                continue;
            };
            for pattern in patterns {
                let concrete = !pattern.starts_with('!') && !pattern.contains(['*', '?']);
                if concrete && !aliases.iter().any(|alias| alias.eq_ignore_ascii_case(pattern)) {
                    aliases.push(pattern.clone());
                }
            }
        }
        aliases
    }

    /// Every concrete host, resolved.
    pub fn hosts(&self) -> Vec<SshHost> {
        self.aliases().iter().map(|alias| self.resolve(alias)).collect()
    }

    /// `alias` resolved: the first value of each directive from the blocks
    /// that match it wins, `IdentityFile`s accumulate.
    pub fn resolve(&self, alias: &str) -> SshHost {
        let matches: Vec<bool> = self.blocks.iter().map(|block| block_matches(block, alias)).collect();
        let mut host_name: Option<String> = None;
        let mut user = None;
        let mut port = None;
        let mut identity_files = Vec::new();
        let mut identities_only = None;
        let mut identity_agent = None;
        let mut proxy_jump = None;
        let mut proxy_command = None;
        for directive in &self.directives {
            if !matches[directive.block] {
                continue;
            }
            let Some(first) = directive.args.first() else {
                continue;
            };
            match directive.keyword.as_str() {
                "hostname" => {
                    host_name.get_or_insert_with(|| first.replace("%h", alias).replace("%%", "%"));
                }
                "user" => {
                    user.get_or_insert_with(|| first.clone());
                }
                "port" => {
                    if port.is_none() {
                        port = first.parse::<u16>().ok();
                    }
                }
                "identityfile" => identity_files.push(first.clone()),
                "identitiesonly" => {
                    identities_only.get_or_insert(first.eq_ignore_ascii_case("yes"));
                }
                "identityagent" => {
                    identity_agent.get_or_insert_with(|| first.clone());
                }
                // ProxyJump takes one comma-separated list.
                "proxyjump" => {
                    proxy_jump.get_or_insert_with(|| first.clone());
                }
                // ProxyCommand is the rest of the line, words and all.
                "proxycommand" => {
                    proxy_command.get_or_insert_with(|| directive.args.join(" "));
                }
                _ => {}
            }
        }
        let host_name = host_name.unwrap_or_else(|| alias.to_string());
        let remote_user = user.clone().unwrap_or_else(local_user);
        let identity_files = identity_files
            .into_iter()
            .map(|file| self.expand_path(&file, alias, &host_name, &remote_user))
            .collect();
        SshHost {
            alias: alias.to_string(),
            host_name,
            user,
            port: port.unwrap_or(22),
            identity_files,
            identities_only: identities_only.unwrap_or(false),
            identity_agent,
            proxy_jump,
            proxy_command,
        }
    }

    /// `~` and the `%d %h %r %u %%` tokens of an `IdentityFile`.
    fn expand_path(&self, file: &str, alias: &str, host_name: &str, remote_user: &str) -> PathBuf {
        let home = self.home.to_string_lossy();
        let mut out = String::with_capacity(file.len());
        let mut chars = file.chars().peekable();
        if file.starts_with('~') {
            chars.next();
            out.push_str(&home);
        }
        while let Some(ch) = chars.next() {
            if ch != '%' {
                out.push(ch);
                continue;
            }
            match chars.next() {
                Some('d') => out.push_str(&home),
                Some('h') => out.push_str(host_name),
                Some('n') => out.push_str(alias),
                Some('r') => out.push_str(remote_user),
                Some('u') => out.push_str(&local_user()),
                Some('%') => out.push('%'),
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        }
        PathBuf::from(out)
    }
}

/// The local user name, OpenSSH's default remote user.
fn local_user() -> String {
    std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default()
}

fn block_matches(block: &Block, alias: &str) -> bool {
    match block {
        Block::Global => true,
        Block::Match => false,
        Block::Host(patterns) => {
            let mut matched = false;
            for pattern in patterns {
                if let Some(negated) = pattern.strip_prefix('!') {
                    if glob_match(negated, alias) {
                        return false;
                    }
                } else if glob_match(pattern, alias) {
                    matched = true;
                }
            }
            matched
        }
    }
}

/// OpenSSH's pattern match: `*` any run, `?` one character, ignoring case.
/// A comma-separated list matches when any item does.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.contains(',') {
        return pattern.split(',').any(|item| glob_match(item, text));
    }
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&ch| ch == '*')
}

/// A line's lowercased keyword and its arguments, or `None` for blank
/// lines and comments. Accepts `Keyword value`, `Keyword=value` and quoted
/// arguments.
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let split = line.find(|ch: char| ch.is_whitespace() || ch == '=').unwrap_or(line.len());
    let keyword = line[..split].to_ascii_lowercase();
    let mut rest = line[split..].trim_start();
    if let Some(after) = rest.strip_prefix('=') {
        rest = after.trim_start();
    }
    Some((keyword, split_args(rest)))
}

/// Whitespace-separated words; double quotes group a word with spaces.
fn split_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut in_word = false;
    for ch in text.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            ch if ch.is_whitespace() && !quoted => {
                if in_word {
                    args.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            ch => {
                current.push(ch);
                in_word = true;
            }
        }
    }
    if in_word {
        args.push(current);
    }
    args
}

/// The texts an `Include` argument names: `~/`-relative, absolute, or
/// relative to `~/.ssh`, with globs in the file name.
fn read_include(pattern: &str, ssh_dir: &Path, home: &Path) -> Vec<String> {
    let path = if let Some(rest) = pattern.strip_prefix("~/").or_else(|| pattern.strip_prefix("~\\")) {
        home.join(rest)
    } else if Path::new(pattern).is_absolute() {
        PathBuf::from(pattern)
    } else {
        ssh_dir.join(pattern)
    };
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    if !name.contains(['*', '?']) {
        return std::fs::read_to_string(&path).ok().into_iter().collect();
    }
    let Some(dir) = path.parent() else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_file()
                        && path.file_name().is_some_and(|file| glob_match(&name, &file.to_string_lossy()))
                })
                .collect()
        })
        .unwrap_or_default();
    // OpenSSH includes glob matches in lexical order.
    files.sort();
    files.into_iter().filter_map(|path| std::fs::read_to_string(path).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from("/home/can")
    }

    const CONFIG: &str = r#"
# Global defaults come first.
ServerAliveInterval 30

Host build-box
    HostName 100.101.7.12
    User can
    IdentityFile ~/.ssh/id_ed25519_build

Host scratch scratch2
  HostName=%h.lan
  Port 2222

Host "quoted box"
  HostName quoted.example.com

Match host *.corp exec "true"
  User nobody

Host *.corp !secret.corp
  User corp-user
  ProxyJump bastion

Host *
  User fallback
  IdentityFile %d/.ssh/id_%r
  IdentitiesOnly yes
"#;

    #[test]
    fn lists_concrete_aliases_in_order() {
        let config = SshConfig::parse(CONFIG, &home());
        assert_eq!(config.aliases(), ["build-box", "scratch", "scratch2", "quoted box"]);
    }

    #[test]
    fn first_value_wins_and_identity_files_accumulate() {
        let config = SshConfig::parse(CONFIG, &home());
        let host = config.resolve("build-box");
        assert_eq!(host.host_name, "100.101.7.12");
        assert_eq!(host.user.as_deref(), Some("can"));
        assert_eq!(host.port, 22);
        assert!(host.identities_only);
        assert_eq!(
            host.identity_files,
            [PathBuf::from("/home/can/.ssh/id_ed25519_build"), PathBuf::from("/home/can/.ssh/id_can")]
        );
        assert!(host.is_direct());
    }

    #[test]
    fn hostname_tokens_and_equals_syntax() {
        let config = SshConfig::parse(CONFIG, &home());
        let host = config.resolve("scratch2");
        assert_eq!(host.host_name, "scratch2.lan");
        assert_eq!(host.port, 2222);
        assert_eq!(host.user.as_deref(), Some("fallback"));
    }

    #[test]
    fn wildcards_negations_and_match_blocks() {
        let config = SshConfig::parse(CONFIG, &home());
        let corp = config.resolve("db.corp");
        // The Match block is skipped; the wildcard Host applies.
        assert_eq!(corp.user.as_deref(), Some("corp-user"));
        assert_eq!(corp.proxy_jump.as_deref(), Some("bastion"));
        assert!(!corp.is_direct());
        let secret = config.resolve("secret.corp");
        assert_eq!(secret.user.as_deref(), Some("fallback"));
        assert_eq!(secret.proxy_jump, None);
        let unknown = config.resolve("elsewhere");
        assert_eq!(unknown.host_name, "elsewhere");
    }

    #[test]
    fn quoted_host_names() {
        let config = SshConfig::parse(CONFIG, &home());
        assert_eq!(config.resolve("quoted box").host_name, "quoted.example.com");
    }

    #[test]
    fn includes_are_inlined_in_place() {
        let main = "Include config.d/*\nHost main\n  HostName main.example\n";
        let mut seen = Vec::new();
        let config = SshConfig::parse_with(main, &home(), &mut |pattern| {
            seen.push(pattern.to_string());
            vec!["Host inc\n  User included\n  Port 2200\n".to_string()]
        });
        assert_eq!(seen, ["config.d/*"]);
        assert_eq!(config.aliases(), ["inc", "main"]);
        assert_eq!(config.resolve("inc").port, 2200);
        assert_eq!(config.resolve("main").user, None);
    }

    #[test]
    fn include_depth_is_bounded() {
        let config = SshConfig::parse_with("Include self\n", &home(), &mut |_| vec!["Include self\nHost x\n".into()]);
        assert_eq!(config.aliases(), ["x"]);
    }

    #[test]
    fn proxy_command_keeps_its_words() {
        let config = SshConfig::parse("Host p\n  ProxyCommand ssh -W %h:%p jump\n", &home());
        assert_eq!(config.resolve("p").proxy_command.as_deref(), Some("ssh -W %h:%p jump"));
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("*.corp", "db.CORP"));
        assert!(glob_match("b?ild-*", "build-box"));
        assert!(glob_match("a,b*", "bee"));
        assert!(!glob_match("*.corp", "corp"));
        assert!(glob_match("*", ""));
    }

    #[test]
    fn reads_real_files_with_globbed_includes() {
        let dir = std::env::temp_dir().join(format!("dove-ssh-config-{}", std::process::id()));
        let ssh = dir.join(".ssh");
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        std::fs::write(ssh.join("config"), "Include config.d/*.conf\nHost top\n").unwrap();
        std::fs::write(ssh.join("config.d").join("b.conf"), "Host bee\n").unwrap();
        std::fs::write(ssh.join("config.d").join("a.conf"), "Host ay\n").unwrap();
        std::fs::write(ssh.join("config.d").join("skip.txt"), "Host no\n").unwrap();
        let config = SshConfig::load(&ssh.join("config"), &dir);
        assert_eq!(config.aliases(), ["ay", "bee", "top"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
