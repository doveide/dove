//! Packages and what is inside them (frames D1, D2; states 04, 16, 17,
//! 18): an Android app's DEX methods, native libraries, manifest and
//! resources; an iPhone update's kernelcache, kexts, system calls and
//! firmware; a locked volume asking for its key; raw firmware asking for
//! its CPU and load address; any other container's files.
//!
//! The sidebar's CONTENTS tree reads [`contents`]; the documents are kinds
//! of the Binary view's editor ([`method`], [`kernel`], [`locked`],
//! [`firmware`], [`overview`]); Manifest and Resources are contextual
//! bottom tabs ([`manifest`], [`resources`]).

pub mod contents;
pub mod firmware;
pub mod jni;
pub mod kernel;
pub mod locked;
pub mod manifest;
pub mod method;
pub mod methods;
pub mod overview;
pub mod parts;
pub mod references;
pub mod resources;
pub mod tree;

use gpui_kit::*;

pub use contents::{Contents, Row, RowIcon};

use crate::binary::session::{BinaryKey, BinarySession, OpenBinary, Page, SessionEvent};

/// The document kinds of packages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A package's own page: what it is and what it holds.
    Overview,
    /// One managed method (DEX, CIL, JVM, WebAssembly).
    Method,
    /// A kernelcache's kexts and tables, or one kext's.
    Kernel,
    /// An encrypted volume asking for its key.
    Locked,
    /// Raw firmware asking for its CPU and load address.
    Firmware,
    /// A .NET assembly's, Java archive's or WebAssembly module's methods.
    Methods,
    /// One CIL, JVM or WebAssembly method.
    Managed,
}

impl Kind {
    pub const fn name(self) -> &'static str {
        match self {
            Kind::Overview => "package",
            Kind::Method => "package.method",
            Kind::Kernel => "package.kernel",
            Kind::Locked => "package.locked",
            Kind::Firmware => "package.firmware",
            Kind::Methods => "package.methods",
            Kind::Managed => "package.managed",
        }
    }
}

/// What a package page's key says: which member, method or kext it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageKey {
    /// The package's own page, the firmware prompt.
    Whole,
    /// A DEX method: the APK member, the DEX's binary ID, class and method.
    Dex { member: usize, dex: String, class: usize, method: u32 },
    /// A kernelcache (member of an IPSW).
    Kernelcache { member: usize },
    /// An encrypted member.
    Locked { member: usize, path: String },
}

impl PageKey {
    pub fn encode(&self) -> String {
        match self {
            PageKey::Whole => String::new(),
            PageKey::Dex { member, dex, class, method } => format!("dex:{member}:{dex}:{class}:{method}"),
            PageKey::Kernelcache { member } => format!("kc:{member}"),
            PageKey::Locked { member, path } => format!("locked:{member}:{path}"),
        }
    }

    pub fn decode(key: &str) -> Option<PageKey> {
        if key.is_empty() {
            return Some(PageKey::Whole);
        }
        let (kind, rest) = key.split_once(':')?;
        match kind {
            "dex" => {
                let mut parts = rest.splitn(4, ':');
                let member = parts.next()?.parse().ok()?;
                let dex = parts.next()?.to_owned();
                let class = parts.next()?.parse().ok()?;
                let method = parts.next()?.parse().ok()?;
                Some(PageKey::Dex { member, dex, class, method })
            }
            "kc" => Some(PageKey::Kernelcache { member: rest.parse().ok()? }),
            "locked" => {
                let (member, path) = rest.split_once(':')?;
                Some(PageKey::Locked { member: member.parse().ok()?, path: path.to_owned() })
            }
            _ => None,
        }
    }
}

/// Raw images the engine reads only when told their CPU and address.
const RAW_EXTENSIONS: [&str; 5] = ["bin", "img", "fw", "rom", "raw"];

