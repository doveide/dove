//! `zword-mcp setup`: add zword-mcp to the MCP configuration of Claude Code,
//! Claude Desktop, Cursor, Pi and OpenCode in one step.
//!
//! The entry names this executable, a store and an import root by absolute
//! path; setup creates both directories. An entry that already exists under
//! the same name is never replaced without `--force`, a file that is not
//! valid JSON (JSONC for OpenCode) is never rewritten, and a file that is
//! changed is first copied beside itself. OpenCode's file is edited in place,
//! so its comments and layout stay. `--print` shows every action and writes
//! nothing. Nothing here uses the network.

use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use serde_json::{Map, Value, json};

// dove patch: `super::` (was `crate::`), the server module whether it is the
// root of the zword-mcp bin or `zword::server` in the library.
use super::jsonc;

#[derive(Args, Debug, Clone)]
pub struct SetupArgs {
    /// Client to configure; repeat for several. Defaults to every client
    /// whose configuration directory exists.
    #[arg(long, value_enum)]
    pub client: Vec<Client>,
    /// Show what would be written and create nothing.
    #[arg(long)]
    pub print: bool,
    /// Replace an existing entry of the same name.
    #[arg(long)]
    pub force: bool,
    /// Name of the server entry.
    #[arg(long, default_value = "zword")]
    pub name: String,
    /// Store directory, created if absent. Defaults to ~/zword/store.
    #[arg(long)]
    pub store: Option<PathBuf>,
    /// Directory clients may import files from, created if absent.
    /// Defaults to ~/zword/samples.
    #[arg(long)]
    pub import_root: Option<PathBuf>,
    /// Tools the server offers, as its --tools option takes them: compact
    /// (the default: common tools plus bounded discovery and invocation),
    /// core, all, apple, bytecode, console, or tool names, separated by commas
    /// (core,apple adds the Apple tools). Setup checks the list, writes it
    /// into the entry and reports how many tools and bytes of descriptions
    /// it selects.
    #[arg(long)]
    pub tools: Option<String>,
    /// Project directory whose .mcp.json Claude Code reads. Defaults to the
    /// current directory.
    #[arg(long)]
    pub project_dir: Option<PathBuf>,
    /// Windows: a SID the access-control check of the store and output
    /// folders treats as trusted (see docs/install.md). Setup checks the
    /// store with it and writes it into the entry. Repeatable.
    #[arg(long = "trust-windows-sid", value_name = "SID")]
    pub trust_windows_sid: Vec<String>,
    /// Windows: refuse a store whose parents other accounts can change
    /// (see docs/install.md). Setup checks the store with it and writes it
    /// into the entry.
    #[arg(long = "strict-path-trust")]
    pub strict_path_trust: bool,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    ClaudeCode,
    ClaudeDesktop,
    Cursor,
    Pi,
    #[value(name = "opencode")]
    OpenCode,
}

impl Client {
    const ALL: [Client; 5] = [
        Client::ClaudeCode,
        Client::ClaudeDesktop,
        Client::Cursor,
        Client::Pi,
        Client::OpenCode,
    ];

    fn label(self) -> &'static str {
        match self {
            Client::ClaudeCode => "Claude Code",
            Client::ClaudeDesktop => "Claude Desktop",
            Client::Cursor => "Cursor",
            Client::Pi => "Pi",
            Client::OpenCode => "OpenCode",
        }
    }
}

/// Where the clients keep their files on this machine.
#[derive(Debug, Clone)]
pub struct Environment {
    pub home: PathBuf,
    /// `%APPDATA%` on Windows.
    pub appdata: Option<PathBuf>,
    /// `$XDG_CONFIG_HOME` elsewhere.
    pub xdg_config: Option<PathBuf>,
    /// `$PI_CODING_AGENT_DIR`; `~/.pi/agent` when unset.
    pub pi_agent_dir: Option<PathBuf>,
    /// `$OPENCODE_CONFIG_DIR`, which replaces OpenCode's global configuration
    /// directory.
    pub opencode_config_dir: Option<PathBuf>,
    /// `std::env::consts::OS`.
    pub os: &'static str,
    pub current_dir: PathBuf,
    /// The zword-mcp executable the entry launches.
    pub executable: PathBuf,
    /// Whether the server will accept the store location: the error it
    /// would give, or the notes it would print.
    pub store_check: fn(&Path) -> Result<Vec<String>>,
}

#[derive(Clone, Copy)]
enum ConfigScope {
    Project,
    User,
}

impl Environment {
    /// This process's environment.
    pub fn current() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .context("neither HOME nor USERPROFILE is set; pass --store and --import-root")?;
        Ok(Self {
            home,
            appdata: std::env::var_os("APPDATA").map(PathBuf::from),
            xdg_config: std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
            pi_agent_dir: std::env::var_os("PI_CODING_AGENT_DIR")
                .filter(|directory| !directory.is_empty())
                .map(PathBuf::from),
            opencode_config_dir: std::env::var_os("OPENCODE_CONFIG_DIR")
                .filter(|directory| !directory.is_empty())
                .map(PathBuf::from),
            os: std::env::consts::OS,
            current_dir: std::env::current_dir()?,
            executable: std::env::current_exe().context("finding the zword-mcp executable")?,
            store_check: |_| Ok(Vec::new()),
        })
    }

    /// The directory whose presence says the client is installed, and the
    /// configuration file in it.
    fn config(&self, client: Client, project: &Path) -> (PathBuf, PathBuf, ConfigScope) {
        match client {
            // Project scope: the file Claude Code reads for this directory
            // and that may be checked in. The user-scope file
            // (~/.claude.json) is Claude Code's own state, which it rewrites
            // while it runs, so setup prints the command for that instead.
            Client::ClaudeCode => (
                self.home.join(".claude"),
                project.join(".mcp.json"),
                ConfigScope::Project,
            ),
            Client::ClaudeDesktop => {
                let directory = match self.os {
                    "windows" => self
                        .appdata
                        .clone()
                        .unwrap_or_else(|| self.home.join("AppData").join("Roaming"))
                        .join("Claude"),
                    "macos" => self
                        .home
                        .join("Library")
                        .join("Application Support")
                        .join("Claude"),
                    _ => self
                        .xdg_config
                        .clone()
                        .unwrap_or_else(|| self.home.join(".config"))
                        .join("Claude"),
                };
                let file = directory.join("claude_desktop_config.json");
                (directory, file, ConfigScope::User)
            }
            Client::Cursor => {
                let directory = self.home.join(".cursor");
                let file = directory.join("mcp.json");
                (directory, file, ConfigScope::User)
            }
            // User-level, like `pi mcp add`: a project's .pi/mcp.json needs
            // project trust. Pi expands a leading `~` in
            // PI_CODING_AGENT_DIR; a relative value is taken from here.
            Client::Pi => {
                let directory = match &self.pi_agent_dir {
                    Some(directory) => {
                        absolute(&home_expanded(directory, &self.home), &self.current_dir)
                    }
                    None => self.home.join(".pi").join("agent"),
                };
                let file = directory.join("mcp.json");
                (directory, file, ConfigScope::User)
            }
            // The global configuration, read in every project, on every
            // system: `$OPENCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/opencode`
            // (an empty value counts as unset), else `~/.config/opencode`.
            // OpenCode reads opencode.json and opencode.jsonc there. Like
            // `opencode mcp add --global`, setup changes the first of the two
            // that exists, and otherwise creates opencode.json.
            Client::OpenCode => {
                let directory = match &self.opencode_config_dir {
                    Some(directory) => absolute(directory, &self.current_dir),
                    None => self
                        .xdg_config
                        .clone()
                        .filter(|directory| !directory.as_os_str().is_empty())
                        .unwrap_or_else(|| self.home.join(".config"))
                        .join("opencode"),
                };
                let file = OPENCODE_FILES
                    .iter()
                    .map(|name| directory.join(name))
                    .find(|file| file.is_file())
                    .unwrap_or_else(|| directory.join(OPENCODE_FILES[0]));
                (directory, file, ConfigScope::User)
            }
        }
    }

    fn detected(&self, client: Client) -> bool {
        match client {
            Client::ClaudeCode => {
                self.home.join(".claude").is_dir() || self.home.join(".claude.json").is_file()
            }
            // Any of ~/.pi, the agent directory, or the env override.
            Client::Pi => {
                self.config(client, &self.current_dir).0.is_dir()
                    || self.pi_agent_dir.is_some()
                    || self.home.join(".pi").is_dir()
            }
            Client::OpenCode => {
                self.config(client, &self.current_dir).0.is_dir()
                    || self.opencode_config_dir.is_some()
            }
            _ => self.config(client, &self.current_dir).0.is_dir(),
        }
    }
}

/// The tools a `--tools` list selects: what a client loads at start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolList {
    pub names: Vec<String>,
    /// Bytes of the tools' names, descriptions and argument schemas, as
    /// `tools/list` sends them.
    pub bytes: usize,
}

impl ToolList {
    fn summary(&self) -> String {
        format!(
            "{} tools, {} KB of tool descriptions in the client",
            self.names.len(),
            self.bytes.div_ceil(1024)
        )
    }
}

