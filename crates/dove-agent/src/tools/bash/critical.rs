//! Commands destructive enough to ask the user even in yolo mode.
//!
//! The command is parsed with the tree-sitter bash grammar and only real
//! commands, redirections and pipelines are checked, so text inside quotes
//! (`echo "rm -rf /"`, `git commit -m 'shutdown the queue'`) never matches.
//! PowerShell and cmd lines parse well enough as bash for the commands that
//! matter here, and `bash -c`, `cmd /c` and `powershell -Command` arguments
//! are checked as commands of their own.
//!
//! Every match is filed under the [`Risk`] it carries: what the user stands
//! to lose. The approval prompt shows one sentence naming what the command
//! would hit and that risk.

use std::{fmt::Display, path::Path};

use tree_sitter::{Node, Parser, Tree};

use crate::tools::util;

/// How deep `bash -c "cmd /c ..."` nesting is followed.
const MAX_DEPTH: usize = 4;

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "mksh", "fish"];
const EVALUATORS: &[&str] = &["iex", "invoke-expression"];
const DOWNLOADERS: &[&str] = &["curl", "wget", "fetch", "iwr", "irm", "invoke-webrequest", "invoke-restmethod"];
/// Prefixes that run the command after them; agents' permission rules
/// ([`crate::permissions`]) look past the same ones.
const WRAPPERS: &[&str] =
    &["sudo", "doas", "env", "nohup", "time", "nice", "ionice", "exec", "command", "builtin", "stdbuf", "timeout", "xargs"];
/// Commands that write every file argument (`tee`, PowerShell's content
/// cmdlets).
const FILE_WRITERS: &[&str] = &["tee", "set-content", "add-content", "out-file"];
/// Commands that write their last argument (copy and move, in Unix, cmd and
/// PowerShell spelling).
const FILE_COPIERS: &[&str] = &["cp", "mv", "install", "copy", "move", "xcopy", "copy-item", "move-item"];

/// What a critical command puts at stake. Every detection maps to one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Risk {
    /// Files, disks or backups destroyed for good.
    DataLoss,
    /// Boot, registry or system files changed so the machine may not start
    /// or run right.
    BrokenSystem,
    /// Accounts, passwords, sudo rules, SSH keys, permissions, remote shells.
    Access,
    /// Code from the internet run sight unseen.
    UntrustedCode,
    /// Shutdown, killing every process, exhausting the process table.
    Outage,
}

impl Risk {
    fn phrase(self) -> &'static str {
        match self {
            Risk::DataLoss => "data loss that can't be undone",
            Risk::BrokenSystem => "can leave the computer unable to start or work properly",
            Risk::Access => "affects who can log in and what they can reach",
            Risk::UntrustedCode => "runs code nobody has reviewed",
            Risk::Outage => "interrupts everything running on this computer",
        }
    }
}

/// The folders a command is judged against: the session's project folder
/// and the folder the command runs in (its `cwd` or leading `cd`, else the
/// project folder). Relative targets resolve against `run`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Dirs<'a> {
    pub project: &'a Path,
    pub run: &'a Path,
}

/// Why `command` needs the user's yes even in yolo mode
/// (`ToolTier::override_reason`), or `None` for an ordinary command.
/// Without `dirs`, paths are judged by their spelling alone.
pub(crate) fn reason(command: &str, dirs: Option<Dirs>) -> Option<String> {
    scan(command, 0, dirs)
}

/// The prompt sentence: what the command does to what, then the risk.
fn asks(risk: Risk, what: impl Display) -> String {
    format!("Asks first: {what} — {}", risk.phrase())
}

fn downloaded_code(from: &str) -> String {
    asks(Risk::UntrustedCode, format!("runs a script fetched from {from} without saving it first"))
}

fn power(name: &str) -> String {
    asks(Risk::Outage, format!("{name} shuts down or restarts the computer"))
}

fn shadow_copies() -> String {
    asks(Risk::DataLoss, "deletes Windows shadow copies (restore points and earlier file versions)")
}

/// `verb` (`writes to`, `removes`) on a protected file, when `path` is one.
fn protected_reason(verb: &str, path: &str) -> Option<String> {
    let (risk, noun) = protected_file(path)?;
    Some(asks(risk, format!("{verb} {} ({noun})", shown(path))))
}

fn scan(source: &str, depth: usize, dirs: Option<Dirs>) -> Option<String> {
    if depth > MAX_DEPTH || source.trim().is_empty() {
        return None;
    }
    let tree = parse(source)?;
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        let found = match node.kind() {
            "command" => Cmd::of(node, source).and_then(|cmd| cmd.reason(source, depth, dirs)),
            "file_redirect" => redirect_reason(node, source),
            "pipeline" => pipes_download_into_shell(node, source).map(|from| downloaded_code(&from)),
            "function_definition" => fork_bomb(node, source).map(|name| {
                asks(Risk::Outage, format!("defines `{name}`, a function that keeps launching copies of itself (a fork bomb)"))
            }),
            _ => None,
        };
        if found.is_some() {
            return found;
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
    }
    None
}

fn parse(source: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_bash::LANGUAGE.into()).ok()?;
    parser.parse(source, None)
}

