//! The Languages step: which languages' tools are on this machine, and how
//! to install the missing ones.
//!
//! C, C++, Go and Rust come from the toolchain detection the settings sheet
//! shows ([`toolchains::detect`]); Python, TypeScript and Zig are probed
//! here the same way (on `PATH` and the usual folders, with their version
//! flag). A missing language installs with winget (or npm for TypeScript)
//! in a console window, after which everything is detected again.

use gpui_kit::SharedString;

use crate::toolchains::{self, Toolchain};

/// A language chip, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    C,
    Cpp,
    Go,
    Rust,
    Python,
    TypeScript,
    Zig,
}

impl Lang {
    pub const ALL: [Lang; 7] = [Lang::C, Lang::Cpp, Lang::Go, Lang::Rust, Lang::Python, Lang::TypeScript, Lang::Zig];

    pub fn label(self) -> &'static str {
        match self {
            Lang::C => "C",
            Lang::Cpp => "C++",
            Lang::Go => "Go",
            Lang::Rust => "Rust",
            Lang::Python => "Python",
            Lang::TypeScript => "TypeScript",
            Lang::Zig => "Zig",
        }
    }

    /// A file whose icon is the language's (see [`crate::panes::file_icon`]).
    pub fn icon_file(self) -> &'static str {
        match self {
            Lang::C => "main.c",
            Lang::Cpp => "main.cpp",
            Lang::Go => "main.go",
            Lang::Rust => "main.rs",
            Lang::Python => "main.py",
            Lang::TypeScript => "main.ts",
            Lang::Zig => "main.zig",
        }
    }

    /// The toolchain of [`toolchains::detect`] that covers it.
    fn chain(self) -> Option<&'static str> {
        match self {
            Lang::C | Lang::Cpp => Some("C / C++"),
            Lang::Go => Some("Go"),
            Lang::Rust => Some("Rust"),
            Lang::Python | Lang::TypeScript | Lang::Zig => None,
        }
    }
}

/// How to install a missing language: a program and its arguments, run in
/// a console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    /// What the chip's tooltip says it does ("Install LLVM with winget").
    pub label: String,
    pub program: &'static str,
    pub args: Vec<String>,
}

fn winget(id: &str, what: &str) -> Install {
    Install {
        label: format!("Install {what} with winget"),
        program: "winget",
        args: ["install", "-e", "--accept-package-agreements", "--accept-source-agreements", "--id", id]
            .map(str::to_string)
            .to_vec(),
    }
}

/// How to install `lang` here: `None` off Windows (the system's package
/// manager knows better). `npm` says whether npm is on this machine.
pub fn install(lang: Lang, npm: bool) -> Option<Install> {
    if !cfg!(windows) {
        return None;
    }
    Some(match lang {
        Lang::C | Lang::Cpp => winget("LLVM.LLVM", "LLVM (clang, clangd)"),
        Lang::Go => winget("GoLang.Go", "Go"),
        Lang::Rust => winget("Rustlang.Rustup", "rustup"),
        Lang::Python => winget("Python.Python.3.13", "Python 3.13"),
        Lang::Zig => winget("zig.zig", "Zig"),
        Lang::TypeScript if npm => Install {
            label: "Install TypeScript and its language server with npm".into(),
            program: "npm",
            args: ["install", "-g", "typescript", "typescript-language-server"].map(str::to_string).to_vec(),
        },
        Lang::TypeScript => winget("OpenJS.NodeJS.LTS", "Node.js (then TypeScript with npm)"),
    })
}

/// What was found for one language.
#[derive(Clone, Debug, Default)]
pub struct Found {
    /// "clang 19.1.7", "cmake 3.31.6", … every tool found, for the tooltip.
    pub tools: Vec<SharedString>,
}

/// The result of [`detect`].
#[derive(Clone, Debug, Default)]
pub struct Detection {
    found: [Option<Found>; Lang::ALL.len()],
    /// "clang 19.1.7 · CMake 3.31.6 · go 1.25.3 · rustup stable 1.99.1".
    pub summary: Vec<SharedString>,
    /// Whether npm is installed (TypeScript installs with it).
    pub npm: bool,
}

impl Detection {
    pub fn found(&self, lang: Lang) -> Option<&Found> {
        self.found[lang as usize].as_ref()
    }
}

/// A probe of one of the languages [`toolchains`] doesn't cover.
struct Extra {
    lang: Lang,
    /// Programs to try in order, with the arguments that print the version,
    /// and the name the summary gives the version.
    candidates: &'static [(&'static str, &'static [&'static str])],
    name: &'static str,
}

static EXTRAS: [Extra; 3] = [
    Extra { lang: Lang::Python, candidates: &[("py", &["--version"]), ("python", &["--version"]), ("python3", &["--version"])], name: "Python" },
    Extra { lang: Lang::TypeScript, candidates: &[("tsc", &["--version"])], name: "TypeScript" },
    Extra { lang: Lang::Zig, candidates: &[("zig", &["version"])], name: "zig" },
];

