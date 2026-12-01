//! Finding a language's server on this machine, in this order:
//!
//! 1. the path the user set for the language in Settings;
//! 2. dove's own install (`<servers>/<name>/<version>`), the registry's
//!    version first;
//! 3. the program on PATH or in the usual install folders (whatever
//!    [`Machine::which`] looks through).
//!
//! The language's servers are tried in its order of preference, each in
//! steps 2 and 3, before the next. An npm-installed server runs on Node.js:
//! dove's own, else one on PATH that is recent enough.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    install::{self, NODE_DIR},
    registry::{Install, Language, Registry, Server},
};

/// How long a version probe may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// What finding servers asks of the machine; the tests stand in for it.
pub struct Machine<'a> {
    /// Where `program` is installed (PATH, then the usual install folders).
    pub which: &'a dyn Fn(&str) -> Option<PathBuf>,
    /// Run `program args` briefly: what it printed, when it succeeded.
    pub run: &'a dyn Fn(&Path, &[String]) -> Option<String>,
    /// dove's servers folder ([`install::servers_dir`]).
    pub servers_dir: Option<PathBuf>,
    /// [`crate::registry::platform`].
    pub platform: String,
}

impl<'a> Machine<'a> {
    /// This machine, looking programs up with `which`.
    pub fn current(which: &'a dyn Fn(&str) -> Option<PathBuf>) -> Self {
        Self { which, run: &run_briefly, servers_dir: install::servers_dir(), platform: crate::registry::platform() }
    }
}

fn run_briefly(program: &Path, args: &[String]) -> Option<String> {
    install::probe(program, args, PROBE_TIMEOUT)
}

/// Where a server was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The path set in Settings.
    Custom,
    /// dove's own install.
    Managed { version: String },
    /// On PATH or in a usual install folder.
    System,
}

/// A server to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The registry's id for it.
    pub server: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub origin: Origin,
}

/// What the user set for a language in Settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Custom {
    /// The program to run instead of looking for one.
    pub path: Option<PathBuf>,
    /// Its arguments instead of the registry's.
    pub args: Option<Vec<String>>,
}

/// The server to run for `language`, or `None` when none is installed.
pub fn locate(registry: &Registry, language: &Language, machine: &Machine, custom: &Custom) -> Option<Found> {
    let mut servers = registry.servers_of(language);
    if let Some(path) = &custom.path {
        // Whatever is at the path: when it doesn't start, the user hears why.
        let server = registry.servers_of(language).next()?;
        return Some(Found {
            server: server.id.clone(),
            program: path.clone(),
            args: custom.args.clone().unwrap_or_else(|| server.args.clone()),
            origin: Origin::Custom,
        });
    }
    let mut found = servers.find_map(|server| managed(registry, server, machine).or_else(|| system(server, machine)))?;
    if let Some(args) = &custom.args {
        // What runs the server (an npm package's script, `-m pylsp`) stays.
        let keep = found.args.len().saturating_sub(registry.server(&found.server)?.args.len());
        found.args.truncate(keep);
        found.args.extend(args.iter().cloned());
    }
    Some(found)
}

/// dove's own install of `server`, if it has one that can run.
pub fn managed(registry: &Registry, server: &Server, machine: &Machine) -> Option<Found> {
    let servers = machine.servers_dir.as_deref()?;
    let installs = install::installed(servers, server.install_dir_name()?);
    let pinned = server.pinned_version();
    let (marker, dir) = installs
        .iter()
        .find(|(marker, _)| Some(marker.version.as_str()) == pinned)
        .or_else(|| installs.first())?;
    let node = match server.install.as_ref()? {
        Install::Npm { .. } => Some(node(registry, machine)?.program),
        _ => None,
    };
    let (program, args) = managed_command(server, dir, node.as_deref(), marker.bin.as_deref())?;
    // What the install put there: an npm package's script, else the program.
    let installed = match &node {
        Some(_) => args.first().map(PathBuf::from)?,
        None => program.clone(),
    };
    installed.is_file().then(|| Found {
        server: server.id.clone(),
        program,
        args,
        origin: Origin::Managed { version: marker.version.clone() },
    })
}