/// The shell value of a word: quotes removed, escapes and expansions left
/// as written.
fn value(node: Node, source: &str) -> String {
    let text = node.utf8_text(source.as_bytes()).unwrap_or_default();
    let inner = |open: &str, close: &str| text.strip_prefix(open).and_then(|rest| rest.strip_suffix(close)).unwrap_or(text).to_owned();
    match node.kind() {
        "command_name" => node.named_child(0).map_or_else(|| text.to_owned(), |word| value(word, source)),
        "raw_string" => inner("'", "'"),
        "string" => inner("\"", "\""),
        "ansi_c_string" => inner("$'", "'"),
        "concatenation" => {
            let mut cursor = node.walk();
            node.children(&mut cursor).map(|part| value(part, source)).collect()
        }
        _ => text.to_owned(),
    }
}

/// A program name as compared: lowercase, without directory or `.exe`.
fn program(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).to_ascii_lowercase();
    base.strip_suffix(".exe").map(str::to_owned).unwrap_or(base)
}

/// A command with its wrappers (`sudo`, `env X=1`, `nohup`...) removed.
struct Cmd<'t> {
    name: String,
    args: Vec<(String, Node<'t>)>,
    sudo: bool,
}

impl<'t> Cmd<'t> {
    fn of(node: Node<'t>, source: &str) -> Option<Self> {
        let name = node.child_by_field_name("name")?;
        let mut words = vec![(value(name, source), name)];
        let mut cursor = node.walk();
        words.extend(node.children_by_field_name("argument", &mut cursor).map(|arg| (value(arg, source), arg)));
        let values: Vec<&str> = words.iter().map(|(word, _)| word.as_str()).collect();
        let start = command_start(&values);
        let sudo = values[..start].iter().any(|word| matches!(program(word).as_str(), "sudo" | "doas"));
        let mut words = words.split_off(start);
        if words.is_empty() {
            return None;
        }
        let name = program(&words.remove(0).0);
        Some(Cmd { name, args: words, sudo })
    }

    fn values(&self) -> impl Iterator<Item = &str> {
        self.args.iter().map(|(value, _)| value.as_str())
    }

    fn lower(&self) -> Vec<String> {
        self.values().map(str::to_ascii_lowercase).collect()
    }

    fn reason(&self, source: &str, depth: usize, dirs: Option<Dirs>) -> Option<String> {
        let args: Vec<&str> = self.values().collect();
        let lower = self.lower();
        let has = |word: &str| lower.iter().any(|arg| arg == word);
        // The last operand: what a formatter or copier works on.
        let operand = args.iter().rev().copied().find(|arg| !arg.starts_with('-'));
        let name = self.name.as_str();
        match name {
            "rm" | "remove-item" | "ri" | "del" | "erase" | "rd" | "rmdir" => self.removal(dirs),
            "chmod" | "chown" | "chgrp" => {
                let recursive = args.iter().any(|arg| *arg == "--recursive" || is_short_cluster(arg) && arg.contains('R'));
                if !recursive {
                    return None;
                }
                let what = if name == "chmod" { "the permissions" } else { "the owner" };
                args.iter().filter(|arg| !arg.starts_with('-')).find_map(|arg| {
                    destructive_place(arg, dirs)
                        .map(|hit| asks(Risk::Access, format!("changes {what} of {} recursively ({})", shown(arg), hit.phrase())))
                })
            }
            "dd" => args
                .iter()
                .find_map(|arg| arg.get(..3).filter(|key| key.eq_ignore_ascii_case("of=")).map(|_| &arg[3..]))
                .filter(|target| overwrites_device(target))
                .map(|target| asks(Risk::DataLoss, format!("dd writes raw data straight onto {target}, overwriting what is stored there"))),
            name if name.starts_with("mkfs") || name == "mke2fs" => {
                let target = operand.unwrap_or("a disk");
                Some(asks(Risk::DataLoss, format!("{name} formats {target}, erasing what is on it")))
            }
            "wipefs" => Some(asks(Risk::DataLoss, format!("wipefs erases the filesystem signatures on {}", operand.unwrap_or("a disk")))),
            "cryptsetup" => Some(asks(Risk::DataLoss, format!("cryptsetup can encrypt or erase {}", operand.unwrap_or("a disk")))),
            "diskpart" => Some(asks(Risk::DataLoss, "diskpart can erase or repartition any disk")),
            "bcdedit" => Some(asks(Risk::BrokenSystem, "bcdedit changes how Windows starts")),
            "shred" => args
                .iter()
                .find(|arg| overwrites_device(arg))
                .map(|device| asks(Risk::DataLoss, format!("shred overwrites {device}, destroying its data"))),
            name if FILE_WRITERS.contains(&name) => {
                args.iter().filter(|arg| !arg.starts_with('-')).find_map(|arg| protected_reason("writes to", arg))
            }
            name if FILE_COPIERS.contains(&name) => operand.and_then(|target| protected_reason("writes to", target)),
            "kill" => kills_init(&lower).then(|| asks(Risk::Outage, "kill -9 aimed at PID 1 or -1 stops init or every process")),
            "shutdown" | "poweroff" | "reboot" | "halt" | "stop-computer" | "restart-computer" => Some(power(name)),
            "init" | "telinit" => (has("0") || has("6")).then(|| power(name)),
            "systemctl" => ["poweroff", "reboot", "halt", "kexec"].iter().any(|op| has(op)).then(|| power(name)),
            "nc" | "ncat" | "netcat" => lower
                .iter()
                .any(|arg| {
                    matches!(arg.as_str(), "--exec" | "--sh-exec" | "--lua-exec")
                        || is_short_cluster(arg) && (arg.contains('e') || arg.contains('c'))
                })
                .then(|| asks(Risk::Access, format!("{name} with an exec option gives whoever connects a shell on this machine"))),
            "format" => lower
                .iter()
                .find(|arg| is_drive_path(arg) && arg.len() == 2)
                .map(|drive| asks(Risk::DataLoss, format!("format erases the whole {} drive", drive.to_ascii_uppercase()))),
            "clear-disk" | "format-volume" | "initialize-disk" | "remove-partition" => {
                Some(asks(Risk::DataLoss, format!("{name} erases or repartitions a disk")))
            }
            "vssadmin" => (has("delete") && has("shadows")).then(shadow_copies),
            "wmic" => (has("shadowcopy") && has("delete")).then(shadow_copies),
            "cipher" => lower
                .iter()
                .any(|arg| arg.starts_with("/w"))
                .then(|| asks(Risk::DataLoss, "cipher /w overwrites the free space on a drive, so deleted files can never be recovered")),
            "reg" => {
                let machine_wide = lower.first().is_some_and(|op| op == "delete")
                    && lower.get(1).is_some_and(|key| key.starts_with("hklm") || key.starts_with("hkey_local_machine"));
                machine_wide.then(|| {
                    let key = args.get(1).copied().unwrap_or_default();
                    asks(Risk::BrokenSystem, format!("deletes the machine-wide registry key {key}"))
                })
            }
            "source" | "." => self.runs_download(source, "process_substitution").map(|from| downloaded_code(&from)),
            "eval" => self.runs_download(source, "command_substitution").map(|from| downloaded_code(&from)),
            name if EVALUATORS.contains(&name) => lower
                .iter()
                .any(|arg| arg.contains("downloadstring") || DOWNLOADERS.iter().any(|tool| arg.contains(tool)))
                .then(|| downloaded_code(&url_in(self.values()))),
            name if SHELLS.contains(&name) => {
                if let Some(from) =
                    self.runs_download(source, "process_substitution").or_else(|| self.runs_download(source, "command_substitution"))
                {
                    return Some(downloaded_code(&from));
                }
                shell_script(name, &args).and_then(|script| scan(&script, depth + 1, dirs))
            }
            "cmd" | "powershell" | "pwsh" => shell_script(name, &args).and_then(|script| scan(&script, depth + 1, dirs)),
            _ => None,
        }
    }