/// Detect every language's tools. Probes run on blocking threads; await
/// this from a background task.
pub async fn detect() -> Detection {
    let extras: Vec<_> = EXTRAS
        .iter()
        .map(|extra| {
            smol::unblock(move || {
                extra.candidates.iter().find_map(|(program, args)| {
                    toolchains::probe_program(program, args).map(|(_, version)| (version, extra))
                })
            })
        })
        .collect();
    let npm = smol::unblock(|| toolchains::find_program("npm").is_some());
    let chains = toolchains::detect().await;
    let mut extra_found = Vec::new();
    for extra in extras {
        extra_found.push(extra.await);
    }
    let mut detection = Detection { npm: npm.await, ..Detection::default() };
    for lang in Lang::ALL {
        let Some(name) = lang.chain() else { continue };
        let Some(chain) = chains.iter().find(|chain| chain.name == name).filter(|chain| chain.detected()) else {
            continue;
        };
        detection.found[lang as usize] = Some(Found { tools: chain_tools(chain) });
    }
    detection.summary = chain_summary(&chains);
    for (version, extra) in extra_found.into_iter().flatten() {
        let label = tool_label(extra.name, version.as_deref());
        detection.found[extra.lang as usize] = Some(Found { tools: vec![label.clone()] });
        detection.summary.push(label);
    }
    detection
}

fn tool_label(name: &str, version: Option<&str>) -> SharedString {
    match version {
        Some(version) => format!("{name} {version}").into(),
        None => SharedString::from(name.to_string()),
    }
}

/// Every tool of `chain` that was found, as "name version".
fn chain_tools(chain: &Toolchain) -> Vec<SharedString> {
    chain
        .tools
        .iter()
        .filter(|tool| tool.found())
        .map(|tool| match &tool.version {
            Some(version) => format!("{} {version}", tool.name).into(),
            None => tool.name.clone(),
        })
        .collect()
}

/// The summary line's toolchain part: each found compiler, CMake next to C
/// and C++, and the Rust headline with rustup in front.
fn chain_summary(chains: &[Toolchain]) -> Vec<SharedString> {
    let mut parts = Vec::new();
    for chain in chains.iter().filter(|chain| chain.detected()) {
        let Some(headline) = &chain.headline else { continue };
        if chain.name == "Rust" {
            parts.push(rust_summary(headline).into());
            continue;
        }
        parts.push(headline.clone());
        if let Some(cmake) = chain.tools.iter().find(|tool| tool.name.as_str() == "cmake" && tool.found()) {
            parts.push(match &cmake.version {
                Some(version) => format!("CMake {version}").into(),
                None => "CMake".into(),
            });
        }
    }
    parts
}

/// "stable 1.99.1 · rustup" → "rustup stable 1.99.1"; without rustup,
/// "rustc stable 1.99.1".
fn rust_summary(headline: &str) -> String {
    match headline.strip_suffix(" · rustup") {
        Some(rest) => format!("rustup {rest}"),
        None if headline.starts_with("rustc") => headline.to_string(),
        None => format!("rustc {headline}"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::toolchains::Tool;

    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn tool(name: &'static str, version: Option<&'static str>, found: bool) -> Tool {
        Tool {
            role: "",
            name: name.into(),
            version: version.map(Into::into),
            path: found.then(|| PathBuf::from(name)),
        }
    }

    fn chain(name: &'static str, headline: Option<&'static str>, tools: Vec<Tool>) -> Toolchain {
        Toolchain { name, icon: PathBuf::new(), headline: headline.map(Into::into), tools }
    }

    #[test]
    fn summary_reads_like_the_design() {
        let chains = [
            chain(
                "C / C++",
                Some("clang 19.1.7"),
                vec![tool("clang", Some("19.1.7"), true), tool("cmake", Some("3.31"), true), tool("ninja", None, false)],
            ),
            chain("Go", Some("go 1.25.3"), vec![tool("go", Some("1.25.3"), true)]),
            chain("Rust", Some("stable 1.99.1 · rustup"), vec![tool("rustc", Some("1.99.1"), true)]),
        ];
        let summary: Vec<String> = chain_summary(&chains).iter().map(ToString::to_string).collect();
        assert_eq!(summary, ["clang 19.1.7", "CMake 3.31", "go 1.25.3", "rustup stable 1.99.1"]);
        assert_eq!(chain_tools(&chains[0]).len(), 2);
    }

    #[test]
    fn missing_compilers_leave_the_summary() {
        let chains = [
            chain("C / C++", None, vec![tool("clang", None, false), tool("cmake", Some("3.31"), true)]),
            chain("Rust", Some("nightly 1.93.0"), vec![tool("rustc", Some("1.93.0-nightly"), true)]),
        ];
        let summary: Vec<String> = chain_summary(&chains).iter().map(ToString::to_string).collect();
        assert_eq!(summary, ["rustc nightly 1.93.0"]);
    }

    #[test]
    fn installs_are_winget_or_npm_on_windows() {
        let ts = install(Lang::TypeScript, true);
        if cfg!(windows) {
            assert_eq!(ts.unwrap().program, "npm");
            assert_eq!(install(Lang::TypeScript, false).unwrap().args.last().unwrap(), "OpenJS.NodeJS.LTS");
            let c = install(Lang::C, false).unwrap();
            assert_eq!((c.program, c.args.last().unwrap().as_str()), ("winget", "LLVM.LLVM"));
            assert_eq!(install(Lang::Cpp, false), install(Lang::C, false));
        } else {
            assert!(ts.is_none());
        }
    }
}