/// What setup did, or would do, for one client.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Written,
    Unchanged,
    /// An entry of that name exists and differs; `--force` was not given.
    Kept,
    Failed(String),
}

fn absolute(path: &Path, base: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    std::path::absolute(&joined).unwrap_or(joined)
}

/// `path` with a leading `~` component replaced by `home`, as Pi reads
/// PI_CODING_AGENT_DIR. `~user` is left as it is.
fn home_expanded(path: &Path, home: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) if rest.as_os_str().is_empty() => home.to_path_buf(),
        Ok(rest) => home.join(rest),
        Err(_) => path.to_path_buf(),
    }
}

/// The server entry for one client.
fn entry(client: Client, command: &Path, arguments: &[String]) -> Value {
    // OpenCode: one array holds the executable and its arguments.
    if client == Client::OpenCode {
        let words: Vec<String> = std::iter::once(command.to_string_lossy().into_owned())
            .chain(arguments.iter().cloned())
            .collect();
        return json!({ "type": "local", "command": words });
    }
    let mut entry = json!({
        "command": command.to_string_lossy(),
        "args": arguments,
    });
    if client == Client::ClaudeCode {
        entry["type"] = json!("stdio");
    }
    entry
}

fn regular_file(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn regular_or_missing(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if regular_file(&meta) => Ok(true),
        Ok(_) => bail!("refusing link or non-regular file {}", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("checking {}", path.display())),
    }
}

struct Config {
    #[cfg(unix)]
    metadata: fs::Metadata,
    #[cfg(windows)]
    dacl: ConfigDacl,
    link: Option<ConfigLink>,
    text: String,
}

#[cfg(windows)]
use zword::windows_path_trust::windows_profile::ConfigDacl;

/// Keep the original handle open until publication so its identity cannot
/// be recycled if the link or its destination changes while editing.
struct ConfigLink {
    alias: PathBuf,
    parent: PathBuf,
    target: PathBuf,
    original: fs::File,
}

/// Resolve the directory once and inspect the link through that path.
/// Backups and their staging files must use the same checked directory.
fn user_link_paths(alias: &Path) -> Result<(PathBuf, PathBuf)> {
    let parent = alias
        .parent()
        .context("missing config directory")?
        .canonicalize()?;
    let name = alias.file_name().context("missing config filename")?;
    let target = user_link_target(&parent, &parent.join(name))?;
    Ok((parent, target))
}

#[cfg(unix)]
fn user_link_target(parent: &Path, alias: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::MetadataExt;

    super::security::trusted_debug_path(parent, true)?;
    let link = fs::symlink_metadata(alias)?;
    ensure!(
        link.is_symlink() && link.uid() == super::security::effective_uid(),
        "configuration link must belong to the current user"
    );
    let target = alias.canonicalize()?;
    super::security::trusted_debug_path(&target, false)?;
    Ok(target)
}

#[cfg(windows)]
fn user_link_target(parent: &Path, alias: &Path) -> Result<PathBuf> {
    use std::os::windows::fs::{FileTypeExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, READ_CONTROL,
    };
    use zword::windows_path_trust::{windows_profile, with_strict_path_trust};

    let _source =
        with_strict_path_trust(true, || windows_profile::preflight_output_directory(parent))?;
    let link = fs::OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(alias)?;
    ensure!(
        link.metadata()?.file_type().is_symlink_file(),
        "expected a configuration file link"
    );
    windows_profile::linked_config_identity(&link)?;
    let target = alias.canonicalize()?;
    let directory = target.parent().context("missing target directory")?;
    let _destination = with_strict_path_trust(true, || {
        windows_profile::preflight_output_directory(directory)
    })?;
    Ok(target)
}

#[cfg(not(any(unix, windows)))]
fn user_link_target(_: &Path, _: &Path) -> Result<PathBuf> {
    bail!("cannot verify configuration link ownership on this platform")
}

impl ConfigLink {
    fn verify(&self) -> Result<()> {
        let (parent, target) = user_link_paths(&self.alias)?;
        ensure!(
            parent == self.parent && target == self.target,
            "configuration link changed during setup"
        );
        let current = open_config(&self.target)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let old = self.original.metadata()?;
            let new = current.metadata()?;
            ensure!(
                new.uid() == super::security::effective_uid()
                    && (old.dev(), old.ino()) == (new.dev(), new.ino()),
                "linked configuration must still be the user's original file"
            );
        }
        #[cfg(windows)]
        {
            use zword::windows_path_trust::windows_profile::linked_config_identity;
            ensure!(
                linked_config_identity(&self.original)? == linked_config_identity(&current)?,
                "linked configuration changed during setup"
            );
        }
        Ok(())
    }
}

fn open_config(path: &Path) -> Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    if !regular_file(&file.metadata()?) {
        bail!("refusing link or non-regular file {}", path.display());
    }
    Ok(file)
}

/// Both editors parse and back up exactly the bytes from this open file.
/// Project links can be planted by a checkout even when the user owns them.
fn read_config(path: &Path, scope: ConfigScope) -> Result<Option<Config>> {
    let paths = if matches!(scope, ConfigScope::User) && path.is_symlink() {
        Some(user_link_paths(path)?)
    } else {
        None
    };
    let source = paths.as_ref().map_or(path, |(_, target)| target.as_path());
    if !regular_or_missing(source)? {
        ensure!(paths.is_none(), "configuration link target disappeared");
        return Ok(None);
    }
    let mut file = open_config(source)?;
    let link = if let Some((parent, target)) = paths {
        let link = ConfigLink {
            alias: path.to_owned(),
            parent,
            target,
            original: file.try_clone()?,
        };
        link.verify()?;
        Some(link)
    } else {
        None
    };
    let mut text = String::new();
    file.read_to_string(&mut text)
        .with_context(|| format!("reading {} as UTF-8 text", path.display()))?;
    Ok(Some(Config {
        #[cfg(unix)]
        metadata: file.metadata()?,
        #[cfg(windows)]
        dacl: ConfigDacl::read(&file)?,
        link,
        text,
    }))
}

/// Add `entry` under `mcpServers.<name>` of the JSON file at `file`.
fn configure(
    file: &Path,
    scope: ConfigScope,
    name: &str,
    entry: &Value,
    force: bool,
    print: bool,
) -> Result<(Outcome, String)> {
    let original = read_config(file, scope)?;
    let mut document = match &original {
        None => Value::Object(Map::new()),
        Some(config) if config.text.trim_ascii().is_empty() => Value::Object(Map::new()),
        Some(config) => match serde_json::from_str::<Value>(&config.text) {
            Ok(document @ Value::Object(_)) => document,
            Ok(_) => bail!(
                "{} does not hold a JSON object; it was not changed",
                file.display()
            ),
            Err(error) => bail!(
                "{} is not valid JSON ({error}); it was not changed",
                file.display()
            ),
        },
    };
    let servers = document
        .as_object_mut()
        .expect("document is an object")
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(servers) = servers else {
        bail!(
            "mcpServers in {} is not a JSON object; it was not changed",
            file.display()
        );
    };
    match servers.get(name) {
        Some(existing) if existing == entry => {
            return Ok((
                Outcome::Unchanged,
                format!("{}: entry {name} is already configured", file.display()),
            ));
        }
        Some(existing) if !force => {
            return Ok((
                Outcome::Kept,
                format!(
                    "{}: an entry named {name} exists and differs, so it was kept \
                     (pass --force to replace it, or --name for another entry): {existing}",
                    file.display()
                ),
            ));
        }
        _ => {}
    }
    let replaced = servers.insert(name.to_owned(), entry.clone()).is_some();
    let verb = if replaced { "replace" } else { "add" };
    let mut text = serde_json::to_string_pretty(&document)?;
    text.push('\n');
    write_config(file, &text, original.as_ref(), print, verb, name, "")
}

#[cfg(unix)]
fn set_config_access(output: &fs::File, original: Option<&Config>) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};

    if let Some(config) = original {
        let source = &config.metadata;
        let created = output.metadata()?;
        if (source.uid(), source.gid()) != (created.uid(), created.gid()) {
            fchown(output, Some(source.uid()), Some(source.gid()))?;
        }
        // Restore even bits masked by umask, without carrying set-id bits.
        output.set_permissions(fs::Permissions::from_mode(source.mode() & 0o777))?;
    }
    Ok(())
}

#[cfg(windows)]
fn set_config_access(output: &fs::File, original: Option<&Config>) -> Result<()> {
    use zword::windows_path_trust::windows_profile;

    let Some(config) = original else {
        return windows_profile::protect_empty_file(output);
    };
    if config.link.is_some() {
        // A rename keeps the staging file's owner. An elevated token may
        // default to Administrators even though we verified a user-owned target.
        windows_profile::set_config_owner_to_user(output)?;
    }
    config.dacl.apply_to_empty_file(output)?;
    if config.link.is_some() {
        windows_profile::linked_config_identity(output)?;
    }
    Ok(())
}