    /// Any removal of a protected file; `rm` with `-r` or `-f` of anything
    /// at the filesystem root (or any `sudo rm`); recursive removal
    /// (`rd /s`, `Remove-Item -Recurse`) of a drive root or a user profile.
    fn removal(&self, dirs: Option<Dirs>) -> Option<String> {
        if self.name == "rm" && self.sudo {
            return Some(asks(Risk::DataLoss, "sudo rm deletes with full system rights, past every permission check"));
        }
        let (mut recursive, mut forced) = (false, false);
        let mut targets = Vec::new();
        let mut options = true;
        let cmd_style = matches!(self.name.as_str(), "del" | "erase" | "rd" | "rmdir");
        for arg in self.values() {
            let lower = arg.to_ascii_lowercase();
            if options && lower == "--" {
                options = false;
            } else if options && lower == "--no-preserve-root" {
                return Some(asks(Risk::DataLoss, "rm --no-preserve-root turns off rm's guard against deleting the whole filesystem"));
            } else if options && lower.starts_with("--") {
                recursive |= lower == "--recursive";
                forced |= lower == "--force";
            } else if options && cmd_style && lower.len() == 2 && lower.starts_with('/') && lower != "/" {
                recursive |= lower == "/s";
            } else if options && lower.len() > 1 && lower.starts_with('-') {
                let flag = &lower[1..];
                if flag.len() >= 3 && "recurse".starts_with(flag) {
                    recursive = true;
                } else if flag.len() >= 2 && "force".starts_with(flag) {
                    forced = true;
                } else if is_short_cluster(&lower) && !is_powershell_parameter(flag) {
                    recursive |= flag.contains('r');
                    forced |= flag.contains('f');
                }
            } else {
                targets.push(arg);
            }
        }
        if let Some(found) = targets.iter().find_map(|target| protected_reason("removes", target)) {
            return Some(found);
        }
        let armed = if self.name == "rm" { recursive || forced } else { recursive };
        if !armed {
            return None;
        }
        targets.iter().find_map(|target| {
            destructive_place(target, dirs).map(|hit| asks(Risk::DataLoss, format!("removes {} ({})", shown(target), hit.phrase())))
        })
    }

    /// Where an argument holding a `kind` node (process or command
    /// substitution) that runs a downloader fetches from.
    fn runs_download(&self, source: &str, kind: &str) -> Option<String> {
        self.args.iter().find_map(|(_, node)| {
            descendants(*node)
                .filter(|inner| inner.kind() == kind)
                .find_map(|inner| descendants(inner).find_map(|cmd| download_source(cmd, source)))
        })
    }
}

/// A path argument as the prompt shows it: as written, without quotes.
fn shown(path: &str) -> &str {
    path.trim().trim_matches(['"', '\''])
}