/// The page a binary opens on when it is a package (or raw firmware), in
/// place of the Overview.
pub fn first_page(binary: &OpenBinary) -> Option<Page> {
    let facts = binary.facts.as_ref()?;
    let extension = binary.name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    let format = facts.format.as_ref();
    let methods = |runtime: &'static str| Some(Page { kind: Kind::Methods.name(), key: runtime.into() });
    let kind = match format {
        // Managed code opens on its methods (states 16, 17).
        ".NET" => return methods("cil"),
        "WebAssembly" => return methods("wasm"),
        "Java class" => return methods("jvm"),
        "ZIP" if matches!(extension.as_str(), "jar" | "war") => return methods("jvm"),
        "ZIP" | "IMG4" => Kind::Overview,
        _ if format.starts_with("ISO") || format == "XDVDFS" || format == "PKG" => Kind::Overview,
        "Not a program" if RAW_EXTENSIONS.contains(&extension.as_str()) => Kind::Firmware,
        _ => return None,
    };
    Some(Page::new(kind.name()))
}

/// Java and WebAssembly: code read one method at a time on its methods
/// page, with no native code for the sweep or the function list. (A .NET
/// assembly is a PE as well: its native stub is listed.)
pub fn managed_only(binary: &OpenBinary) -> bool {
    first_page(binary).is_some_and(|page| page.kind == Kind::Methods.name())
        && binary.facts.as_ref().is_some_and(|facts| facts.format.as_ref() != ".NET")
}

#[derive(Default)]
struct Registry(Vec<(WeakEntity<BinarySession>, BinaryKey, Entity<Contents>)>);

impl Global for Registry {}

/// The contents of package `key`, for the sidebar's tree: `None` when it
/// is not a package (or not read yet). One per open package, kept until it
/// closes; cheap to call on every render.
pub fn contents(session: &Entity<BinarySession>, key: BinaryKey, cx: &mut App) -> Option<Entity<Contents>> {
    let registry = cx.default_global::<Registry>();
    if let Some((_, _, contents)) = registry.0.iter().find(|(known, at, _)| *at == key && known.entity_id() == session.entity_id()) {
        return Some(contents.clone());
    }
    let binary = session.read(cx).get(key)?;
    if first_page(binary).is_none_or(|page| page.kind != Kind::Overview.name()) {
        return None;
    }
    let contents = cx.new(|cx| Contents::new(session.clone(), key, cx));
    // It goes when its package closes.
    let weak = session.downgrade();
    cx.subscribe(session, move |_, event: &SessionEvent, cx| {
        if *event == SessionEvent::Closed(key) {
            cx.default_global::<Registry>().0.retain(|(known, at, _)| !(*at == key && known.entity_id() == weak.entity_id()));
        }
    })
    .detach();
    let registry = cx.default_global::<Registry>();
    registry.0.retain(|(session, ..)| session.upgrade().is_some());
    registry.0.push((session.downgrade(), key, contents.clone()));
    Some(contents)
}

/// The contents of package `key` when they were asked for already (no
/// reading starts here).
pub fn contents_if_open(session: &Entity<BinarySession>, key: BinaryKey, cx: &App) -> Option<Entity<Contents>> {
    let registry = cx.try_global::<Registry>()?;
    registry.0.iter().find(|(known, at, _)| *at == key && known.entity_id() == session.entity_id()).map(|(_, _, contents)| contents.clone())
}

/// The Manifest bottom tab for package `key`, in front.
pub fn show_manifest(session: &Entity<BinarySession>, key: BinaryKey, window: &mut Window, cx: &mut App) {
    manifest::show(session, key, true, window, cx);
}

/// The Resources bottom tab for package `key`, in front.
pub fn show_resources(session: &Entity<BinarySession>, key: BinaryKey, window: &mut Window, cx: &mut App) {
    resources::show(session, key, true, window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn page_keys_round_trip() {
        let dex = "5787d472b339515b6623f4572e8c697849babe056c151e4f1fb7597f427b581a".to_owned();
        for key in [
            PageKey::Whole,
            PageKey::Dex { member: 2, dex, class: 11, method: 249 },
            PageKey::Kernelcache { member: 11 },
            PageKey::Locked { member: 0, path: "Firmware/141-81985-110.dmg.aea".into() },
        ] {
            assert_eq!(PageKey::decode(&key.encode()), Some(key));
        }
        assert_eq!(PageKey::decode("dex:x"), None);
        assert_eq!(PageKey::decode("nope:1"), None);
    }
}