/// The program and arguments that run `server` installed in `dir`: Node.js
/// with the package's script for npm (`node`), the environment's Python for
/// pip, the program for the rest (`bin`, relative to `dir`, for a download).
pub fn managed_command(server: &Server, dir: &Path, node: Option<&Path>, bin: Option<&str>) -> Option<(PathBuf, Vec<String>)> {
    let mut args = Vec::new();
    let program = match server.install.as_ref()? {
        Install::Npm { package, bin, .. } => {
            let mut script = dir.join("node_modules");
            script.extend(package.split('/'));
            script.extend(bin.split('/'));
            args.push(script.to_string_lossy().into_owned());
            node?.to_path_buf()
        }
        Install::Download { .. } => {
            let mut program = dir.to_path_buf();
            program.extend(bin?.split(['/', '\\']));
            program
        }
        Install::Go { .. } => dir.join(exe(&server.command)),
        Install::Pip { module, .. } => {
            args.extend(["-m".to_owned(), module.clone()]);
            venv_python(&dir.join("venv"))
        }
    };
    args.extend(server.args.iter().cloned());
    Some((program, args))
}

/// `server`'s program on PATH or in a usual install folder.
pub fn system(server: &Server, machine: &Machine) -> Option<Found> {
    let program = (machine.which)(&server.command)?;
    // A rustup proxy (in `.cargo/bin`) exists even when its component isn't
    // installed, and then fails to start ("Unknown binary
    // 'rust-analyzer.exe'"): that server is missing, not crashing.
    let proxy = program.parent().is_some_and(|dir| dir.ends_with(Path::new(".cargo").join("bin")));
    if proxy
        && let Some(version_args) = &server.version_args
        && (machine.run)(&program, version_args).is_none()
    {
        return None;
    }
    Some(Found { server: server.id.clone(), program, args: server.args.clone(), origin: Origin::System })
}

/// The Node.js npm-installed servers run on: dove's own, else one on PATH
/// at least the registry's `min_version`.
pub fn node(registry: &Registry, machine: &Machine) -> Option<Found> {
    let runtime = &registry.node;
    let own = machine.servers_dir.as_deref().and_then(|servers| {
        install::installed(servers, NODE_DIR).into_iter().find_map(|(marker, dir)| {
            let mut program = dir;
            program.extend(marker.bin.as_deref()?.split(['/', '\\']));
            program.is_file().then(|| Found {
                server: runtime.command.clone(),
                program,
                args: Vec::new(),
                origin: Origin::Managed { version: marker.version },
            })
        })
    });
    own.or_else(|| {
        let program = (machine.which)(&runtime.command)?;
        if let Some(min) = &runtime.min_version {
            let version = (machine.run)(&program, &["--version".to_owned()])?;
            if !version_at_least(version.trim(), min) {
                return None;
            }
        }
        Some(Found { server: runtime.command.clone(), program, args: Vec::new(), origin: Origin::System })
    })
}

/// npm's script beside Node.js at `node`: `node_modules/npm` next to it
/// (Windows), or in `../lib` (the Unix layout).
pub fn npm_cli(node: &Path) -> Option<PathBuf> {
    let dir = node.parent()?;
    [dir.join("node_modules"), dir.parent()?.join("lib").join("node_modules")]
        .into_iter()
        .map(|modules| modules.join("npm").join("bin").join("npm-cli.js"))
        .find(|cli| cli.is_file())
}

/// An `npm` program next to Node.js at `node`.
pub fn sibling_npm(node: &Path) -> Option<PathBuf> {
    let dir = node.parent()?;
    ["npm.cmd", "npm"].into_iter().map(|name| dir.join(name)).find(|npm| npm.is_file())
}