/// Options and assignments a wrapper takes before the command
/// (`env -i X=1`, `nice -n 10`, `timeout 5s`).
fn is_wrapper_option(word: &str) -> bool {
    word.starts_with('-') || word.contains('=') || word.trim_end_matches(['s', 'm', 'h', 'd']).parse::<f64>().is_ok()
}

/// Where the command of `words` starts: past leading assignments (`X=1`)
/// and wrappers with their options and values (`sudo -u bob`, `env X=1`,
/// `timeout 5s`, `nice -n 10`).
pub(crate) fn command_start(words: &[&str]) -> usize {
    let mut at = 0;
    let mut wrapper: Option<String> = None;
    while let Some(word) = words.get(at) {
        let name = program(word);
        if WRAPPERS.contains(&name.as_str()) {
            wrapper = Some(name);
        } else if let Some(wrapper) = &wrapper
            && is_wrapper_option(word)
        {
            if wrapper_value_options(wrapper).contains(word) {
                at += 1;
            }
        } else if !(word.contains('=') && !word.starts_with(['-', '='])) {
            break;
        }
        at += 1;
    }
    at
}

/// A wrapper's options that take the next word as their value.
fn wrapper_value_options(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "sudo" => &[
            "-u",
            "-g",
            "-h",
            "-p",
            "-C",
            "-D",
            "-r",
            "-t",
            "-U",
            "-T",
            "--user",
            "--group",
            "--host",
            "--prompt",
            "--chdir",
            "--role",
            "--type",
            "--other-user",
        ],
        "doas" => &["-u", "-C"],
        "env" => &["-u", "-C", "--unset", "--chdir"],
        "nice" => &["-n", "--adjustment"],
        "ionice" => &["-c", "-n", "-p", "-P", "-u", "--class", "--classdata", "--pid", "--pgid", "--uid"],
        "timeout" => &["-s", "-k", "--signal", "--kill-after"],
        "stdbuf" => &["-i", "-o", "-e", "--input", "--output", "--error"],
        "xargs" => &[
            "-I",
            "-n",
            "-P",
            "-L",
            "-s",
            "-d",
            "-E",
            "-a",
            "--max-args",
            "--max-procs",
            "--max-lines",
            "--max-chars",
            "--delimiter",
            "--eof",
            "--arg-file",
        ],
        _ => &[],
    }
}

/// The script a shell runs from its arguments: `bash -c '…'`, `cmd /c …`,
/// `powershell -Command …`. `name` as [`program`] spells it.
pub(crate) fn shell_script(name: &str, args: &[&str]) -> Option<String> {
    match name {
        name if SHELLS.contains(&name) => script_after(args, |arg| arg == "-c" || is_short_cluster(arg) && arg.ends_with('c')),
        "cmd" => script_after(args, |arg| matches!(arg.to_ascii_lowercase().as_str(), "/c" | "/k" | "/r")),
        "powershell" | "pwsh" => script_after(args, |arg| {
            let arg = arg.to_ascii_lowercase();
            arg == "-c" || arg.len() >= 4 && "-command".starts_with(&arg)
        }),
        _ => None,
    }
}

/// `-abc`: single-letter flags run together.
fn is_short_cluster(arg: &str) -> bool {
    arg.strip_prefix('-')
        .is_some_and(|flags| !flags.is_empty() && !flags.starts_with('-') && flags.bytes().all(|b| b.is_ascii_alphabetic()))
}

/// Remove-Item parameters whose letters would read as `-r`/`-f` flags.
fn is_powershell_parameter(flag: &str) -> bool {
    flag.len() > 2
        && ["path", "literalpath", "filter", "include", "exclude", "confirm", "whatif", "verbose", "erroraction", "credential", "stream"]
            .iter()
            .any(|name| name.starts_with(flag))
}

/// The script argument after the first option `is_flag` accepts.
fn script_after(args: &[&str], is_flag: impl Fn(&str) -> bool) -> Option<String> {
    let at = args.iter().position(|arg| is_flag(arg))?;
    let rest = &args[at + 1..];
    (!rest.is_empty()).then(|| rest.join(" "))
}

/// `kill -9 1` / `kill -KILL -1`: init, or every process.
fn kills_init(args: &[String]) -> bool {
    let mut kill_signal = false;
    for (index, arg) in args.iter().enumerate() {
        let next = args.get(index + 1).map(String::as_str);
        kill_signal |= matches!(arg.as_str(), "-9" | "-kill" | "-sigkill")
            || matches!(arg.as_str(), "-s" | "-n" | "--signal") && matches!(next, Some("9" | "kill" | "sigkill"));
    }
    kill_signal && (args.iter().any(|arg| arg == "1") || args.iter().skip(1).any(|arg| arg == "-1"))
}

fn descendants(node: Node) -> impl Iterator<Item = Node> {
    let mut stack = vec![node];
    std::iter::from_fn(move || {
        let next = stack.pop()?;
        let mut cursor = next.walk();
        stack.extend(next.children(&mut cursor));
        Some(next)
    })
}

/// The first URL among `words` (cut at a quote, bracket or blank), or
/// "the internet" when the download names none plainly.
fn url_in<'a>(words: impl IntoIterator<Item = &'a str>) -> String {
    words
        .into_iter()
        .find_map(|word| {
            let at = word.find("https://").or_else(|| word.find("http://"))?;
            word[at..].split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '(' | ')')).next().map(str::to_owned)
        })
        .unwrap_or_else(|| "the internet".to_owned())
}