/// Never open an existing destination for writing. A rename replaces the
/// directory entry without truncating any other name for the same file.
fn publish_config(path: &Path, text: &str, original: Option<&Config>) -> Result<()> {
    let temporary = path.with_file_name(format!(
        ".zword-setup-{}",
        super::security::generate_token()?
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_WRITE_DATA, READ_CONTROL,
            WRITE_DAC, WRITE_OWNER,
        };
        let mut access = FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC;
        if original.is_some_and(|config| config.link.is_some()) {
            access |= WRITE_OWNER;
        }
        options
            .access_mode(access)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut output = options.open(&temporary)?;
    let result = (|| -> Result<()> {
        set_config_access(&output, original)?;
        output.write_all(text.as_bytes())?;
        drop(output);
        if let Some(link) = original.and_then(|config| config.link.as_ref()) {
            link.verify()?;
        }
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Write `text` to `file` after copying an existing file to
/// `<file>.zword-backup`, through a temporary file renamed over it; with
/// `print`, only say what would be done.
fn write_config(
    file: &Path,
    text: &str,
    original: Option<&Config>,
    print: bool,
    verb: &str,
    name: &str,
    place: &str,
) -> Result<(Outcome, String)> {
    if print {
        return Ok((
            Outcome::Written,
            format!("{}: would {verb} entry {name}{place}", file.display()),
        ));
    }
    let link = original.and_then(|config| config.link.as_ref());
    let directory = if let Some(link) = link {
        link.verify()?;
        &link.parent
    } else {
        let directory = file.parent().context("missing config directory")?;
        fs::create_dir_all(directory)
            .with_context(|| format!("creating {}", directory.display()))?;
        directory
    };
    let leaf = file
        .file_name()
        .context("missing config filename")?
        .to_string_lossy();
    let destination = link.map_or(file, |link| link.target.as_path());
    if regular_or_missing(destination)? != original.is_some() {
        bail!("{} changed during setup", file.display());
    }
    // Also refuse a link at the staging name used by earlier releases.
    regular_or_missing(&directory.join(format!(".{leaf}.zword-setup")))?;
    let backup = directory.join(format!("{leaf}.zword-backup"));
    if regular_or_missing(&backup)? && link.is_some() && backup.canonicalize()? == destination {
        bail!("configuration points to its own backup");
    }
    let mut note = String::new();
    if let Some(config) = original {
        publish_config(&backup, &config.text, original)
            .with_context(|| format!("backing up {}", file.display()))?;
        note = format!("; the previous file is at {}", backup.display());
    }
    publish_config(destination, text, original)
        .with_context(|| format!("replacing {}", file.display()))?;
    Ok((
        Outcome::Written,
        format!(
            "{}: {}ed entry {name}{place}{note}",
            file.display(),
            verb.trim_end_matches('e')
        ),
    ))
}

/// The files OpenCode reads in a configuration directory, in its order.
const OPENCODE_FILES: [&str; 2] = ["opencode.json", "opencode.jsonc"];

/// OpenCode's configuration schema, named in a file setup creates.
const OPENCODE_SCHEMA: &str = "https://opencode.ai/config.json";

/// Whether an entry directly under OpenCode's `mcp` is a server, as OpenCode
/// tells its own `servers` and `timeout` keys from servers of those names.
fn is_opencode_server(node: &jsonc::Node) -> bool {
    node.as_object()
        .and_then(|object| object.get("type"))
        .is_some_and(|kind| {
            matches!(&kind.kind, jsonc::Kind::Scalar(Value::String(kind)) if kind == "local" || kind == "remote")
        })
}

/// Add `entry` under `mcp.servers.<name>` of OpenCode's JSON or JSONC file.
///
/// The file is edited in place: comments, the order and layout of the
/// other members, and a trailing-comma style stay as they are. An entry of
/// that name directly under `mcp`, the layout before OpenCode 1.19, counts
/// as existing and is compared or replaced where it is. The edited text is
/// read back and must equal the intended document before it is written.
fn configure_opencode(
    file: &Path,
    name: &str,
    entry: &Value,
    force: bool,
    print: bool,
) -> Result<(Outcome, String)> {
    let not_changed = |what: String| anyhow::anyhow!("{what}; it was not changed");
    let original = read_config(file, ConfigScope::User)?;
    let text = original.as_ref().map(|config| config.text.as_str());
    let native = " under mcp.servers".to_owned();
    let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
        let document = json!({
            "$schema": OPENCODE_SCHEMA,
            "mcp": { "servers": { name: entry } },
        });
        let mut text = serde_json::to_string_pretty(&document)?;
        text.push('\n');
        return write_config(file, &text, original.as_ref(), print, "add", name, &native);
    };
    let root = jsonc::parse(text).map_err(|error| {
        not_changed(format!(
            "{} is not valid JSON or JSONC ({error:#})",
            file.display()
        ))
    })?;
    let Some(object) = root.as_object() else {
        return Err(not_changed(format!(
            "{} does not hold a JSON object",
            file.display()
        )));
    };
    let unit = jsonc::indent_unit(text, &root);
    let mut expected = root.value();
    let servers_value = json!({ name: entry });
    let (edits, verb, place) = match object.get("mcp") {
        None => {
            expected["mcp"] = json!({ "servers": servers_value });
            (
                jsonc::insert_member(text, &root, "mcp", &expected["mcp"], &unit),
                "add",
                native,
            )
        }
        Some(mcp) => {
            let Some(mcp_object) = mcp.as_object() else {
                return Err(not_changed(format!(
                    "mcp in {} is not a JSON object",
                    file.display()
                )));
            };
            let servers = match mcp_object.get("servers") {
                Some(servers) if is_opencode_server(servers) => {
                    return Err(not_changed(format!(
                        "mcp.servers in {} is a server entry of the layout before OpenCode 1.19; \
                         move it under mcp.servers, then run setup again",
                        file.display()
                    )));
                }
                Some(servers) => match servers.as_object() {
                    Some(_) => Some(servers),
                    None => {
                        return Err(not_changed(format!(
                            "mcp.servers in {} is not a JSON object",
                            file.display()
                        )));
                    }
                },
                None => None,
            };
            let legacy = mcp_object
                .members
                .iter()
                .find(|member| member.key == name)
                .filter(|member| {
                    !matches!(name, "servers" | "timeout") || is_opencode_server(&member.value)
                });
            let current = servers.and_then(|servers| {
                servers
                    .as_object()
                    .and_then(|object| object.members.iter().find(|member| member.key == name))
            });
            let (existing, path) = match (legacy, current) {
                (Some(_), Some(_)) => {
                    return Err(not_changed(format!(
                        "{} has entries named {name} both directly under mcp and under \
                         mcp.servers; remove one, then run setup again",
                        file.display()
                    )));
                }
                (Some(member), None) => (Some(member), " directly under mcp".to_owned()),
                (None, Some(member)) => (Some(member), native.clone()),
                (None, None) => (None, native.clone()),
            };
            match existing {
                Some(member) => {
                    let value = member.value.value();
                    if value == *entry {
                        return Ok((
                            Outcome::Unchanged,
                            format!("{}: entry {name} is already configured", file.display()),
                        ));
                    }
                    if !force {
                        return Ok((
                            Outcome::Kept,
                            format!(
                                "{}: an entry named {name} exists and differs, so it was kept \
                                 (pass --force to replace it, or --name for another entry): {value}",
                                file.display()
                            ),
                        ));
                    }
                    if legacy.is_some() {
                        expected["mcp"][name] = entry.clone();
                    } else {
                        expected["mcp"]["servers"][name] = entry.clone();
                    }
                    (
                        vec![jsonc::replace_value(text, member, entry, &unit)],
                        "replace",
                        path,
                    )
                }
                None => match servers {
                    Some(servers) => {
                        expected["mcp"]["servers"][name] = entry.clone();
                        (
                            jsonc::insert_member(text, servers, name, entry, &unit),
                            "add",
                            path,
                        )
                    }
                    None => {
                        expected["mcp"]["servers"] = servers_value.clone();
                        (
                            jsonc::insert_member(text, mcp, "servers", &servers_value, &unit),
                            "add",
                            path,
                        )
                    }
                },
            }
        }
    };
    let edited = jsonc::apply(text, edits);
    let read_back = jsonc::parse(&edited).map(|node| node.value()).ok();
    if read_back.as_ref() != Some(&expected) {
        return Err(not_changed(format!(
            "setup could not edit {} in place without changing anything else",
            file.display()
        )));
    }
    write_config(file, &edited, original.as_ref(), print, verb, name, &place)
}

/// The `--tools` list setup writes when none is given.
pub const DEFAULT_TOOLS: &str = "compact";

/// Run setup. Returns the outcome per client; `out` receives the report.
/// `tools` resolves a `--tools` list as the server does; a list the server
/// would refuse is refused here, before anything is written.
pub fn run(
    args: &SetupArgs,
    environment: &Environment,
    tools: &dyn Fn(&str) -> Result<ToolList>,
    out: &mut dyn Write,
) -> Result<Vec<(Client, Outcome)>> {
    // Compact starts with common tools and reaches specialists through
    // discovery and invocation without loading their schemas at startup.
    let selection = args.tools.as_deref().unwrap_or(DEFAULT_TOOLS);
    let selected = tools(selection)
        .with_context(|| format!("--tools {selection} is not a list the server accepts"))?;
    let zword_home = environment.home.join("zword");
    let store = absolute(
        args.store.as_deref().unwrap_or(&zword_home.join("store")),
        &environment.current_dir,
    );
    let import_root = absolute(
        args.import_root
            .as_deref()
            .unwrap_or(&zword_home.join("samples")),
        &environment.current_dir,
    );
    let project = absolute(
        args.project_dir
            .as_deref()
            .unwrap_or(&environment.current_dir),
        &environment.current_dir,
    );
    let command = absolute(&environment.executable, &environment.current_dir);
    let mut arguments = vec![
        "--store".to_owned(),
        store.to_string_lossy().into_owned(),
        "--import-root".to_owned(),
        import_root.to_string_lossy().into_owned(),
    ];
    arguments.extend(["--tools".to_owned(), selection.to_owned()]);
    for sid in &args.trust_windows_sid {
        arguments.extend(["--trust-windows-sid".to_owned(), sid.clone()]);
    }
    if args.strict_path_trust {
        arguments.push("--strict-path-trust".to_owned());
    }
    let created = if args.print {
        "would be created"
    } else {
        "created"
    };
    writeln!(
        out,
        "zword-mcp setup{}",
        if args.print {
            " (dry run: nothing is written)"
        } else {
            ""
        }
    )?;
    writeln!(out, "  server:      {}", command.display())?;
    for (label, directory) in [("store", &store), ("import root", &import_root)] {
        if directory.is_dir() {
            writeln!(out, "  {label:<12} {} (exists)", directory.display())?;
        } else {
            if !args.print {
                fs::create_dir_all(directory)
                    .with_context(|| format!("creating {}", directory.display()))?;
            }
            writeln!(out, "  {label:<12} {} ({created})", directory.display())?;
        }
    }
    // A store the server would refuse is said here, with the folder, the
    // principal and the commands, before any client is configured.
    match (environment.store_check)(&store) {
        Ok(notes) => {
            for note in notes {
                writeln!(out, "  note: {note}")?;
            }
        }
        Err(error) if args.print => {
            writeln!(
                out,
                "  The server would refuse this store location:\n{error:#}"
            )?;
        }
        Err(error) => {
            return Err(error.context(format!(
                "zword-mcp would refuse the store location {}; no client was configured",
                store.display()
            )));
        }
    }
    writeln!(out, "  {:<12} {selection}: {}", "tools", selected.summary())?;
    if args.tools.is_none()
        && let Ok(all) = tools("all")
    {
        // The short list is the default; say how to reach the others.
        writeln!(
            out,
            "               compact is the default: {}. Discover specialists with \
             discover_tools and call them with invoke_tool. For every direct tool rerun \
             with --tools all ({}), or select groups with --tools core,apple, \
             --tools core,bytecode, or --tools core,console.",
            selected.names.join(", "),
            all.summary()
        )?;
    }
    let clients: Vec<Client> = if args.client.is_empty() {
        Client::ALL
            .into_iter()
            .filter(|client| environment.detected(*client))
            .collect()
    } else {
        let mut chosen: Vec<Client> = Vec::new();
        for client in &args.client {
            if !chosen.contains(client) {
                chosen.push(*client);
            }
        }
        chosen
    };
    if clients.is_empty() {
        writeln!(
            out,
            "No Claude Code, Claude Desktop, Cursor, Pi or OpenCode configuration directory was \
             found, so no file was changed. Add this entry under \"mcpServers\" in your client's \
             MCP configuration, or rerun with --client:"
        )?;
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(
                &json!({ &args.name: entry(Client::ClaudeDesktop, &command, &arguments) })
            )?
        )?;
        writeln!(
            out,
            "For OpenCode, add this entry under \"mcp\": {{\"servers\": ...}} in \
             ~/.config/opencode/opencode.json instead:"
        )?;
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(
                &json!({ &args.name: entry(Client::OpenCode, &command, &arguments) })
            )?
        )?;
    }
    let mut outcomes = Vec::new();
    for client in clients {
        let (_, file, scope) = environment.config(client, &project);
        let value = entry(client, &command, &arguments);
        let configured = if client == Client::OpenCode {
            configure_opencode(&file, &args.name, &value, args.force, args.print)
        } else {
            configure(&file, scope, &args.name, &value, args.force, args.print)
        };
        let outcome = match configured {
            Ok((outcome, message)) => {
                writeln!(out, "{}: {message}", client.label())?;
                outcome
            }
            Err(error) => {
                writeln!(out, "{}: failed: {error:#}", client.label())?;
                Outcome::Failed(format!("{error:#}"))
            }
        };
        if client == Client::ClaudeCode {
            let mut line = format!("claude mcp add --scope user {} --", args.name);
            for word in
                std::iter::once(command.to_string_lossy().into_owned()).chain(arguments.clone())
            {
                line.push(' ');
                if word.contains([' ', '"', '\'', '\\']) {
                    line.push_str(&format!("\"{}\"", word.replace('"', "\\\"")));
                } else {
                    line.push_str(&word);
                }
            }
            writeln!(
                out,
                "  Claude Code reads {} in that project. For every project, run: {line}",
                file.display()
            )?;
        }
        if client == Client::Pi {
            writeln!(
                out,
                "  Pi reads {} in every project and loads it at start-up (or after /reload). \
                 For one project only, add the same entry to .pi/mcp.json there; Pi reads a \
                 project's MCP servers after it is granted project trust. `pi mcp list` shows \
                 whether the server connected.",
                file.display()
            )?;
        }
        if client == Client::OpenCode {
            writeln!(
                out,
                "  OpenCode reads {} in every project and starts the server with a new session. \
                 OpenCode 1.19 and later read entries under mcp.servers; for an earlier version, \
                 move the entry directly under mcp. `opencode mcp list` shows whether the server \
                 connected.",
                file.display()
            )?;
        }
        outcomes.push((client, outcome));
    }
    if outcomes
        .iter()
        .any(|(_, outcome)| *outcome == Outcome::Written)
        && !args.print
    {
        writeln!(
            out,
            "Restart the client to load the server. Put the binaries to analyze under {}, \
             then ask for example: decompile main in <file>.",
            import_root.display()
        )?;
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "zword-setup-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn setup_refuses_linked_config_and_outputs() {
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new("links");
        let file = scratch.0.join(".mcp.json");
        let target = scratch.0.join("target");
        fs::write(&target, b"{}").unwrap();
        for name in [
            ".mcp.json",
            ".mcp.json.zword-backup",
            "..mcp.json.zword-setup",
        ] {
            let link = scratch.0.join(name);
            if link != file {
                fs::write(&file, b"{ }").unwrap();
            }
            symlink(&target, &link).unwrap();
            let result = configure(
                &file,
                ConfigScope::Project,
                "zword",
                &json!({}),
                true,
                false,
            );
            assert_eq!(fs::read(&target).unwrap(), b"{}", "{name}");
            assert!(link.is_symlink(), "{name}");
            assert!(result.is_err(), "{name}");
            if link != file {
                assert_eq!(fs::read(&file).unwrap(), b"{ }");
            }
            fs::remove_file(link).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn setup_updates_owned_user_config_targets_and_keeps_the_links() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        let scratch = Scratch::new("dotfiles");
        let env = environment(&scratch.0, "linux");
        let dotfiles = env.home.join("dotfiles");
        fs::create_dir_all(&dotfiles).unwrap();
        for (client, relative, text) in [
            (Client::Cursor, "../dotfiles/cursor.json", "{ }\n"),
            (
                Client::OpenCode,
                "../../dotfiles/open.jsonc",
                "{\n  // keep me\n}\n",
            ),
        ] {
            let (dir, file, _) = env.config(client, &env.current_dir);
            fs::create_dir_all(&dir).unwrap();
            let target = dir.join(relative);
            fs::write(&target, text).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
            let old = fs::File::open(&target).unwrap();
            symlink(relative, &file).unwrap();
            let backup = file.with_extension("json.zword-backup");
            let mut options = args(&[client]);
            options.print = true;
            let (outcomes, report) = run_quiet(&options, &env);
            assert_eq!(outcomes, [(client, Outcome::Written)], "{report}");
            assert_eq!(fs::read_to_string(&target).unwrap(), text);
            assert!(!backup.exists());
            options.print = false;
            let (outcomes, report) = run_quiet(&options, &env);
            assert_eq!(outcomes, [(client, Outcome::Written)], "{report}");
            assert_eq!(fs::read_link(&file).unwrap(), Path::new(relative));
            assert_ne!(
                fs::metadata(&target).unwrap().ino(),
                old.metadata().unwrap().ino()
            );
            assert_eq!(fs::read_to_string(&backup).unwrap(), text);
            for path in [&target, &backup] {
                assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
            }
            let updated = fs::read_to_string(&target).unwrap();
            assert!(updated.contains("\"zword\""));
            if client == Client::OpenCode {
                assert!(updated.contains("// keep me"));
            }
            assert_eq!(run_quiet(&options, &env).0, [(client, Outcome::Unchanged)]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn setup_rejects_project_links_and_unsafe_user_config_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let scratch = Scratch::new("unsafe-dotfiles");
        let env = environment(&scratch.0, "linux");
        let target = scratch.0.join("target");
        fs::write(&target, b"{}").unwrap();
        let reject = |client| {
            let (result, report) = run_quiet(&args(&[client]), &env);
            assert!(matches!(result[0].1, Outcome::Failed(_)), "{report}");
            assert_eq!(fs::read(&target).unwrap(), b"{}");
        };
        fs::create_dir_all(&env.current_dir).unwrap();
        symlink(&target, env.current_dir.join(".mcp.json")).unwrap();
        let project = Client::ALL
            .into_iter()
            .find(|&client| matches!(env.config(client, &env.current_dir).2, ConfigScope::Project))
            .unwrap();
        reject(project);
        let (dir, file, _) = env.config(Client::Cursor, &env.current_dir);
        fs::create_dir_all(&dir).unwrap();
        for invalid in [scratch.0.join("missing"), dir.clone()] {
            symlink(&invalid, &file).unwrap();
            reject(Client::Cursor);
            fs::remove_file(&file).unwrap();
        }
        symlink(&target, &file).unwrap();
        for name in ["mcp.json.zword-backup", ".mcp.json.zword-setup"] {
            let output = dir.join(name);
            symlink(&target, &output).unwrap();
            reject(Client::Cursor);
            assert!(output.is_symlink());
            fs::remove_file(output).unwrap();
        }
        fs::set_permissions(&target, fs::Permissions::from_mode(0o666)).unwrap();
        reject(Client::Cursor);
        assert!(file.is_symlink());
        if super::super::security::effective_uid() == 0 {
            fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
            std::os::unix::fs::chown(&target, Some(65534), None).unwrap();
            reject(Client::Cursor);
        }
    }

    #[cfg(unix)]
    #[test]
    fn setup_rejects_redirected_config_directory_even_when_target_matches() {
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new("redirected-dotfiles");
        let target = scratch.0.join("config");
        let original_dir = scratch.0.join("original");
        let redirected = scratch.0.join("redirected");
        fs::write(&target, b"{}").unwrap();
        for directory in [&original_dir, &redirected] {
            fs::create_dir(directory).unwrap();
            symlink(&target, directory.join("mcp.json")).unwrap();
        }
        let parent = scratch.0.join("client");
        let file = parent.join("mcp.json");
        symlink(&original_dir, &parent).unwrap();
        let original = read_config(&file, ConfigScope::User).unwrap().unwrap();
        fs::remove_file(&parent).unwrap();
        symlink(&redirected, &parent).unwrap();
        assert!(
            write_config(&file, "changed", Some(&original), false, "add", "zword", "").is_err()
        );
        assert_eq!(fs::read(&target).unwrap(), b"{}");
        for directory in [&original_dir, &redirected] {
            assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
            assert!(directory.join("mcp.json").is_symlink());
        }
    }

    #[cfg(unix)]
    #[test]
    fn setup_refuses_a_retargeted_user_link_or_replaced_file_before_publication() {
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new("retarget");
        for replace_link in [true, false] {
            let alias = scratch.0.join("mcp.json");
            let target = scratch.0.join("config");
            let other = scratch.0.join("other");
            fs::write(&target, b"{}").unwrap();
            fs::write(&other, b"{ }").unwrap();
            symlink(&target, &alias).unwrap();
            let original = read_config(&alias, ConfigScope::User).unwrap().unwrap();
            if replace_link {
                fs::remove_file(&alias).unwrap();
                symlink(&other, &alias).unwrap();
            } else {
                fs::rename(&other, &target).unwrap();
            }
            assert!(
                write_config(
                    &alias,
                    "changed",
                    Some(&original),
                    false,
                    "add",
                    "zword",
                    ""
                )
                .is_err()
            );
            assert!(alias.is_symlink());
            assert_eq!(fs::read(&alias).unwrap(), b"{ }");
            assert!(!scratch.0.join("mcp.json.zword-backup").exists());
            fs::remove_file(alias).unwrap();
        }
    }

    #[test]
    fn setup_replaces_a_backup_without_writing_through_hard_links() {
        let scratch = Scratch::new("hard-links");
        let file = scratch.0.join("opencode.json");
        let backup = scratch.0.join("opencode.json.zword-backup");
        let target = scratch.0.join("target");
        fs::write(&target, b"unchanged").unwrap();
        fs::hard_link(&target, &backup).unwrap();
        fs::write(&file, b"{}").unwrap();
        configure_opencode(&file, "zword", &json!({}), true, false).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"unchanged");
        assert_eq!(fs::read(&backup).unwrap(), b"{}");
    }

    #[cfg(unix)]
    #[test]
    fn setup_preserves_config_and_backup_modes() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = Scratch::new("permissions");
        for mode in [0o400, 0o600, 0o640] {
            let file = scratch.0.join(format!("{mode}.json"));
            let backup = scratch.0.join(format!("{mode}.json.zword-backup"));
            fs::write(&file, b"{}").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            configure(&file, ConfigScope::User, "zword", &json!({}), true, false).unwrap();
            for path in [&file, &backup] {
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    mode
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn setup_updates_an_owned_windows_config_link_and_keeps_its_acl() {
        use std::os::windows::fs::{OpenOptionsExt, symlink_file};
        use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, WRITE_OWNER};
        use zword::windows_path_trust::windows_profile::{
            create_private_generated_file, linked_config_identity, set_config_owner_to_user,
        };

        let scratch = Scratch::new("windows-dotfiles");
        let env = environment(&scratch.0, "windows");
        let (dir, file, _) = env.config(Client::Cursor, &env.current_dir);
        fs::create_dir_all(&dir).unwrap();
        let target = env.home.join("saved.json");
        create_private_generated_file(&target)
            .unwrap()
            .write_all(b"{}")
            .unwrap();
        if let Err(error) = symlink_file(&target, &file) {
            if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) {
                eprintln!(
                    "Skipping Windows config link test because symlink creation requires privilege"
                );
                return;
            }
            panic!("creating configuration symlink: {error}");
        }
        // Setup checks both owners. Open the reparse point itself so
        // setting the link's owner does not follow it to the target.
        for path in [&target, &file] {
            let handle = fs::OpenOptions::new()
                .access_mode(WRITE_OWNER)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
                .unwrap();
            set_config_owner_to_user(&handle).unwrap();
        }
        let old = fs::File::open(&target).unwrap();
        let before = ConfigDacl::read(&old).unwrap();
        let id = linked_config_identity(&old).unwrap();
        let options = args(&[Client::Cursor]);
        let (outcomes, report) = run_quiet(&options, &env);
        assert_eq!(outcomes, [(Client::Cursor, Outcome::Written)], "{report}");
        assert!(file.is_symlink());
        assert_eq!(file.canonicalize().unwrap(), target.canonicalize().unwrap());
        let updated = fs::File::open(&target).unwrap();
        assert_ne!(linked_config_identity(&updated).unwrap(), id);
        assert_eq!(ConfigDacl::read(&updated).unwrap(), before);
        assert!(read(&target)["mcpServers"]["zword"].is_object());
        let backup = dir.join("mcp.json.zword-backup");
        assert_eq!(fs::read(&backup).unwrap(), b"{}");
        let saved = fs::File::open(&backup).unwrap();
        linked_config_identity(&saved).unwrap();
        assert_eq!(ConfigDacl::read(&saved).unwrap(), before);
        assert_eq!(
            run_quiet(&options, &env).0,
            [(Client::Cursor, Outcome::Unchanged)]
        );
    }

    #[cfg(windows)]
    #[test]
    fn setup_preserves_private_config_and_backup_acl() {
        use zword::windows_path_trust::windows_profile::create_private_generated_file;

        let dacl = |path: &Path| ConfigDacl::read(&fs::File::open(path).unwrap()).unwrap();
        let scratch = Scratch::new("acl");
        let file = scratch.0.join("mcp.json");
        let backup = scratch.0.join("mcp.json.zword-backup");
        create_private_generated_file(&file)
            .unwrap()
            .write_all(b"{}")
            .unwrap();
        let before = dacl(&file);
        configure(&file, ConfigScope::User, "zword", &json!({}), true, false).unwrap();
        assert_eq!(dacl(&file), before);
        assert_eq!(dacl(&backup), before);

        let inherited = scratch.0.join("inherited.json");
        fs::write(&inherited, b"{}").unwrap();
        let before = dacl(&inherited);
        configure(
            &inherited,
            ConfigScope::User,
            "zword",
            &json!({}),
            true,
            false,
        )
        .unwrap();
        assert_eq!(dacl(&inherited), before);
        assert_eq!(dacl(&scratch.0.join("inherited.json.zword-backup")), before);
    }

    fn environment(root: &Path, os: &'static str) -> Environment {
        Environment {
            home: root.join("home"),
            appdata: Some(root.join("appdata")),
            xdg_config: None,
            pi_agent_dir: None,
            opencode_config_dir: None,
            os,
            current_dir: root.join("project"),
            executable: root.join("bin").join("zword-mcp"),
            store_check: |_| Ok(Vec::new()),
        }
    }

    fn args(clients: &[Client]) -> SetupArgs {
        SetupArgs {
            client: clients.to_vec(),
            print: false,
            force: false,
            name: "zword".to_owned(),
            store: None,
            import_root: None,
            tools: None,
            project_dir: None,
            trust_windows_sid: Vec::new(),
            strict_path_trust: false,
        }
    }

    fn read(path: &Path) -> Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// A stand-in for the server's catalog.
    fn catalog(selection: &str) -> Result<ToolList> {
        let names = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        match selection {
            "all" => Ok(ToolList {
                names: names(&["find_function", "decompile", "dyld_cache", "read_function"]),
                bytes: 4 * 1024,
            }),
            "core" => Ok(ToolList {
                names: names(&["find_function", "decompile"]),
                bytes: 1500,
            }),
            "compact" => Ok(ToolList {
                names: names(&[
                    "find_function",
                    "decompile",
                    "discover_tools",
                    "invoke_tool",
                ]),
                bytes: 1800,
            }),
            other => bail!("unknown tool or tool set {other}"),
        }
    }

    fn run_quiet(args: &SetupArgs, environment: &Environment) -> (Vec<(Client, Outcome)>, String) {
        let mut out = Vec::new();
        let outcomes = run(args, environment, &catalog, &mut out).unwrap();
        (outcomes, String::from_utf8(out).unwrap())
    }

    /// Setup configures compact by default, reports its size, and retains
    /// explicit core and all selections. A list the server would refuse
    /// changes nothing.
    #[test]
    fn the_tool_list_is_reported_offered_and_checked() {
        let scratch = Scratch::new("tools");
        let environment = environment(&scratch.0, "linux");
        let (_, report) = run_quiet(&args(&[Client::Cursor]), &environment);
        assert!(
            report.contains("tools        compact: 4 tools, 2 KB of tool descriptions"),
            "{report}"
        );
        assert!(
            report.contains(
                "compact is the default: find_function, decompile, discover_tools, invoke_tool"
            ) && report.contains("discover_tools and call them with invoke_tool")
                && report.contains("rerun with --tools all (4 tools, 4 KB of tool descriptions"),
            "{report}"
        );
        let file = environment.home.join(".cursor").join("mcp.json");
        let tools_option = |file: &Path| {
            let arguments = read(file)["mcpServers"]["zword"]["args"].clone();
            let arguments = arguments.as_array().unwrap().clone();
            arguments[arguments.len() - 2..].to_vec()
        };
        assert_eq!(tools_option(&file), [json!("--tools"), json!("compact")]);

        let mut all = args(&[Client::Cursor]);
        all.tools = Some("all".to_owned());
        all.force = true;
        let (_, report) = run_quiet(&all, &environment);
        assert!(
            report.contains("tools        all: 4 tools, 4 KB") && !report.contains("rerun with"),
            "{report}"
        );
        assert_eq!(tools_option(&file), [json!("--tools"), json!("all")]);

        let mut core = args(&[Client::Cursor]);
        core.tools = Some("core".to_owned());
        core.force = true;
        let (_, report) = run_quiet(&core, &environment);
        assert!(
            report.contains("tools        core: 2 tools, 2 KB"),
            "{report}"
        );
        assert_eq!(tools_option(&file), [json!("--tools"), json!("core")]);

        // A misspelled list is refused before any file or directory exists.
        let other = Scratch::new("tools-refused");
        let untouched = super::tests::environment(&other.0, "linux");
        let mut wrong = args(&[Client::Cursor]);
        wrong.tools = Some("cores".to_owned());
        let mut out = Vec::new();
        let error = run(&wrong, &untouched, &catalog, &mut out).unwrap_err();
        assert!(format!("{error:#}").contains("--tools cores"), "{error:#}");
        assert!(!other.0.join("home").exists());
    }

    /// Each client's file in its own format, at its own place, with the
    /// absolute server path, store and import root, which setup creates.
    #[test]
    fn every_client_gets_its_own_file_and_format() {
        for os in ["linux", "macos", "windows"] {
            let scratch = Scratch::new(&format!("formats-{os}"));
            let environment = environment(&scratch.0, os);
            let (outcomes, report) = run_quiet(
                &args(&[
                    Client::ClaudeCode,
                    Client::ClaudeDesktop,
                    Client::Cursor,
                    Client::Pi,
                    Client::OpenCode,
                ]),
                &environment,
            );
            assert_eq!(outcomes.len(), 5, "{report}");
            assert!(
                outcomes
                    .iter()
                    .all(|(_, outcome)| *outcome == Outcome::Written),
                "{report}"
            );
            let store = environment.home.join("zword").join("store");
            let samples = environment.home.join("zword").join("samples");
            assert!(store.is_dir() && samples.is_dir());
            let arguments = json!([
                "--store",
                store.to_string_lossy(),
                "--import-root",
                samples.to_string_lossy(),
                "--tools",
                "compact"
            ]);
            let command = json!(environment.executable.to_string_lossy());

            let code = read(&environment.current_dir.join(".mcp.json"));
            assert_eq!(
                code,
                json!({"mcpServers": {"zword": {"type": "stdio", "command": command, "args": arguments}}})
            );
            let desktop = match os {
                "windows" => scratch.0.join("appdata").join("Claude"),
                "macos" => environment.home.join("Library/Application Support/Claude"),
                _ => environment.home.join(".config").join("Claude"),
            }
            .join("claude_desktop_config.json");
            assert_eq!(
                read(&desktop),
                json!({"mcpServers": {"zword": {"command": command, "args": arguments}}})
            );
            assert_eq!(
                read(&environment.home.join(".cursor").join("mcp.json")),
                json!({"mcpServers": {"zword": {"command": command, "args": arguments}}})
            );
            assert_eq!(
                read(&environment.home.join(".pi").join("agent").join("mcp.json")),
                json!({"mcpServers": {"zword": {"command": command, "args": arguments}}})
            );
            assert!(
                report.contains("claude mcp add --scope user zword --"),
                "{report}"
            );
            assert!(
                report.contains("Pi reads") && report.contains(".pi/mcp.json"),
                "{report}"
            );
            // OpenCode: ~/.config/opencode on every system, one command
            // array, "type": "local", under mcp.servers.
            let mut words = vec![command.clone()];
            words.extend(arguments.as_array().unwrap().iter().cloned());
            assert_eq!(
                read(
                    &environment
                        .home
                        .join(".config")
                        .join("opencode")
                        .join("opencode.json")
                ),
                json!({
                    "$schema": "https://opencode.ai/config.json",
                    "mcp": {"servers": {"zword": {"type": "local", "command": words}}}
                })
            );
            assert!(
                report.contains("OpenCode reads") && report.contains("opencode mcp list"),
                "{report}"
            );
        }
    }

    /// Pi writes to the agent directory from PI_CODING_AGENT_DIR or
    /// ~/.pi/agent, with no "type", and is found by ~/.pi alone.
    #[test]
    fn pi_uses_its_agent_directory() {
        let scratch = Scratch::new("pi");
        let mut environment = environment(&scratch.0, "linux");
        environment.pi_agent_dir = Some(scratch.0.join("elsewhere"));
        let (outcomes, report) = run_quiet(&args(&[]), &environment);
        assert_eq!(outcomes, [(Client::Pi, Outcome::Written)], "{report}");
        let entry = read(&scratch.0.join("elsewhere").join("mcp.json"));
        assert_eq!(
            entry["mcpServers"]["zword"]["command"],
            json!(environment.executable.to_string_lossy())
        );
        assert!(
            entry["mcpServers"]["zword"].get("type").is_none(),
            "Pi infers stdio from command: {entry}"
        );
        assert!(!environment.home.join(".pi").exists());

        let plain = Scratch::new("pi-default");
        let plain_environment = super::tests::environment(&plain.0, "linux");
        fs::create_dir_all(plain.0.join("home").join(".pi")).unwrap();
        let (outcomes, report) = run_quiet(&args(&[]), &plain_environment);
        assert_eq!(outcomes, [(Client::Pi, Outcome::Written)], "{report}");
        assert!(
            plain
                .0
                .join("home")
                .join(".pi")
                .join("agent")
                .join("mcp.json")
                .is_file(),
            "{report}"
        );

        // A leading ~ is the home directory, as Pi reads the variable.
        let tilde = Scratch::new("pi-tilde");
        let mut tilde_environment = super::tests::environment(&tilde.0, "linux");
        tilde_environment.pi_agent_dir = Some(PathBuf::from("~").join("pi-agent"));
        let (outcomes, report) = run_quiet(&args(&[]), &tilde_environment);
        assert_eq!(outcomes, [(Client::Pi, Outcome::Written)], "{report}");
        assert!(
            tilde_environment
                .home
                .join("pi-agent")
                .join("mcp.json")
                .is_file(),
            "{report}"
        );
        assert!(!tilde_environment.current_dir.join("~").exists());
    }

    /// Other servers and settings stay; a second run changes nothing; an
    /// entry that differs is kept without --force and replaced with it,
    /// with the previous file backed up.
    #[test]
    fn existing_entries_are_kept_unless_forced() {
        let scratch = Scratch::new("existing");
        let environment = environment(&scratch.0, "linux");
        let file = environment.home.join(".cursor").join("mcp.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let theirs = json!({
            "theme": "dark",
            "mcpServers": {
                "other": {"command": "/usr/bin/other", "args": []},
                "zword": {"command": "/old/zword-mcp", "args": ["--store", "/old"]},
            },
        });
        fs::write(&file, serde_json::to_vec(&theirs).unwrap()).unwrap();

        // Detected without --client: ~/.cursor exists.
        let (outcomes, report) = run_quiet(&args(&[]), &environment);
        assert_eq!(outcomes, vec![(Client::Cursor, Outcome::Kept)], "{report}");
        assert_eq!(
            read(&file),
            theirs,
            "a kept entry leaves the file as it was"
        );
        assert!(report.contains("--force"), "{report}");

        let mut forced = args(&[Client::Cursor]);
        forced.force = true;
        let (outcomes, report) = run_quiet(&forced, &environment);
        assert_eq!(
            outcomes,
            vec![(Client::Cursor, Outcome::Written)],
            "{report}"
        );
        let now = read(&file);
        assert_eq!(now["theme"], "dark");
        assert_eq!(now["mcpServers"]["other"], theirs["mcpServers"]["other"]);
        assert_eq!(
            now["mcpServers"]["zword"]["command"],
            json!(environment.executable.to_string_lossy())
        );
        let backup = file.with_file_name("mcp.json.zword-backup");
        assert_eq!(read(&backup), theirs);

        let (outcomes, _) = run_quiet(&forced, &environment);
        assert_eq!(outcomes, vec![(Client::Cursor, Outcome::Unchanged)]);
    }

    /// --print writes no file and creates no directory.
    #[test]
    fn print_is_a_dry_run() {
        let scratch = Scratch::new("print");
        let environment = environment(&scratch.0, "windows");
        let mut dry = args(&[
            Client::ClaudeCode,
            Client::ClaudeDesktop,
            Client::Cursor,
            Client::Pi,
            Client::OpenCode,
        ]);
        dry.print = true;
        dry.tools = Some("core".to_owned());
        let (outcomes, report) = run_quiet(&dry, &environment);
        assert!(
            outcomes
                .iter()
                .all(|(_, outcome)| *outcome == Outcome::Written)
        );
        assert!(report.contains("would add entry zword"), "{report}");
        assert!(
            report.contains("would add entry zword under mcp.servers"),
            "{report}"
        );
        assert!(report.contains("(would be created)"), "{report}");
        assert!(report.contains("--tools core"), "{report}");
        assert!(!scratch.0.join("home").exists(), "{report}");
        assert!(!scratch.0.join("appdata").exists());
        assert!(!scratch.0.join("project").join(".mcp.json").exists());
    }

    /// A store location the server would refuse stops setup with the
    /// server's own message before any client file is written; --print
    /// shows it and goes on. Notes of the check are printed, and a trusted
    /// SID given to setup is written into the entry.
    #[test]
    fn a_refused_store_location_is_reported_before_any_client_is_configured() {
        let scratch = Scratch::new("store-check");
        let mut environment = environment(&scratch.0, "windows");
        environment.store_check =
            |store| anyhow::bail!("REFUSED {} icacls /remove", store.display());
        let wanted = args(&[Client::Cursor]);
        let mut report = Vec::new();
        let error = run(&wanted, &environment, &catalog, &mut report).unwrap_err();
        let message = format!("{error:#}");
        let store = scratch.0.join("home").join("zword").join("store");
        assert!(
            message.contains(&format!("REFUSED {} icacls /remove", store.display())),
            "{message}"
        );
        assert!(message.contains("no client was configured"), "{message}");
        assert!(
            !scratch
                .0
                .join("home")
                .join(".cursor")
                .join("mcp.json")
                .exists()
        );

        let mut dry = wanted.clone();
        dry.print = true;
        let (_, report) = run_quiet(&dry, &environment);
        assert!(
            report.contains("would refuse this store location"),
            "{report}"
        );
        assert!(report.contains("icacls /remove"), "{report}");

        environment.store_check = |_| Ok(vec!["entry for S-1-5-21-1-2-3-4 ignored".to_owned()]);
        let mut trusted = wanted.clone();
        trusted.strict_path_trust = true;
        trusted.trust_windows_sid = vec!["S-1-5-21-9-8-7-1001".to_owned()];
        let (outcomes, report) = run_quiet(&trusted, &environment);
        assert_eq!(outcomes, [(Client::Cursor, Outcome::Written)]);
        assert!(
            report.contains("note: entry for S-1-5-21-1-2-3-4 ignored"),
            "{report}"
        );
        let entry = read(&scratch.0.join("home").join(".cursor").join("mcp.json"));
        let arguments = entry["mcpServers"]["zword"]["args"].to_string();
        assert!(
            arguments.contains(r#""--trust-windows-sid","S-1-5-21-9-8-7-1001""#),
            "{arguments}"
        );
        // The entry starts the server in the mode setup checked with.
        assert!(
            arguments.contains(r#""--strict-path-trust""#),
            "{arguments}"
        );
    }

    /// A file that is not JSON, or whose mcpServers is not an object, is
    /// reported and left alone; the other clients are still configured.
    #[test]
    fn malformed_files_are_not_rewritten() {
        let scratch = Scratch::new("malformed");
        let environment = environment(&scratch.0, "linux");
        let cursor = environment.home.join(".cursor").join("mcp.json");
        fs::create_dir_all(cursor.parent().unwrap()).unwrap();
        fs::write(&cursor, b"{ not json").unwrap();
        let desktop = environment
            .home
            .join(".config")
            .join("Claude")
            .join("claude_desktop_config.json");
        fs::create_dir_all(desktop.parent().unwrap()).unwrap();
        fs::write(&desktop, br#"{"mcpServers": []}"#).unwrap();
        let (outcomes, report) = run_quiet(
            &args(&[Client::Cursor, Client::ClaudeDesktop, Client::ClaudeCode]),
            &environment,
        );
        assert!(
            matches!(outcomes[0], (Client::Cursor, Outcome::Failed(_))),
            "{report}"
        );
        assert!(
            matches!(outcomes[1], (Client::ClaudeDesktop, Outcome::Failed(_))),
            "{report}"
        );
        assert_eq!(outcomes[2], (Client::ClaudeCode, Outcome::Written));
        assert_eq!(fs::read(&cursor).unwrap(), b"{ not json");
        assert_eq!(fs::read(&desktop).unwrap(), br#"{"mcpServers": []}"#);
        assert!(report.contains("not valid JSON"), "{report}");
    }

    /// With no client installed and none named, nothing is written and the
    /// entry is printed for manual setup. Relative paths become absolute.
    #[test]
    fn no_client_prints_the_entry() {
        let scratch = Scratch::new("none");
        let environment = environment(&scratch.0, "linux");
        let mut chosen = args(&[]);
        chosen.store = Some(PathBuf::from("rel-store"));
        let (outcomes, report) = run_quiet(&chosen, &environment);
        assert!(outcomes.is_empty());
        assert!(report.contains("No Claude Code"), "{report}");
        assert!(
            report.contains("For OpenCode") && report.contains(r#""type": "local""#),
            "{report}"
        );
        let store = environment.current_dir.join("rel-store");
        assert!(store.is_dir());
        assert!(
            report.contains("rel-store") && store.is_absolute(),
            "{report}"
        );
        assert!(!environment.home.join(".cursor").exists());
    }

    fn opencode_file(environment: &Environment) -> PathBuf {
        environment
            .home
            .join(".config")
            .join("opencode")
            .join("opencode.json")
    }

    fn opencode_entry(environment: &Environment) -> Value {
        let home = environment.home.join("zword");
        json!({
            "type": "local",
            "command": [
                environment.executable.to_string_lossy(),
                "--store",
                home.join("store").to_string_lossy(),
                "--import-root",
                home.join("samples").to_string_lossy(),
                "--tools",
                "compact",
            ],
        })
    }

    /// OpenCode is found by its global configuration directory, under
    /// $XDG_CONFIG_HOME when that is set and not empty, or by
    /// $OPENCODE_CONFIG_DIR, which replaces the directory (relative to the
    /// current directory, as OpenCode reads it).
    #[test]
    fn opencode_uses_its_global_configuration_directory() {
        let scratch = Scratch::new("opencode-dirs");
        let mut environment = environment(&scratch.0, "macos");
        let (outcomes, _) = run_quiet(&args(&[]), &environment);
        assert!(outcomes.is_empty(), "nothing is installed yet");
        fs::create_dir_all(environment.home.join(".config").join("opencode")).unwrap();
        let (outcomes, report) = run_quiet(&args(&[]), &environment);
        assert_eq!(outcomes, [(Client::OpenCode, Outcome::Written)], "{report}");
        assert_eq!(
            read(&opencode_file(&environment))["mcp"]["servers"]["zword"],
            opencode_entry(&environment)
        );

        let xdg = Scratch::new("opencode-xdg");
        let mut xdg_environment = super::tests::environment(&xdg.0, "linux");
        xdg_environment.xdg_config = Some(xdg.0.join("xdg"));
        fs::create_dir_all(xdg.0.join("xdg").join("opencode")).unwrap();
        let (outcomes, report) = run_quiet(&args(&[]), &xdg_environment);
        assert_eq!(outcomes, [(Client::OpenCode, Outcome::Written)], "{report}");
        assert!(
            xdg.0
                .join("xdg")
                .join("opencode")
                .join("opencode.json")
                .is_file()
        );
        // An empty XDG_CONFIG_HOME is unset, as OpenCode reads it.
        let empty = Scratch::new("opencode-xdg-empty");
        let mut empty_environment = super::tests::environment(&empty.0, "linux");
        empty_environment.xdg_config = Some(PathBuf::new());
        let (outcomes, report) = run_quiet(&args(&[Client::OpenCode]), &empty_environment);
        assert_eq!(outcomes, [(Client::OpenCode, Outcome::Written)], "{report}");
        assert!(opencode_file(&empty_environment).is_file(), "{report}");

        environment.opencode_config_dir = Some(PathBuf::from("oc-config"));
        let (outcomes, report) = run_quiet(&args(&[Client::OpenCode]), &environment);
        assert_eq!(outcomes, [(Client::OpenCode, Outcome::Written)], "{report}");
        assert!(
            environment
                .current_dir
                .join("oc-config")
                .join("opencode.json")
                .is_file(),
            "{report}"
        );
    }

    /// An existing opencode.jsonc is edited in place: its comments,
    /// trailing commas, other servers and settings stay byte for byte, and
    /// the previous file is backed up. A second run changes nothing.
    #[test]
    fn opencode_jsonc_keeps_its_comments() {
        let scratch = Scratch::new("opencode-jsonc");
        let environment = environment(&scratch.0, "linux");
        let directory = environment.home.join(".config").join("opencode");
        fs::create_dir_all(&directory).unwrap();
        let file = directory.join("opencode.jsonc");
        let theirs = "{\n  // my model\n  \"model\": \"anthropic/claude\",\n  \"mcp\": {\n    \"servers\": {\n      /* a local helper */\n      \"other\": { \"type\": \"local\", \"command\": [\"/usr/bin/other\"], },\n    },\n  },\n}\n";
        fs::write(&file, theirs).unwrap();
        let (outcomes, report) = run_quiet(&args(&[Client::OpenCode]), &environment);
        assert_eq!(outcomes, [(Client::OpenCode, Outcome::Written)], "{report}");
        assert!(
            report.contains("opencode.jsonc: added entry zword under mcp.servers"),
            "{report}"
        );
        assert!(!directory.join("opencode.json").exists());
        let now = fs::read_to_string(&file).unwrap();
        let entry = opencode_entry(&environment);
        let rendered = jsonc::render(&entry, "      ", "  ");
        assert_eq!(
            now,
            theirs.replace(
                "    },\n  },\n}",
                &format!("      \"zword\": {rendered},\n    }},\n  }},\n}}")
            ),
            "{now}"
        );
        let parsed = jsonc::parse(&now).unwrap().value();
        assert_eq!(parsed["mcp"]["servers"]["zword"], entry);
        assert_eq!(parsed["model"], "anthropic/claude");
        assert_eq!(
            fs::read_to_string(directory.join("opencode.jsonc.zword-backup")).unwrap(),
            theirs
        );
        let (outcomes, _) = run_quiet(&args(&[Client::OpenCode]), &environment);
        assert_eq!(outcomes, [(Client::OpenCode, Outcome::Unchanged)]);
        assert_eq!(fs::read_to_string(&file).unwrap(), now);
    }

    /// opencode.json is preferred to opencode.jsonc when both exist, as
    /// `opencode mcp add` chooses; a file without "mcp" gets one.
    #[test]
    fn opencode_prefers_opencode_json() {
        let scratch = Scratch::new("opencode-both");
        let environment = environment(&scratch.0, "linux");
        let directory = environment.home.join(".config").join("opencode");
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("opencode.json"),
            "{\"theme\": \"tokyonight\"}",
        )
        .unwrap();
        fs::write(directory.join("opencode.jsonc"), "{}").unwrap();
        let (outcomes, report) = run_quiet(&args(&[]), &environment);
        assert_eq!(outcomes, [(Client::OpenCode, Outcome::Written)], "{report}");
        assert_eq!(
            fs::read_to_string(directory.join("opencode.jsonc")).unwrap(),
            "{}"
        );
        let json = read(&directory.join("opencode.json"));
        assert_eq!(json["theme"], "tokyonight");
        assert_eq!(
            json["mcp"]["servers"]["zword"],
            opencode_entry(&environment)
        );
    }

    /// An entry that differs is kept without --force and replaced in place
    /// with it, under mcp.servers or directly under mcp, where OpenCode
    /// before 1.19 kept servers.
    #[test]
    fn opencode_entries_are_kept_unless_forced() {
        for legacy in [false, true] {
            let scratch = Scratch::new(&format!("opencode-existing-{legacy}"));
            let environment = environment(&scratch.0, "linux");
            let file = opencode_file(&environment);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let old = r#"{"type": "local", "command": ["/old/zword-mcp"], "enabled": true}"#;
            let theirs = if legacy {
                format!("{{\n  \"mcp\": {{\n    // old\n    \"zword\": {old}\n  }}\n}}\n")
            } else {
                format!(
                    "{{\n  \"mcp\": {{\n    \"servers\": {{\n      // old\n      \"zword\": {old}\n    }}\n  }}\n}}\n"
                )
            };
            fs::write(&file, &theirs).unwrap();
            let (outcomes, report) = run_quiet(&args(&[Client::OpenCode]), &environment);
            assert_eq!(outcomes, [(Client::OpenCode, Outcome::Kept)], "{report}");
            assert!(report.contains("--force"), "{report}");
            assert_eq!(fs::read_to_string(&file).unwrap(), theirs);

            let mut forced = args(&[Client::OpenCode]);
            forced.force = true;
            let (outcomes, report) = run_quiet(&forced, &environment);
            assert_eq!(outcomes, [(Client::OpenCode, Outcome::Written)], "{report}");
            let place = if legacy {
                "replaced entry zword directly under mcp"
            } else {
                "replaced entry zword under mcp.servers"
            };
            assert!(report.contains(place), "{report}");
            let now = fs::read_to_string(&file).unwrap();
            assert!(now.contains("// old"), "{now}");
            let parsed = jsonc::parse(&now).unwrap().value();
            let entry = opencode_entry(&environment);
            if legacy {
                assert_eq!(parsed, json!({"mcp": {"zword": entry}}));
            } else {
                assert_eq!(parsed, json!({"mcp": {"servers": {"zword": entry}}}));
            }
            assert_eq!(
                fs::read_to_string(file.with_file_name("opencode.json.zword-backup")).unwrap(),
                theirs
            );
            let (outcomes, _) = run_quiet(&forced, &environment);
            assert_eq!(outcomes, [(Client::OpenCode, Outcome::Unchanged)]);
        }
    }

    /// A file OpenCode's parser would read differently, or whose mcp is not
    /// an object, is reported and left as it is, and so is an entry of the
    /// same name in both layouts. --print writes nothing.
    #[test]
    fn opencode_files_that_cannot_be_edited_are_left_alone() {
        for (theirs, message) in [
            ("{ \"mcp\": { ", "not valid JSON or JSONC"),
            ("{\"a\": 1, \"a\": 2}", "appears twice"),
            ("[]", "does not hold a JSON object"),
            ("{\"mcp\": []}", "mcp in"),
            ("{\"mcp\": {\"servers\": 3}}", "mcp.servers in"),
            (
                r#"{"mcp": {"servers": {"type": "local", "command": ["x"]}}}"#,
                "is a server entry",
            ),
            (
                r#"{"mcp": {"zword": {"type": "local", "command": ["a"]}, "servers": {"zword": {"type": "local", "command": ["b"]}}}}"#,
                "both directly under mcp and under mcp.servers",
            ),
        ] {
            let scratch = Scratch::new("opencode-refused");
            let environment = environment(&scratch.0, "linux");
            let file = opencode_file(&environment);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, theirs).unwrap();
            let mut forced = args(&[Client::OpenCode]);
            forced.force = true;
            let (outcomes, report) = run_quiet(&forced, &environment);
            assert!(
                matches!(&outcomes[..], [(Client::OpenCode, Outcome::Failed(_))]),
                "{theirs}: {report}"
            );
            assert!(report.contains(message), "{theirs}: {report}");
            assert!(report.contains("it was not changed"), "{report}");
            assert_eq!(fs::read_to_string(&file).unwrap(), theirs);
            assert!(!file.with_file_name("opencode.json.zword-backup").exists());
        }

        let scratch = Scratch::new("opencode-print");
        let environment = environment(&scratch.0, "linux");
        let file = opencode_file(&environment);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{ // mine\n}\n").unwrap();
        let mut dry = args(&[Client::OpenCode]);
        dry.print = true;
        let (outcomes, report) = run_quiet(&dry, &environment);
        assert_eq!(outcomes, [(Client::OpenCode, Outcome::Written)], "{report}");
        assert!(
            report.contains("would add entry zword under mcp.servers"),
            "{report}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "{ // mine\n}\n");
        assert!(!file.with_file_name("opencode.json.zword-backup").exists());
    }
}