/// A virtual environment's Python.
pub fn venv_python(venv: &Path) -> PathBuf {
    if cfg!(windows) {
        venv.join("Scripts").join("python.exe")
    } else {
        venv.join("bin").join("python")
    }
}

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

/// Whether `version` ("v24.17.0", "22.22") is at least `min`, by number.
pub fn version_at_least(version: &str, min: &str) -> bool {
    let numbers = |text: &str| -> Vec<u64> {
        text.trim()
            .trim_start_matches('v')
            .split(['.', '-', '+'])
            .map_while(|part| part.parse().ok())
            .collect()
    };
    let (have, want) = (numbers(version), numbers(min));
    if have.is_empty() {
        return false;
    }
    for (index, wanted) in want.iter().enumerate() {
        let had = have.get(index).copied().unwrap_or(0);
        if had != *wanted {
            return had > *wanted;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{install::MARKER, registry::registry};

    fn mark(dir: &Path, version: &str, bin: Option<&str>, installed: u64) {
        fs::create_dir_all(dir).unwrap();
        let bin = bin.map_or("null".to_owned(), |bin| format!("{bin:?}"));
        fs::write(dir.join(MARKER), format!(r#"{{"version":"{version}","bin":{bin},"installed":{installed}}}"#)).unwrap();
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }

    fn machine<'a>(
        servers: Option<&Path>,
        which: &'a dyn Fn(&str) -> Option<PathBuf>,
        run: &'a dyn Fn(&Path, &[String]) -> Option<String>,
    ) -> Machine<'a> {
        Machine { which, run, servers_dir: servers.map(Path::to_path_buf), platform: "linux-x86_64".into() }
    }

    #[test]
    fn detection_order_is_custom_then_dove_then_path() {
        let registry = registry();
        let toml = registry.language("toml").unwrap();
        let home = tempfile::tempdir().unwrap();
        let servers = home.path().join("servers");
        let on_path = |program: &str| (program == "taplo").then(|| PathBuf::from("/usr/bin/taplo"));
        let runs = |_: &Path, _: &[String]| Some("ok".to_owned());
        let machine = machine(Some(&servers), &on_path, &runs);

        // Only on PATH.
        let found = locate(registry, toml, &machine, &Custom::default()).unwrap();
        assert_eq!((found.program.as_path(), found.origin.clone()), (Path::new("/usr/bin/taplo"), Origin::System));
        assert_eq!(found.args, ["lsp", "stdio"]);

        // An unfinished install (no marker) doesn't count; a finished one
        // comes before PATH.
        let partial = servers.join("taplo").join("0.10.0.partial");
        touch(&partial.join("taplo"));
        assert_eq!(locate(registry, toml, &machine, &Custom::default()).unwrap().origin, Origin::System);
        let done = servers.join("taplo").join("0.10.0");
        touch(&done.join("taplo"));
        mark(&done, "0.10.0", Some("taplo"), 10);
        let found = locate(registry, toml, &machine, &Custom::default()).unwrap();
        assert_eq!(found.origin, Origin::Managed { version: "0.10.0".into() });
        assert_eq!(found.program, done.join("taplo"));

        // The pinned version wins over a newer install of another one.
        let other = servers.join("taplo").join("0.9.3");
        touch(&other.join("taplo"));
        mark(&other, "0.9.3", Some("taplo"), 20);
        assert_eq!(locate(registry, toml, &machine, &Custom::default()).unwrap().origin, Origin::Managed { version: "0.10.0".into() });

        // The user's path comes first, and their arguments replace the registry's.
        let custom = Custom { path: Some(PathBuf::from("/opt/taplo")), args: Some(vec!["lsp".into(), "stdio".into(), "--log-spans".into()]) };
        let found = locate(registry, toml, &machine, &custom).unwrap();
        assert_eq!((found.program.as_path(), found.origin), (Path::new("/opt/taplo"), Origin::Custom));
        assert_eq!(found.args, ["lsp", "stdio", "--log-spans"]);
    }

    #[test]
    fn npm_servers_run_on_node() {
        let registry = registry();
        let yaml = registry.language("yaml").unwrap();
        let home = tempfile::tempdir().unwrap();
        let servers = home.path().join("servers");
        let install = servers.join("yaml-language-server").join("2.0.0");
        let script = install.join("node_modules").join("yaml-language-server").join("bin").join("yaml-language-server");
        touch(&script);
        mark(&install, "2.0.0", None, 1);
        let nothing = |_: &str| None;
        let node_on_path = |program: &str| (program == "node").then(|| PathBuf::from("/usr/bin/node"));
        let runs_24 = |_: &Path, _: &[String]| Some("v24.17.0".to_owned());
        let runs_18 = |_: &Path, _: &[String]| Some("v18.0.0".to_owned());

        // Without Node.js the install can't run.
        assert_eq!(locate(registry, yaml, &machine(Some(&servers), &nothing, &runs_24), &Custom::default()), None);
        // Node.js on PATH, recent enough.
        let found = locate(registry, yaml, &machine(Some(&servers), &node_on_path, &runs_24), &Custom::default()).unwrap();
        assert_eq!(found.program, Path::new("/usr/bin/node"));
        assert_eq!(found.args, [script.to_string_lossy().into_owned(), "--stdio".to_owned()]);
        // Too old: passed over.
        assert_eq!(locate(registry, yaml, &machine(Some(&servers), &node_on_path, &runs_18), &Custom::default()), None);
        // dove's own Node.js comes first.
        let node_dir = servers.join("node").join("24.22.3");
        touch(&node_dir.join("bin").join("node"));
        mark(&node_dir, "24.22.3", Some("bin/node"), 1);
        let found = locate(registry, yaml, &machine(Some(&servers), &node_on_path, &runs_18), &Custom::default()).unwrap();
        assert_eq!(found.program, node_dir.join("bin").join("node"));
        // Custom arguments keep the script.
        let custom = Custom { path: None, args: Some(vec!["--stdio".into(), "--verbose".into()]) };
        let found = locate(registry, yaml, &machine(Some(&servers), &nothing, &runs_24), &custom).unwrap();
        assert_eq!(found.args, [script.to_string_lossy().into_owned(), "--stdio".to_owned(), "--verbose".to_owned()]);
    }

    #[test]
    fn a_rustup_proxy_without_its_component_is_missing() {
        let registry = registry();
        let rust = registry.language("rust").unwrap();
        let proxy = |_: &str| Some(PathBuf::from("/home/me/.cargo/bin/rust-analyzer"));
        let fails = |_: &Path, _: &[String]| None;
        let runs = |_: &Path, _: &[String]| Some("rust-analyzer 1.0".to_owned());
        assert_eq!(locate(registry, rust, &machine(None, &proxy, &fails), &Custom::default()), None);
        assert!(locate(registry, rust, &machine(None, &proxy, &runs), &Custom::default()).is_some());
    }

    #[test]
    fn python_prefers_pyright() {
        let registry = registry();
        let python = registry.language("python").unwrap();
        let both = |program: &str| Some(PathBuf::from(format!("/usr/bin/{program}")));
        let only_pylsp = |program: &str| (program == "pylsp").then(|| PathBuf::from("/usr/bin/pylsp"));
        let runs = |_: &Path, _: &[String]| None;
        assert_eq!(locate(registry, python, &machine(None, &both, &runs), &Custom::default()).unwrap().server, "pyright");
        assert_eq!(locate(registry, python, &machine(None, &only_pylsp, &runs), &Custom::default()).unwrap().server, "pylsp");
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(version_at_least("v24.17.0", "22.22"));
        assert!(version_at_least("22.22.0", "22.22"));
        assert!(!version_at_least("v22.9.0", "22.22"));
        assert!(!version_at_least("v18.20.4", "22.22"));
        assert!(!version_at_least("garbage", "1"));
    }
}