/// Where a `command` node that runs a downloader fetches from.
fn download_source(node: Node, source: &str) -> Option<String> {
    if node.kind() != "command" {
        return None;
    }
    let cmd = Cmd::of(node, source)?;
    DOWNLOADERS.contains(&cmd.name.as_str()).then(|| url_in(cmd.values()))
}

/// `curl ... | sh`, `iwr ... | iex`: where the piped script comes from.
fn pipes_download_into_shell(node: Node, source: &str) -> Option<String> {
    let mut cursor = node.walk();
    let mut downloaded: Option<String> = None;
    for stage in node.named_children(&mut cursor) {
        let command = match stage.kind() {
            "redirected_statement" => stage.child_by_field_name("body"),
            _ => Some(stage),
        };
        let Some(cmd) = command.filter(|command| command.kind() == "command").and_then(|command| Cmd::of(command, source)) else {
            continue;
        };
        let name = cmd.name.as_str();
        if downloaded.is_some() && (SHELLS.contains(&name) || EVALUATORS.contains(&name)) {
            return downloaded;
        }
        if DOWNLOADERS.contains(&name) {
            downloaded = Some(url_in(cmd.values()));
        }
    }
    None
}

/// `> /dev/sda`, `> \\.\PhysicalDrive0`, `>> /etc/passwd`.
fn redirect_reason(node: Node, source: &str) -> Option<String> {
    let destination = node.child_by_field_name("destination")?;
    let operator = &source[node.start_byte()..destination.start_byte()];
    if !operator.contains('>') {
        return None;
    }
    let target = value(destination, source);
    if let Some(found) = protected_reason("writes to", &target) {
        return Some(found);
    }
    (device(&target) == Some(Device::Disk))
        .then(|| asks(Risk::DataLoss, format!("writes straight onto {}, overwriting what is stored there", shown(&target))))
}

/// The name of a function that pipes into itself: `:(){ :|:& };:`.
fn fork_bomb(node: Node, source: &str) -> Option<String> {
    let name = value(node.child_by_field_name("name")?, source);
    let body = node.child_by_field_name("body")?;
    descendants(body)
        .any(|inner| {
            inner.kind() == "pipeline" && {
                let mut cursor = inner.walk();
                inner
                    .named_children(&mut cursor)
                    .any(|stage| stage.kind() == "command" && Cmd::of(stage, source).is_some_and(|cmd| cmd.name == name))
            }
        })
        .then_some(name)
}

/// What a write to a path reaches when the path names a device rather than
/// a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Device {
    /// Nothing is stored: the bit bucket, the console, a port.
    Harmless,
    /// A disk, partition or volume, below its filesystem.
    Disk,
    /// Another Unix device node (`/dev/ttyS0`, `/dev/mem`...).
    UnixNode,
    /// Another Windows device-namespace path (a named pipe, a COM port).
    WindowsNamespace,
}

/// Unix device nodes a write cannot hurt: the bit bucket (`null`), the
/// endless sources (`zero`, `full`, `random`, `urandom`; writing them is
/// ignored or feeds entropy), the terminal and the process's own streams.
/// `/dev/fd/N` is the process's own descriptor too, handled apart.
const UNIX_HARMLESS: &[&str] = &["null", "zero", "full", "random", "urandom", "tty", "stdin", "stdout", "stderr"];
/// Unix disk nodes, by name prefix: SCSI, SATA and USB disks (`sd`), old
/// IDE (`hd`), virtio (`vd`) and Xen (`xvd`) virtual disks, NVMe (`nvme`),
/// SD cards and eMMC (`mmcblk`), raw flash (`mtd`), software RAID (`md`),
/// device-mapper volumes such as LVM and LUKS (`dm-`, `mapper/`), loop
/// devices backing disk images (`loop`), and macOS disks (`disk`, `rdisk`).
const UNIX_DISKS: &[&str] = &["sd", "hd", "vd", "xvd", "nvme", "mmcblk", "mtd", "md", "dm-", "mapper/", "loop", "disk", "rdisk"];

/// What `path` reaches as a device, `None` for an ordinary file.
fn device(path: &str) -> Option<Device> {
    let text = shown(path).replace('\\', "/").to_ascii_lowercase();
    if let Some(name) = text.strip_prefix("/dev/") {
        let own_stream = name.strip_prefix("fd/").is_some_and(|fd| fd.bytes().all(|b| b.is_ascii_digit()));
        return Some(if UNIX_HARMLESS.contains(&name) || own_stream {
            Device::Harmless
        } else if UNIX_DISKS.iter().any(|disk| name.starts_with(disk)) {
            Device::Disk
        } else {
            Device::UnixNode
        });
    }
    if let Some(name) = text.strip_prefix("//./").or_else(|| text.strip_prefix("//?/")) {
        return Some(if is_reserved_name(name) {
            Device::Harmless
        } else if is_raw_disk(name.trim_end_matches('/')) {
            Device::Disk
        } else {
            Device::WindowsNamespace
        });
    }
    is_reserved_name(&text).then_some(Device::Harmless)
}

/// Whether writing raw bytes to `path` destroys stored data: a disk, or
/// any Unix device node not known to be harmless (`dd`, `shred` targets).
fn overwrites_device(path: &str) -> bool {
    matches!(device(path), Some(Device::Disk | Device::UnixNode))
}

/// Names Windows maps to a device in every folder: `NUL` (the bit bucket),
/// `CON` (the console), `PRN`, `AUX`, `COM1`-`COM9` and `LPT1`-`LPT9`
/// (printer and serial ports). Writing sends bytes nowhere, to the screen,
/// or out a port; none of them stores anything, so all are harmless here.
fn is_reserved_name(name: &str) -> bool {
    let name = name.trim_end_matches(':');
    let port = |prefix: &str| name.strip_prefix(prefix).is_some_and(|n| n.len() == 1 && matches!(n.as_bytes()[0], b'1'..=b'9'));
    matches!(name, "nul" | "con" | "prn" | "aux") || port("com") || port("lpt")
}

/// A Windows device-namespace name (after `\\.\` or `\\?\`, lowercase,
/// slashes) that opens a disk or volume itself rather than a file on it:
/// `PhysicalDriveN`, `HarddiskNPartitionM` and `HarddiskVolumeN`, a bare
/// drive letter (`\\.\C:` is the raw volume; `\\?\C:\x` is a file),
/// `Volume{GUID}` without a path after it, and `GLOBALROOT\Device\X` or
/// `GLOBALROOT\Device\HarddiskN\PartitionM` (the kernel's device objects).
fn is_raw_disk(name: &str) -> bool {
    if name.starts_with("physicaldrive") || name.starts_with("harddisk") {
        return !name.contains('/');
    }
    if is_drive_path(name) {
        return name.len() == 2;
    }
    if name.starts_with("volume{") {
        return name.find('}').is_some_and(|end| end + 1 == name.len());
    }
    name.strip_prefix("globalroot/device/").is_some_and(|rest| !rest.is_empty() && rest.split('/').count() <= 2)
}

/// What a file the system depends on is, and what is at risk when it is
/// overwritten or removed; `None` for other files.
///
/// Unix: the account, group and password databases and sudo rules
/// (`/etc/passwd`, `group`, `shadow`, `gshadow`, `sudoers`, `sudoers.d/`)
/// and SSH `authorized_keys` decide who gets in; `/etc/hosts` steers name
/// resolution, `/etc/fstab` the disks mounted at boot, and `/boot` (and an
/// EFI system partition at `/efi`) holds the kernel and boot loader.
/// Windows: the registry hives under `System32\config` (`SAM` and
/// `SECURITY` hold accounts and password hashes; `SYSTEM`, `SOFTWARE` and
/// `DEFAULT` the machine's configuration), `drivers\etc\hosts`, the boot
/// manager (`\bootmgr`), boot configuration (`\Boot\BCD`), the EFI system
/// partition (`\EFI\`) and a user's own hive, `NTUSER.DAT`.
fn protected_file(path: &str) -> Option<(Risk, &'static str)> {
    let text = shown(path).replace('\\', "/").to_ascii_lowercase();
    if text.ends_with("/.ssh/authorized_keys") || text.ends_with("/.ssh/authorized_keys2") || text.ends_with("/.ssh/config") {
        return Some((Risk::Access, "the SSH keys or configuration"));
    }
    if text.ends_with("/.bashrc")
        || text.ends_with("/.zshrc")
        || text.ends_with("/.bash_profile")
        || text.ends_with("/.zprofile")
        || text.ends_with("/.profile")
        || text.ends_with("/.gitconfig")
    {
        return Some((Risk::Access, "your shell or git startup configuration"));
    }
    if text.ends_with("/.dove/permissions.json")
        || text.ends_with("/projects-trusted.json")
        || text.ends_with("/mcp-trust.json")
        || text.ends_with("/auth.key")
        || text.ends_with("/auth.db")
    {
        return Some((Risk::Access, "dove's permission or credential files"));
    }
    if text == "ntuser.dat" || text.ends_with("/ntuser.dat") {
        return Some((Risk::BrokenSystem, "a user's registry hive"));
    }
    let path = system_path(&text)?;
    let found = match path.as_str() {
        "/etc/passwd" => (Risk::Access, "the list of user accounts"),
        "/etc/group" => (Risk::Access, "the list of groups"),
        "/etc/shadow" | "/etc/gshadow" => (Risk::Access, "the password hashes"),
        "/etc/sudoers" => (Risk::Access, "the sudo rules"),
        path if path.starts_with("/etc/sudoers.d/") => (Risk::Access, "the sudo rules"),
        "/windows/system32/config/sam" | "/windows/system32/config/security" => {
            (Risk::Access, "the registry hive with accounts and passwords")
        }
        "/windows/system32/config/system" | "/windows/system32/config/software" | "/windows/system32/config/default" => {
            (Risk::BrokenSystem, "a core registry hive")
        }
        "/etc/hosts" | "/windows/system32/drivers/etc/hosts" => (Risk::BrokenSystem, "the hosts file"),
        "/etc/fstab" => (Risk::BrokenSystem, "the list of disks mounted at startup"),
        "/bootmgr" => (Risk::BrokenSystem, "the Windows boot manager"),
        path if path == "/boot" || path.starts_with("/boot/") || path == "/efi" || path.starts_with("/efi/") => {
            (Risk::BrokenSystem, "the boot files")
        }
        _ => return None,
    };
    Some(found)
}

/// `text` (lowercase, slash-separated) as an absolute path without its
/// drive, `..` folded: `c:/x` and MSYS `/c/x` become `/x`, a
/// `%SystemRoot%`/`$env:windir` prefix becomes `/windows`.
fn system_path(text: &str) -> Option<String> {
    let mut owned = None;
    for var in ["%systemroot%", "$env:systemroot", "%windir%", "$env:windir"] {
        if let Some(rest) = text.strip_prefix(var) {
            owned = Some(format!("/windows{rest}"));
        }
    }
    for var in ["%systemdrive%", "$env:systemdrive"] {
        if let Some(rest) = text.strip_prefix(var) {
            owned = Some(format!("/{rest}"));
        }
    }
    let text = owned.as_deref().unwrap_or(text);
    let (rest, _) = absolute_rest(text)?;
    Some(format!("/{}", normal_parts(rest)?.join("/")))
}

/// `C:`, `C:/...`, `c:\...`.
fn is_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && (bytes.len() == 2 || matches!(bytes[2], b'/' | b'\\'))
}

/// Folders whose loss is a disaster, at any depth up to two below them.
const SYSTEM_DIRS: [&str; 22] = [
    "bin",
    "boot",
    "dev",
    "etc",
    "lib",
    "lib32",
    "lib64",
    "opt",
    "proc",
    "root",
    "sbin",
    "srv",
    "sys",
    "usr",
    "var",
    "system",
    "library",
    "applications",
    "private",
    "windows",
    "program files",
    "program files (x86)",
];

/// The kind of folder a recursive command would wipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    FsRoot,
    DriveRoot,
    TopLevel,
    /// `yours`: the user's own home, rather than any folder under `/home`
    /// or `/Users`.
    Home {
        yours: bool,
    },
    InHome {
        yours: bool,
    },
    System,
    Project,
    ProjectParent,
    RunDir,
    RunDirParent,
}

impl Place {
    fn noun(self) -> &'static str {
        match self {
            Place::FsRoot => "the root of the filesystem",
            Place::DriveRoot => "the root of a drive",
            Place::TopLevel => "a top-level folder of the disk",
            Place::Home { yours: true } => "your home folder",
            Place::Home { yours: false } => "a user's home folder",
            Place::InHome { yours: true } => "a top-level folder of your home folder",
            Place::InHome { yours: false } => "a top-level folder of a user's home folder",
            Place::System => "a system folder",
            Place::Project => "the project folder",
            Place::ProjectParent => "a parent of the project folder",
            Place::RunDir => "the folder the command runs in",
            Place::RunDirParent => "a parent of the folder the command runs in",
        }
    }
}

/// What a target path hits, for the prompt.
#[derive(Debug)]
struct Hit {
    place: Place,
    /// The path ended in a glob: what goes is the folder's content.
    contents: bool,
    /// The absolute folder, when the path was written relatively.
    resolved: Option<String>,
}

impl Hit {
    fn phrase(&self) -> String {
        let noun = self.place.noun();
        let what = if self.contents { format!("everything in {noun}") } else { noun.to_owned() };
        match &self.resolved {
            Some(path) => format!("{what}: {path}"),
            None => what,
        }
    }
}

/// What removing `path` recursively would wipe, when that is something no
/// command should take out unasked: a drive or filesystem root, a top-level
/// folder, a home folder or one of its top-level folders, a system folder
/// (or a folder directly in one), the project folder, the folder the
/// command runs in, or a parent of either (`.`, `..`, `*`, or an absolute
/// spelling), in Unix, MSYS, Windows, cmd or PowerShell spelling, with or
/// without a trailing glob. Anything else (a temp directory, a build
/// output, a worktree) follows the session's approval mode.
fn destructive_place(path: &str, dirs: Option<Dirs>) -> Option<Hit> {
    let written = shown(path);
    let contents = written.ends_with('*');
    let spelled = spelled_place(written);
    // A root or a home folder is the most telling name for the target.
    if let Some(place @ (Place::FsRoot | Place::DriveRoot | Place::Home { .. })) = spelled {
        return Some(Hit { place, contents, resolved: None });
    }
    if let Some((place, resolved)) = dirs.and_then(|dirs| folder_place(written, dirs)) {
        return Some(Hit { place, contents, resolved });
    }
    spelled.map(|place| Hit { place, contents, resolved: None })
}

/// [`destructive_place`] by spelling alone.
fn spelled_place(path: &str) -> Option<Place> {
    let mut text = path.replace('\\', "/").to_ascii_lowercase();
    for glob in ["/*.*", "/*", "*.*"] {
        if let Some(stripped) = text.strip_suffix(glob) {
            text = if stripped.is_empty() && glob != "*.*" { "/".to_owned() } else { stripped.to_owned() };
            break;
        }
    }
    if text == "*" {
        return Some(Place::RunDir);
    }
    let absolute = text.starts_with('/');
    let text = match text.trim_end_matches('/') {
        "" if absolute => "/".to_owned(),
        trimmed => trimmed.to_owned(),
    };
    // The working directory or one of its parents (`/` and `/..` are roots,
    // handled with the other absolute paths below).
    if !absolute && text.split('/').all(|part| part == "." || part == ".." || part.is_empty()) {
        return Some(if text.split('/').any(|part| part == "..") { Place::RunDirParent } else { Place::RunDir });
    }
    // Home, spelled by a shell variable, and its top-level folders.
    for home in ["~", "$home", "${home}", "$env:userprofile", "%userprofile%", "$env:home"] {
        if let Some(rest) = text.strip_prefix(home)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return match normal_parts(rest)?.len() {
                0 => Some(Place::Home { yours: true }),
                1 => Some(Place::InHome { yours: true }),
                _ => None,
            };
        }
    }
    for root in [
        "$env:systemdrive",
        "%systemdrive%",
        "$env:homedrive",
        "%homedrive%",
        "$env:systemroot",
        "%systemroot%",
        "$env:windir",
        "%windir%",
        "$env:programfiles",
        "%programfiles%",
    ] {
        if let Some(rest) = text.strip_prefix(root)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            let depth = normal_parts(rest)?.len();
            let system = root.contains("root") || root.contains("windir") || root.contains("programfiles");
            return match (system, depth) {
                (true, 0..=2) => Some(Place::System),
                (false, 0) => Some(Place::DriveRoot),
                (false, 1) => Some(Place::TopLevel),
                _ => None,
            };
        }
    }
    let (rest, drive) = absolute_rest(&text)?;
    let root = if drive { Place::DriveRoot } else { Place::FsRoot };
    let Some(parts) = normal_parts(rest) else { return Some(root) };
    let home = home_parts().unwrap_or_default();
    let in_home = !home.is_empty() && parts.len() >= home.len() && parts.iter().zip(&home).all(|(part, home)| *part == home.as_str());
    if in_home && parts.len() == home.len() {
        return Some(Place::Home { yours: true });
    }
    if in_home && parts.len() == home.len() + 1 {
        return Some(Place::InHome { yours: true });
    }
    match parts.as_slice() {
        [] => Some(root),
        [first] if SYSTEM_DIRS.contains(first) => Some(Place::System),
        [_] => Some(Place::TopLevel),
        ["home" | "users", _] => Some(Place::Home { yours: false }),
        ["home" | "users", _, _] => Some(Place::InHome { yours: false }),
        ["home" | "users", ..] => None,
        [first, ..] if SYSTEM_DIRS.contains(first) && (*first == "windows" || parts.len() <= 2) => Some(Place::System),
        _ => None,
    }
}

/// The part after the root of an absolute, slash-separated, lowercase path
/// (`c:/…`, MSYS `/c/…` on Windows, Unix `/…`), and whether that root is a
/// drive.
fn absolute_rest(text: &str) -> Option<(&str, bool)> {
    let bytes = text.as_bytes();
    let msys_drive = bytes.len() >= 2
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes.get(2).is_none_or(|&b| b == b'/')
        && dove_os::shells::MSYS;
    if is_drive_path(text) || msys_drive {
        Some((&text[2..], true))
    } else if text.starts_with('/') {
        Some((text, false))
    } else {
        None
    }
}

/// The user's home folder as [`spelled_place`] compares folders.
fn home_parts() -> Option<Vec<String>> {
    let home = util::slash(&util::home_dir()?).to_ascii_lowercase();
    let (rest, _) = absolute_rest(&home)?;
    let parts: Vec<String> = normal_parts(rest)?.into_iter().map(str::to_owned).collect();
    (!parts.is_empty()).then_some(parts)
}

/// The folders of an absolute rest after `..` folding; `None` when `..`
/// climbs above its start (a root).
fn normal_parts(rest: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts)
}

/// Whether `path` (a glob at its end ignored), resolved in `dirs.run`, is
/// the project folder, the run folder, or a folder containing either; with
/// the absolute folder when `path` did not already spell it.
fn folder_place(path: &str, dirs: Dirs) -> Option<(Place, Option<String>)> {
    let base = if path == "*" || path == "*.*" {
        "."
    } else {
        ["/*.*", "\\*.*", "/*", "\\*"].iter().find_map(|glob| path.strip_suffix(glob)).unwrap_or(path)
    };
    if base.is_empty() || base.contains('$') || base.contains('%') {
        return None;
    }
    let target = util::resolve_path(dirs.run, base);
    let key = |path: &Path| {
        let text = util::slash(path);
        let text = text.trim_end_matches('/').to_owned();
        dove_os::paths::fold_ascii_case_for(&target, text)
    };
    let target_key = key(&target);
    // `Some(true)`: `dir` itself; `Some(false)`: a folder containing it.
    let relation = |dir: &Path| {
        let dir = key(dir);
        if dir == target_key {
            Some(true)
        } else if target_key.is_empty() || dir.strip_prefix(&target_key).is_some_and(|rest| rest.starts_with('/')) {
            Some(false)
        } else {
            None
        }
    };
    let place = match relation(dirs.project) {
        Some(true) => Place::Project,
        Some(false) => Place::ProjectParent,
        None => match relation(dirs.run) {
            Some(true) => Place::RunDir,
            Some(false) => Place::RunDirParent,
            None => return None,
        },
    };
    let written = base.replace('\\', "/");
    let written = written.trim_end_matches('/');
    let spelled_out = dove_os::paths::same_text_for(&target, written, &target_key);
    Some((place, (!spelled_out).then(|| util::slash(&target))))
}
