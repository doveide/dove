//! A package's contents, as the sidebar's CONTENTS tree shows them (frames
//! D1, D2, state 18): the members of an APK (its manifest, DEX files with
//! their packages, classes and methods, native libraries per ABI, the
//! resource table), an IPSW's parts (the kernelcache and its kexts, the
//! boot firmware, trust caches, the volumes, a locked one needing its key),
//! a disc (what it boots, its textures and sounds, its files) or any other
//! container's files. Children load when a row opens.
//!
//! The sidebar draws [`Contents::rows`]; a row's click is
//! [`Contents::open`] (or [`Contents::toggle`] for a folder).

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use dove_binary::{
    Client,
    wire::{
        apk::{self, Layout, Manifest},
        container::{self, Decoded, Materialized, Member, MemberPage, Ps2Boot, count_label},
        dex::{self, ClassPage, MethodPage},
        firmware::{self, ComponentKind, Components},
        text,
    },
};
use gpui_kit::*;
use serde_json::{Value, json};

use super::{Kind, PageKey, tree};
use crate::binary::session::{BinaryKey, BinarySession, Load, NoteLevel, Page, SessionEvent};

/// A row's identity in the tree.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RowId(pub SharedString);

impl RowId {
    fn new(text: impl Into<SharedString>) -> Self {
        Self(text.into())
    }
}

/// The picture a row starts with; the sidebar maps each to its icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowIcon {
    Manifest,
    Dex,
    Package,
    Class,
    Method,
    Library,
    Resources,
    Folder,
    File,
    Kernelcache,
    Kext,
    Kexts,
    Chip,
    Shield,
    ShieldCheck,
    Tree,
    Volume,
    Locked,
    Disc,
    Gear,
    Image,
    Sound,
    Terminal,
}

/// One visible row of the tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: RowId,
    pub depth: usize,
    pub label: SharedString,
    /// The words right of it: "4,210 classes", "ELF · AArch64", "needs a key".
    pub detail: Option<SharedString>,
    pub icon: RowIcon,
    pub expandable: bool,
    pub expanded: bool,
    pub selected: bool,
    pub loading: bool,
    /// Drawn in the warning colour (a locked volume).
    pub warning: bool,
}

/// What opening a row does.
#[derive(Clone, Debug, PartialEq)]
enum Action {
    /// A folder: it opens and closes.
    Folder,
    /// The Manifest tab.
    Manifest,
    /// The Resources tab.
    Resources,
    /// A DEX's classes (a folder whose children come from the engine).
    Dex {
        member: usize,
    },
    /// A class's methods.
    Class {
        member: usize,
        class: usize,
    },
    /// A method's document.
    Method {
        member: usize,
        class: usize,
        method: u32,
    },
    /// A native member: read on its own, at its entry.
    Native {
        member: usize,
        name: String,
    },
    /// A files folder whose children are the container's members under it.
    Files {
        prefix: String,
    },
    /// The kernelcache: its document (and its kexts below).
    Kernelcache {
        member: usize,
    },
    /// The kernelcache's kexts.
    Kexts {
        member: usize,
    },
    Kext {
        member: usize,
        bundle: String,
    },
    /// A boot firmware image (iBoot, SEP…).
    Firmware {
        member: usize,
        name: String,
    },
    /// An encrypted volume: its key prompt.
    Locked {
        member: usize,
        path: String,
    },
    /// A texture or a sound of a disc: decoded, a picture in the image
    /// viewer or audio in the computer's player.
    Media {
        member: usize,
        name: String,
        sound: bool,
    },
    /// Nothing to open.
    None,
}

#[derive(Clone, Debug)]
struct Node {
    id: RowId,
    parent: Option<usize>,
    label: SharedString,
    detail: Option<SharedString>,
    icon: RowIcon,
    action: Action,
    warning: bool,
    /// Loaded children; `None` while they haven't been asked for.
    children: Option<Vec<usize>>,
}

/// What kind of container it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Apk,
    Jar,
    Ipsw,
    Zip,
    Disc,
}

impl Container {
    fn of(name: &str, kind: &str) -> Container {
        let extension = name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
        match (kind, extension.as_str()) {
            (_, "apk" | "aab" | "apks" | "xapk") => Container::Apk,
            (_, "jar" | "war" | "aar") => Container::Jar,
            (_, "ipsw") => Container::Ipsw,
            ("zip", _) => Container::Zip,
            _ => Container::Disc,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Container::Apk => "APK",
            Container::Jar => "JAR",
            Container::Ipsw => "IPSW",
            Container::Zip => "ZIP",
            Container::Disc => "Disc",
        }
    }
}

/// A package's contents and the tree the sidebar shows of them.
pub struct Contents {
    session: Entity<BinarySession>,
    key: BinaryKey,
    container: Container,
    started: Instant,
    listed_in: Option<Duration>,
    nodes: Vec<Node>,
    roots: Vec<usize>,
    expanded: HashSet<RowId>,
    loading: HashSet<RowId>,
    selected: Option<RowId>,
    filter: String,
    rows: Vec<Row>,
    members: Vec<Member>,
    layout: Option<Layout>,
    components: Option<Components>,
    /// A disc's kind (`iso9660`, `xdvdfs`) and what it boots.
    disc: Option<(String, Option<Ps2Boot>)>,
    /// Members made binaries, by index.
    materialized: HashMap<usize, Materialized>,
    manifest: Option<Result<std::rc::Rc<Manifest>, SharedString>>,
    error: Option<SharedString>,
    tasks: Vec<Task<()>>,
    _subscription: Subscription,
}

/// A call's reply or its failure in the user's words.
pub(super) async fn call(client: &Client, tool: &str, arguments: Value) -> Result<Value, String> {
    client.call(tool, arguments).await.map_err(|error| crate::binary::session::call_message(&error))
}

impl Contents {
    pub(super) fn new(session: Entity<BinarySession>, key: BinaryKey, cx: &mut Context<Self>) -> Self {
        let (name, kind) = session
            .read(cx)
            .get(key)
            .map(|binary| {
                (binary.name.to_string(), binary.facts.as_ref().map(|facts| facts.format.to_ascii_lowercase()).unwrap_or_default())
            })
            .unwrap_or_default();
        let subscription = cx.subscribe(&session, move |this, _, event: &SessionEvent, cx| {
            if *event == SessionEvent::Ready(key) && this.nodes.is_empty() {
                this.load(cx);
            }
        });
        let mut this = Self {
            session,
            key,
            container: Container::of(&name, &kind),
            started: Instant::now(),
            listed_in: None,
            nodes: Vec::new(),
            roots: Vec::new(),
            expanded: HashSet::new(),
            loading: HashSet::new(),
            selected: None,
            filter: String::new(),
            rows: Vec::new(),
            members: Vec::new(),
            layout: None,
            components: None,
            disc: None,
            materialized: HashMap::new(),
            manifest: None,
            error: None,
            tasks: Vec::new(),
            _subscription: subscription,
        };
        this.load(cx);
        this
    }

    pub fn container(&self) -> Container {
        self.container
    }

    /// The picker's badge: "APK", "IPSW".
    pub fn kind_label(&self) -> &'static str {
        self.container.label()
    }

    /// The line under the picker.
    pub fn summary(&self) -> SharedString {
        if let Some(error) = &self.error {
            return error.clone();
        }
        match (&self.layout, self.listed_in) {
            (Some(layout), _) => layout.summary().into(),
            (None, Some(took)) => format!("Listed in {:.1} s · parts open as needed", took.as_secs_f32()).into(),
            (None, None) => "Listing…".into(),
        }
    }

    pub fn filter_placeholder(&self) -> &'static str {
        match self.container {
            Container::Apk | Container::Jar => "Filter classes and files",
            Container::Ipsw => "Filter files, kexts and images",
            Container::Zip | Container::Disc => "Filter files",
        }
    }

    /// The visible rows, in order.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn layout(&self) -> Option<&Layout> {
        self.layout.as_ref()
    }

    pub fn components(&self) -> Option<&Components> {
        self.components.as_ref()
    }

    /// The members read so far.
    pub fn members(&self) -> &[Member] {
        &self.members
    }

    pub fn set_filter(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.filter != query {
            self.filter = query.to_owned();
            self.rebuild(cx);
        }
    }

    fn client(&self, cx: &App) -> Option<(Client, String)> {
        let binary = self.session.read(cx).get(self.key)?;
        Some((binary.client.clone()?, binary.binary_id.clone()?))
    }

    fn fail(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message.clone().into());
        self.session.update(cx, |session, cx| session.note(Some(self.key), NoteLevel::Error, message, cx));
        cx.notify();
    }

    /// List the members, then read what the container is.
    fn load(&mut self, cx: &mut Context<Self>) {
        if self.session.read(cx).get(self.key).is_none_or(|binary| binary.load != Load::Ready) {
            return;
        }
        let Some((client, id)) = self.client(cx) else {
            return;
        };
        let container = self.container;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let listed = cx.background_executor().spawn(list(client.clone(), id.clone(), container)).await;
            let _ = this.update(cx, |this, cx| match listed {
                Ok(listed) => {
                    this.members = listed.members;
                    this.components = listed.components;
                    this.disc = (container == Container::Disc).then_some((listed.kind, listed.ps2_boot));
                    this.listed_in = Some(this.started.elapsed());
                    this.build(cx);
                }
                Err(message) => this.fail(message, cx),
            });
        }));
    }

    fn node(
        &mut self,
        parent: Option<usize>,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        icon: RowIcon,
        action: Action,
    ) -> usize {
        let index = self.nodes.len();
        let leaf = matches!(
            action,
            Action::Manifest
                | Action::Resources
                | Action::Method { .. }
                | Action::Native { .. }
                | Action::Kext { .. }
                | Action::Firmware { .. }
                | Action::Locked { .. }
                | Action::Media { .. }
                | Action::None
        );
        self.nodes.push(Node {
            id: RowId::new(id),
            parent,
            label: label.into(),
            detail: None,
            icon,
            action,
            warning: false,
            children: leaf.then(Vec::new),
        });
        match parent {
            Some(parent) => self.nodes[parent].children.get_or_insert_with(Vec::new).push(index),
            None => self.roots.push(index),
        }
        index
    }

    fn detail(&mut self, node: usize, detail: impl Into<SharedString>) {
        self.nodes[node].detail = Some(detail.into());
    }

    /// The first tree, from the member list.
    fn build(&mut self, cx: &mut Context<Self>) {
        self.nodes.clear();
        self.roots.clear();
        match self.container {
            Container::Apk => self.build_apk(cx),
            Container::Ipsw if self.components.is_some() => self.build_ipsw(cx),
            Container::Disc => self.build_disc(cx),
            _ => self.build_files(),
        }
        self.rebuild(cx);
    }

    /// A disc under its own row with what it is ("PlayStation 2"): first
    /// what it boots (SYSTEM.CNF and the program its BOOT2 line names,
    /// selected), then its folders, its textures and sounds in one row,
    /// and its other files with what they are (state 18).
    fn build_disc(&mut self, cx: &mut Context<Self>) {
        let (kind, boot) = self.disc.clone().unwrap_or_default();
        let name = self.session.read(cx).get(self.key).map(|binary| binary.name.to_string()).unwrap_or_default();
        let disc = self.node(None, "disc", name, RowIcon::Disc, Action::Folder);
        self.nodes[disc].children = Some(Vec::new());
        self.expanded.insert(RowId::new("disc"));
        match (boot, kind.as_str()) {
            (Some(_), _) => self.detail(disc, "PlayStation 2"),
            (None, "xdvdfs") => self.detail(disc, "Xbox"),
            _ => {}
        }
        let member = |index: usize| self.members.iter().find(|member| member.index == index).cloned();
        let system_cnf = boot.and_then(|boot| member(boot.system_cnf));
        let target = boot.and_then(|boot| boot.target).and_then(member);
        if let Some(cnf) = &system_cnf {
            let node = self.node(Some(disc), format!("m{}", cnf.index), cnf.file_name().to_owned(), RowIcon::Gear, Action::None);
            if target.is_some() {
                self.detail(node, "BOOT2 points to:");
            }
        }
        if let Some(target) = &target {
            let name = target.file_name().to_owned();
            let node = self.node(
                Some(disc),
                format!("m{}", target.index),
                name.clone(),
                RowIcon::Chip,
                Action::Native { member: target.index, name },
            );
            // Dove follows the disc to its boot program.
            self.selected = Some(self.nodes[node].id.clone());
            self.describe(node, target.index, cx);
        }
        let shown: HashSet<usize> = system_cnf.iter().chain(&target).map(|member| member.index).collect();
        let media: Vec<(Member, bool)> = self
            .members
            .iter()
            .filter(|member| !member.is_directory)
            .filter_map(|member| media_kind(member.file_name()).map(|sound| (member.clone(), sound)))
            .collect();
        let in_media: HashSet<usize> = media.iter().map(|(member, _)| member.index).collect();
        let mut folders: Vec<String> = self
            .members
            .iter()
            .filter(|member| !member.is_directory && !in_media.contains(&member.index))
            .map(|member| member.folder().split('/').next().unwrap_or_default().to_owned())
            .filter(|top| !top.is_empty())
            .collect();
        folders.sort();
        folders.dedup();
        for folder in folders {
            let prefix = format!("{folder}/");
            let count = self
                .members
                .iter()
                .filter(|member| !member.is_directory && !in_media.contains(&member.index) && member.name.starts_with(&prefix))
                .count();
            let node = self.node(Some(disc), prefix.clone(), folder, RowIcon::Folder, Action::Files { prefix });
            self.detail(node, format!("{} files", count_label(count)));
        }
        if !media.is_empty() {
            let textures = media.iter().filter(|(_, sound)| !sound).count();
            let sounds = media.len() - textures;
            let label = [(textures, "texture", "textures"), (sounds, "sound", "sounds")]
                .into_iter()
                .filter(|(count, ..)| *count > 0)
                .map(|(count, one, many)| if count == 1 { format!("1 {one}") } else { format!("{} {many}", count_label(count)) })
                .collect::<Vec<_>>()
                .join(" · ");
            // In the label's order: the textures' formats, then the sounds'.
            let mut formats: Vec<String> = Vec::new();
            for (member, _) in media.iter().filter(|(_, sound)| !sound).chain(media.iter().filter(|(_, sound)| *sound)) {
                let format = member.file_name().rsplit('.').next().unwrap_or_default().to_ascii_uppercase();
                if !formats.contains(&format) {
                    formats.push(format);
                }
            }
            let group = self.node(Some(disc), "media", label, RowIcon::Image, Action::Folder);
            self.detail(group, formats.join(", "));
            self.nodes[group].children = Some(Vec::new());
            for (member, sound) in media {
                let name = member.file_name().to_owned();
                self.node(
                    Some(group),
                    format!("m{}", member.index),
                    name.clone(),
                    if sound { RowIcon::Sound } else { RowIcon::Image },
                    Action::Media { member: member.index, name, sound },
                );
            }
        }
        let files: Vec<Member> = self
            .members
            .iter()
            .filter(|member| {
                !member.is_directory && member.folder().is_empty() && !shown.contains(&member.index) && !in_media.contains(&member.index)
            })
            .cloned()
            .collect();
        for member in files {
            let name = member.file_name().to_owned();
            let extension = name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
            let node = self.node(
                Some(disc),
                format!("m{}", member.index),
                name.clone(),
                file_icon(&name),
                Action::Native { member: member.index, name },
            );
            // What opening it does: an Xbox program reads as one; an image
            // of no format asks for its CPU and load address first.
            if extension == "xbe" {
                self.detail(node, "Xbox");
            } else if super::RAW_EXTENSIONS.contains(&extension.as_str()) {
                self.detail(node, "raw · asks for CPU and base");
            }
        }
    }

    /// Fill row `node` with what member `index` is ("ELF · R5900"), read
    /// from its own headers.
    fn describe(&mut self, node: usize, index: usize, cx: &mut Context<Self>) {
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let observed = async {
                let member = member.await?;
                call(&client, "inspect_artifact", json!({"binary_id": member.binary_id})).await
            }
            .await;
            let Ok(reply) = observed else { return };
            let observed = &reply["observed"];
            let kind = observed["kind"].as_str().unwrap_or_default();
            let architecture = observed["image"]["architecture"].as_str().or(observed["architecture"].as_str()).unwrap_or_default();
            let format = crate::binary::session::format_label(kind);
            let detail = match crate::binary::session::architecture_label(architecture) {
                machine if machine.is_empty() || architecture.is_empty() => format,
                machine => format!("{format} · {machine}"),
            };
            let _ = this.update(cx, |this, cx| {
                this.detail(node, detail);
                this.rebuild(cx);
            });
        }));
    }

    fn build_apk(&mut self, cx: &mut Context<Self>) {
        let layout = Layout::of(&self.members);
        if layout.manifest.is_some() {
            self.node(None, "manifest", "AndroidManifest.xml", RowIcon::Manifest, Action::Manifest);
        }
        for member in &layout.dex {
            let node =
                self.node(None, format!("m{}", member.index), member.name.clone(), RowIcon::Dex, Action::Dex { member: member.index });
            self.nodes[node].children = None;
            self.count_classes(node, member.index, cx);
        }
        let mut abis: Vec<&str> = layout.libraries.iter().map(|library| library.abi.as_str()).collect();
        abis.dedup();
        for abi in abis {
            let folder = self.node(None, format!("lib/{abi}"), format!("lib/{abi}"), RowIcon::Folder, Action::Folder);
            self.nodes[folder].children = Some(Vec::new());
            for library in layout.libraries.iter().filter(|library| library.abi == abi) {
                let name = library.member.file_name().to_owned();
                let node = self.node(
                    Some(folder),
                    format!("m{}", library.member.index),
                    name.clone(),
                    RowIcon::Library,
                    Action::Native { member: library.member.index, name },
                );
                self.detail(node, apk::abi_label(abi));
            }
            if Some(abi) == layout.primary_abi() {
                self.expanded.insert(RowId::new(format!("lib/{abi}")));
            }
        }
        if let Some(resources) = &layout.resources {
            let node = self.node(None, "resources", "resources.arsc", RowIcon::Resources, Action::Resources);
            self.count_resources(node, resources.index, cx);
        }
        for (prefix, count) in [("res/", layout.res_files), ("assets/", layout.asset_files)] {
            if count > 0 {
                let node =
                    self.node(None, prefix, prefix.trim_end_matches('/'), RowIcon::Folder, Action::Files { prefix: prefix.to_owned() });
                self.detail(node, format!("{} files", count_label(count)));
            }
        }
        self.layout = Some(layout);
    }

    fn build_ipsw(&mut self, cx: &mut Context<Self>) {
        let components = self.components.clone().unwrap_or_default();
        let mut firmware: Option<usize> = None;
        let mut trust = Vec::new();
        for part in &components.components {
            let file = part.path.rsplit('/').next().unwrap_or(&part.path).to_owned();
            match part.kind {
                ComponentKind::BuildManifest => {
                    self.node(None, format!("m{}", part.index), file, RowIcon::Gear, Action::None);
                }
                ComponentKind::Kernelcache => {
                    let node =
                        self.node(None, format!("m{}", part.index), file, RowIcon::Kernelcache, Action::Kernelcache { member: part.index });
                    self.nodes[node].children = Some(Vec::new());
                    let kernel = self.node(
                        Some(node),
                        format!("kernel{}", part.index),
                        "com.apple.kernel",
                        RowIcon::Kext,
                        Action::Kernelcache { member: part.index },
                    );
                    self.nodes[kernel].children = Some(Vec::new());
                    let kexts = self.node(
                        Some(node),
                        format!("kexts{}", part.index),
                        "kexts",
                        RowIcon::Kexts,
                        Action::Kexts { member: part.index },
                    );
                    self.nodes[kexts].children = None;
                    self.expanded.insert(RowId::new(format!("m{}", part.index)));
                    self.codec(node, part.index, cx);
                    self.count_kexts(kexts, part.index, cx);
                }
                ComponentKind::BootChain => {
                    let folder = *firmware.get_or_insert_with(|| {
                        let folder = self.node(None, "firmware", "Firmware", RowIcon::Folder, Action::Folder);
                        self.nodes[folder].children = Some(Vec::new());
                        self.expanded.insert(RowId::new("firmware"));
                        folder
                    });
                    let name = part.role_name().unwrap_or(&file).to_owned();
                    let icon = match name.as_str() {
                        "SEP" => RowIcon::Shield,
                        "DeviceTree" => RowIcon::Tree,
                        _ => RowIcon::Chip,
                    };
                    let node = self.node(
                        Some(folder),
                        format!("m{}", part.index),
                        name.clone(),
                        icon,
                        Action::Firmware { member: part.index, name },
                    );
                    if part.im4p_type.is_some() && icon != RowIcon::Tree {
                        self.detail(node, "IM4P");
                    }
                }
                ComponentKind::VolumeMetadata if part.path.ends_with(".trustcache") => trust.push(part.clone()),
                ComponentKind::EncryptedDiskImage => {
                    let label = if part.is_restore_volume() { "Restore volume" } else { "System volume" };
                    let node = self.node(
                        None,
                        format!("m{}", part.index),
                        label,
                        RowIcon::Locked,
                        Action::Locked { member: part.index, path: part.path.clone() },
                    );
                    self.detail(node, "needs a key");
                    self.nodes[node].warning = true;
                }
                ComponentKind::DiskImage => {
                    let node = self.node(
                        None,
                        format!("m{}", part.index),
                        if part.is_restore_volume() { "Restore volume" } else { "System volume" },
                        RowIcon::Volume,
                        Action::None,
                    );
                    self.detail(node, "APFS");
                }
                _ => {}
            }
        }
        // The design's order: the manifest, the kernel, the firmware, the
        // volumes; iBoot, SEP, the device tree, then the trust caches.
        let rank = |icon: RowIcon| match icon {
            RowIcon::Gear => 0,
            RowIcon::Kernelcache => 1,
            RowIcon::Folder => 2,
            RowIcon::Chip => 3,
            RowIcon::Shield => 4,
            RowIcon::Tree => 5,
            RowIcon::Volume => 6,
            _ => 7,
        };
        let mut roots = std::mem::take(&mut self.roots);
        roots.sort_by_key(|&root| rank(self.nodes[root].icon));
        self.roots = roots;
        if let Some(folder) = firmware
            && let Some(mut children) = self.nodes[folder].children.take()
        {
            children.sort_by_key(|&child| rank(self.nodes[child].icon));
            self.nodes[folder].children = Some(children);
        }
        if let (Some(folder), false) = (firmware, trust.is_empty()) {
            let node = self.node(Some(folder), "trust", "Trust caches", RowIcon::ShieldCheck, Action::Folder);
            self.nodes[node].children = Some(Vec::new());
            self.detail(node, trust.len().to_string());
            for part in trust {
                let file = part.path.rsplit('/').next().unwrap_or(&part.path).to_owned();
                self.node(Some(node), format!("m{}", part.index), file, RowIcon::File, Action::None);
            }
        }
    }

    /// Any other container: its files, folders first.
    fn build_files(&mut self) {
        let mut folders: Vec<String> = self
            .members
            .iter()
            .map(|member| member.folder().split('/').next().unwrap_or_default().to_owned())
            .filter(|top| !top.is_empty())
            .collect();
        folders.sort();
        folders.dedup();
        for folder in folders {
            let prefix = format!("{folder}/");
            let count = self.members.iter().filter(|member| !member.is_directory && member.name.starts_with(&prefix)).count();
            let node = self.node(None, prefix.clone(), folder, RowIcon::Folder, Action::Files { prefix });
            self.detail(node, format!("{} files", count_label(count)));
        }
        let files: Vec<Member> = self.members.iter().filter(|member| !member.is_directory && member.folder().is_empty()).cloned().collect();
        for member in files {
            let name = member.file_name().to_owned();
            self.node(None, format!("m{}", member.index), name.clone(), file_icon(&name), Action::Native { member: member.index, name });
        }
    }

    /// The visible rows from the tree, the filter and what is open.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter.to_lowercase();
        let keep: Option<HashSet<usize>> = (!filter.is_empty()).then(|| {
            let mut keep = HashSet::new();
            for (ix, node) in self.nodes.iter().enumerate() {
                if node.label.to_lowercase().contains(&filter) {
                    let mut at = Some(ix);
                    while let Some(node) = at {
                        keep.insert(node);
                        at = self.nodes[node].parent;
                    }
                }
            }
            keep
        });
        let mut rows = Vec::new();
        let mut stack: Vec<(usize, usize)> = self.roots.iter().rev().map(|&root| (root, 0)).collect();
        while let Some((ix, depth)) = stack.pop() {
            if keep.as_ref().is_some_and(|keep| !keep.contains(&ix)) {
                continue;
            }
            let node = &self.nodes[ix];
            let expandable = node.children.as_ref().is_none_or(|children| !children.is_empty());
            let expanded = expandable && (self.expanded.contains(&node.id) || keep.is_some());
            rows.push(Row {
                id: node.id.clone(),
                depth,
                label: node.label.clone(),
                detail: node.detail.clone(),
                icon: node.icon,
                expandable,
                expanded,
                selected: self.selected.as_ref() == Some(&node.id),
                loading: self.loading.contains(&node.id),
                warning: node.warning,
            });
            if expanded && let Some(children) = &node.children {
                stack.extend(children.iter().rev().map(|&child| (child, depth + 1)));
            }
        }
        self.rows = rows;
        cx.notify();
    }

    fn find(&self, id: &RowId) -> Option<usize> {
        self.nodes.iter().position(|node| &node.id == id)
    }

    /// Open or close row `id`, loading its children the first time.
    pub fn toggle(&mut self, id: &RowId, cx: &mut Context<Self>) {
        let Some(ix) = self.find(id) else {
            return;
        };
        if !self.expanded.remove(id) {
            self.expanded.insert(id.clone());
            if self.nodes[ix].children.is_none() {
                self.load_children(ix, cx);
            }
        }
        self.rebuild(cx);
    }

    /// Open what row `id` is: a document, a bottom tab, a prompt; a
    /// folder opens or closes.
    pub fn open(&mut self, id: &RowId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.find(id) else {
            return;
        };
        self.selected = Some(id.clone());
        let action = self.nodes[ix].action.clone();
        let session = self.session.clone();
        let key = self.key;
        let page = |kind: Kind, key_text: String| Page { kind: kind.name(), key: key_text.into() };
        match action {
            Action::Folder | Action::Dex { .. } | Action::Class { .. } | Action::Files { .. } | Action::Kexts { .. } => self.toggle(id, cx),
            Action::Manifest => super::show_manifest(&session, key, window, cx),
            Action::Resources => super::show_resources(&session, key, window, cx),
            Action::Method { member, class, method } => {
                let Some(dex) = self.materialized.get(&member).map(|dex| dex.binary_id.clone()) else {
                    return;
                };
                let target = page(Kind::Method, PageKey::Dex { member, dex, class, method }.encode());
                session.update(cx, |session, cx| session.navigate_page(key, target, cx));
            }
            Action::Kernelcache { member } => {
                let target = page(Kind::Kernel, PageKey::Kernelcache { member }.encode());
                session.update(cx, |session, cx| session.navigate_page(key, target, cx));
            }
            Action::Kext { member, bundle } => self.open_kext(member, bundle, cx),
            Action::Locked { member, path } => {
                let target = page(Kind::Locked, PageKey::Locked { member, path }.encode());
                session.update(cx, |session, cx| session.navigate_page(key, target, cx));
            }
            Action::Native { member, name } => self.open_native(member, name, cx),
            Action::Firmware { member, name } => self.open_firmware(member, name, cx),
            Action::Media { member, name, sound } => self.open_media(member, name, sound, window, cx),
            Action::None => {}
        }
        self.rebuild(cx);
    }

    /// A texture or a sound, decoded by the engine and written to Dove's
    /// media folder: a texture opens in the image viewer, a sound in the
    /// computer's player.
    fn open_media(&mut self, index: usize, name: String, sound: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let session = self.session.clone();
        let key = self.key;
        let member = self.member_id(index, cx);
        let label = name.clone();
        self.tasks.push(cx.spawn_in(window, async move |_, cx| {
            let decoded = async move {
                let member = member.await?;
                let tool = if sound { "decode_ps_vag" } else { "decode_ps_tim" };
                let decoded = Decoded::parse(&call(&client, tool, container::decode_arguments(&member.binary_id)).await?)?;
                let bytes = read_whole(client, decoded.binary_id.clone(), MEDIA_BYTES).await?;
                let folder = dove_binary::paths::media(&dove_binary::paths::root());
                let path = folder.join(format!("{}.{}", decoded.binary_id, decoded.extension()));
                std::fs::create_dir_all(&folder)
                    .and_then(|_| std::fs::write(&path, bytes))
                    .map_err(|error| format!("Dove could not save {label} as a file: {error}."))?;
                Ok::<_, String>(path)
            };
            let decoded = cx.background_executor().spawn(decoded).await;
            let _ = cx.update(|window, cx| match decoded {
                Ok(path) if sound => cx.open_with_system(&path),
                Ok(path) => {
                    let image = crate::chrome::image_viewer::ViewedImage { path, caption: Some(name.into()) };
                    crate::chrome::image_viewer::open(vec![image], 0, window, cx);
                }
                Err(message) => session.update(cx, |session, cx| session.note(Some(key), NoteLevel::Error, message, cx)),
            });
        }));
    }

    /// The binary ID of member `index`, materialized once.
    pub fn member_id(&mut self, index: usize, cx: &mut Context<Self>) -> Task<Result<Materialized, String>> {
        if let Some(done) = self.materialized.get(&index) {
            return Task::ready(Ok(done.clone()));
        }
        let Some((client, id)) = self.client(cx) else {
            return Task::ready(Err("The file is still opening.".to_owned()));
        };
        cx.spawn(async move |this, cx| {
            let reply = call(&client, "materialize_member", container::materialize_arguments(&id, index)).await?;
            let member = Materialized::parse(&reply)?;
            let _ = this.update(cx, |this, _| this.materialized.insert(index, member.clone()));
            Ok(member)
        })
    }

    /// A native member read on its own (`BinarySession::open_member`), on
    /// its Overview.
    fn open_native(&mut self, index: usize, name: String, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let key = self.key;
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| match member.await {
            Ok(member) => {
                session.update(cx, |session, cx| open_on_overview(session, key, member.binary_id, name, cx));
            }
            Err(message) => {
                let _ = this.update(cx, |this, cx| this.fail(message, cx));
            }
        }));
    }

    /// One kext of the kernelcache read on its own
    /// (`kernelcache_select_kext`), on its Overview.
    fn open_kext(&mut self, index: usize, bundle: String, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let key = self.key;
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let selected = async {
                let member = member.await?;
                let source = dove_binary::wire::kernel::Source::Id(member.binary_id);
                dove_binary::wire::kernel::parse_selected(
                    &call(&client, "kernelcache_select_kext", dove_binary::wire::kernel::select_arguments(&source, &bundle)).await?,
                )
            }
            .await;
            match selected {
                Ok(id) => {
                    session.update(cx, |session, cx| open_on_overview(session, key, id, bundle, cx));
                }
                Err(message) => {
                    let _ = this.update(cx, |this, cx| this.fail(message, cx));
                }
            }
        }));
    }

    /// A boot image read as firmware (`apple_firmware` `select`).
    fn open_firmware(&mut self, index: usize, name: String, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let key = self.key;
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let opened = async {
                let member = member.await?;
                let reply = call(&client, "apple_firmware", json!({"binary_id": member.binary_id, "operation": "select"})).await?;
                firmware::Selected::parse(&reply)
            }
            .await;
            match opened {
                Ok(selected) => {
                    session.update(cx, |session, cx| open_on_overview(session, key, selected.binary_id, name, cx));
                }
                Err(message) => {
                    let _ = this.update(cx, |this, cx| this.fail(message, cx));
                }
            }
        }));
    }

    /// The decoded manifest, read once.
    pub fn manifest(&mut self, cx: &mut Context<Self>) -> Option<Result<std::rc::Rc<Manifest>, SharedString>> {
        if self.manifest.is_none() && !self.loading.contains(&RowId::new("manifest")) {
            self.load_manifest(cx);
        }
        self.manifest.clone()
    }

    fn load_manifest(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.layout.as_ref().and_then(|layout| layout.manifest.as_ref()).map(|member| member.index) else {
            return;
        };
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        self.loading.insert(RowId::new("manifest"));
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let bytes = async {
                let member = member.await?;
                cx.background_executor().spawn(read_bytes(client, member.binary_id)).await
            }
            .await;
            let manifest = bytes.and_then(|bytes| Manifest::parse(&bytes));
            let _ = this.update(cx, |this, cx| {
                this.loading.remove(&RowId::new("manifest"));
                this.manifest = Some(manifest.map(std::rc::Rc::new).map_err(SharedString::from));
                cx.notify();
            });
        }));
    }

    fn count_classes(&mut self, node: usize, index: usize, cx: &mut Context<Self>) {
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let counted = async {
                let member = member.await?;
                let reply = call(&client, "inspect_artifact", dex::classes_arguments(&member.binary_id, 0)).await?;
                ClassPage::parse(&reply)
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(page) = counted {
                    this.detail(node, format!("{} classes", count_label(page.total)));
                    this.rebuild(cx);
                }
            });
        }));
    }

    fn count_resources(&mut self, node: usize, index: usize, cx: &mut Context<Self>) {
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let counted = async {
                let member = member.await?;
                let reply = call(&client, "android_resources", apk::resources_summary_arguments(&member.binary_id)).await?;
                apk::ResourceSummary::parse(&reply)
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(summary) = counted {
                    this.detail(node, format!("{} entries", count_label(summary.entries)));
                    this.rebuild(cx);
                }
            });
        }));
    }

    /// The kernelcache's compression, from its IM4P header ("LZFSE").
    fn codec(&mut self, node: usize, index: usize, cx: &mut Context<Self>) {
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let read = async {
                let member = member.await?;
                call(&client, "inspect_artifact", json!({"binary_id": member.binary_id})).await
            }
            .await;
            let codec = read.ok().and_then(|reply| {
                reply["observed"]["img4"]["payload"]["compression_signature"].as_str().map(|codec| text::label(&codec.to_ascii_uppercase()))
            });
            let _ = this.update(cx, |this, cx| {
                if let Some(codec) = codec {
                    this.detail(node, codec);
                    this.rebuild(cx);
                }
            });
        }));
    }

    /// "214 kexts" on the kexts row before it is opened (D2): the table's
    /// total, the kernel's own rows aside.
    fn count_kexts(&mut self, node: usize, index: usize, cx: &mut Context<Self>) {
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let page = async {
                let member = member.await?;
                let source = dove_binary::wire::kernel::Source::Id(member.binary_id);
                let arguments = dove_binary::wire::kernel::arguments(&source, dove_binary::wire::kernel::View::Kexts, 0, None);
                dove_binary::wire::kernel::parse_kexts(&call(&client, "kernelcache", arguments).await?)
            }
            .await;
            let Ok(page) = page else { return };
            let kernels = page.rows.iter().filter(|kext| kext.kernel).count();
            let count = page.total.saturating_sub(kernels);
            let _ = this.update(cx, |this, cx| {
                // Listed already: its own count stands.
                if count > 0 && this.nodes[node].children.is_none() {
                    this.nodes[node].label = format!("{} kexts", count_label(count)).into();
                    this.rebuild(cx);
                }
            });
        }));
    }

    fn load_children(&mut self, ix: usize, cx: &mut Context<Self>) {
        let id = self.nodes[ix].id.clone();
        match self.nodes[ix].action.clone() {
            Action::Dex { member } => self.load_classes(ix, member, cx),
            Action::Class { member, class } => self.load_methods(ix, member, class, cx),
            Action::Files { prefix } => {
                // A disc's textures and sounds are in a row of their own.
                let disc = self.container == Container::Disc;
                let members: Vec<Member> = self
                    .members
                    .iter()
                    .filter(|m| !m.is_directory && m.name.starts_with(&prefix) && !(disc && media_kind(m.file_name()).is_some()))
                    .cloned()
                    .collect();
                self.nodes[ix].children = Some(Vec::new());
                for member in members {
                    let name = member.name[prefix.len()..].to_owned();
                    let file = member.file_name().to_owned();
                    self.node(
                        Some(ix),
                        format!("m{}", member.index),
                        name,
                        file_icon(&file),
                        Action::Native { member: member.index, name: file },
                    );
                }
            }
            Action::Kexts { member } => self.load_kexts(ix, member, cx),
            _ => self.nodes[ix].children = Some(Vec::new()),
        }
        let _ = id;
    }

    fn load_classes(&mut self, ix: usize, index: usize, cx: &mut Context<Self>) {
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let id = self.nodes[ix].id.clone();
        self.loading.insert(id.clone());
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let classes = async {
                let member = member.await?;
                let mut classes = Vec::new();
                let mut offset = Some(0);
                while let Some(at) = offset {
                    let reply = call(&client, "inspect_artifact", dex::classes_arguments(&member.binary_id, at)).await?;
                    let page = ClassPage::parse(&reply)?;
                    offset = page.next.filter(|next| *next > at && !page.classes.is_empty());
                    classes.extend(page.classes.into_iter().map(|class| (class.name, class.index)));
                }
                Ok::<_, String>(classes)
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.loading.remove(&id);
                match classes {
                    Ok(classes) => {
                        this.nodes[ix].children = Some(Vec::new());
                        let mut parents: Vec<usize> = vec![ix];
                        for item in tree::class_tree(&classes) {
                            parents.truncate(item.depth + 1);
                            let parent = parents[item.depth];
                            let node = match item.class {
                                Some(class) => {
                                    let n = this.node(
                                        Some(parent),
                                        format!("m{index}c{class}"),
                                        item.label,
                                        RowIcon::Class,
                                        Action::Class { member: index, class },
                                    );
                                    this.nodes[n].children = None;
                                    n
                                }
                                None => {
                                    let n = this.node(
                                        Some(parent),
                                        format!("m{index}p{}", item.package),
                                        item.label,
                                        RowIcon::Package,
                                        Action::Folder,
                                    );
                                    this.nodes[n].children = Some(Vec::new());
                                    n
                                }
                            };
                            parents.push(node);
                        }
                    }
                    Err(message) => this.fail(message, cx),
                }
                this.rebuild(cx);
            });
        }));
    }

    fn load_methods(&mut self, ix: usize, index: usize, class: usize, cx: &mut Context<Self>) {
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let Some(dex) = self.materialized.get(&index).map(|member| member.binary_id.clone()) else {
            return;
        };
        let id = self.nodes[ix].id.clone();
        self.loading.insert(id.clone());
        self.tasks.push(cx.spawn(async move |this, cx| {
            let mut methods = Vec::new();
            let mut offset = Some(0);
            let mut failed = None;
            while let Some(at) = offset {
                match call(&client, "read_dex_class_methods", dex::methods_arguments(&dex, class, at))
                    .await
                    .and_then(|reply| MethodPage::parse(&reply))
                {
                    Ok(page) => {
                        offset = page.next.filter(|next| *next > at && !page.methods.is_empty());
                        methods.extend(page.methods);
                    }
                    Err(message) => {
                        failed = Some(message);
                        break;
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.loading.remove(&id);
                this.nodes[ix].children = Some(Vec::new());
                for method in methods {
                    let node = this.node(
                        Some(ix),
                        format!("m{index}c{class}m{}", method.method_index),
                        method.name.clone(),
                        RowIcon::Method,
                        Action::Method { member: index, class, method: method.method_index },
                    );
                    if method.is_native() {
                        this.detail(node, "native");
                    }
                }
                if let Some(message) = failed {
                    this.fail(message, cx);
                }
                this.rebuild(cx);
            });
        }));
    }

    fn load_kexts(&mut self, ix: usize, index: usize, cx: &mut Context<Self>) {
        let Some((client, _)) = self.client(cx) else {
            return;
        };
        let id = self.nodes[ix].id.clone();
        self.loading.insert(id.clone());
        let member = self.member_id(index, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let kexts = async {
                let member = member.await?;
                let source = dove_binary::wire::kernel::Source::Id(member.binary_id);
                let mut kexts = Vec::new();
                let mut offset = Some(0);
                while let Some(at) = offset {
                    let arguments = dove_binary::wire::kernel::arguments(&source, dove_binary::wire::kernel::View::Kexts, at, None);
                    let page = dove_binary::wire::kernel::parse_kexts(&call(&client, "kernelcache", arguments).await?)?;
                    offset = page.next_offset.filter(|next| *next > at);
                    kexts.extend(page.rows.into_iter().filter(|kext| !kext.kernel));
                }
                Ok::<_, String>(kexts)
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.loading.remove(&id);
                this.nodes[ix].children = Some(Vec::new());
                match kexts {
                    Ok(kexts) => {
                        this.nodes[ix].label = format!("{} kexts", count_label(kexts.len())).into();
                        for kext in kexts {
                            let bundle = kext.bundle_id.clone();
                            this.node(
                                Some(ix),
                                format!("k{index}{bundle}"),
                                bundle.clone(),
                                RowIcon::Kext,
                                Action::Kext { member: index, bundle },
                            );
                        }
                    }
                    Err(message) => this.fail(message, cx),
                }
                this.rebuild(cx);
            });
        }));
    }

    /// The DEX member (index) and its binary ID, for a method document.
    pub fn dex_name(&self, member: usize) -> Option<String> {
        self.members.iter().find(|m| m.index == member).map(|m| m.name.clone())
    }
}

/// Open member `binary_id` of `key` and go to its Overview.
pub(super) fn open_on_overview(
    session: &mut BinarySession,
    key: BinaryKey,
    binary_id: String,
    name: String,
    cx: &mut Context<BinarySession>,
) {
    if let Some(member) = session.open_member(key, binary_id, name, cx) {
        session.navigate_page(member, crate::pages::binary::document::overview::page(), cx);
    }
}

/// What a container's listing found.
struct Listed {
    members: Vec<Member>,
    /// An IPSW's components.
    components: Option<Components>,
    /// `zip`, `iso9660`, `xdvdfs`…
    kind: String,
    ps2_boot: Option<Ps2Boot>,
}

/// A container's member list, every page; and an IPSW's components.
async fn list(client: Client, id: String, container: Container) -> Result<Listed, String> {
    let mut members = Vec::new();
    let mut kind = String::new();
    let mut ps2_boot = None;
    let mut offset = Some(0);
    while let Some(at) = offset {
        let page = MemberPage::parse(&call(&client, "inspect_artifact", container::members_arguments(&id, at, None)).await?)?;
        offset = page.next_offset.filter(|next| *next > at && !page.members.is_empty());
        if at == 0 {
            kind = page.kind;
            ps2_boot = page.ps2_boot;
        }
        members.extend(page.members);
    }
    let components = match container {
        Container::Ipsw => {
            let mut all = Components::default();
            let mut offset = Some(0);
            while let Some(at) = offset {
                let page = Components::parse(&call(&client, "apple_platform", firmware::components_arguments(&id, at)).await?)?;
                offset = page.next_offset.filter(|next| *next > at && !page.components.is_empty());
                all.version = all.version.or(page.version);
                all.build = all.build.or(page.build);
                all.product_types.extend(page.product_types);
                all.total = page.total;
                all.components.extend(page.components);
            }
            Some(all)
        }
        _ => None,
    };
    Ok(Listed { members, components, kind, ps2_boot })
}

/// The most a decoded texture or sound may weigh.
const MEDIA_BYTES: usize = 32 << 20;

/// Whether a disc's file is a sound (`Some(true)`) or a texture
/// (`Some(false)`), by the PlayStation's own extensions.
fn media_kind(name: &str) -> Option<bool> {
    match name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase().as_str() {
        "tim" => Some(false),
        "vag" => Some(true),
        _ => None,
    }
}

/// All the bytes of stored binary `id`, page by page: more than `max` is
/// refused rather than cut.
async fn read_whole(client: Client, id: String, max: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    loop {
        let (page, more) =
            container::parse_bytes(&call(&client, "read_artifact_bytes", container::bytes_arguments(&id, bytes.len())).await?)?;
        bytes.extend(page);
        if !more {
            return Ok(bytes);
        }
        if bytes.len() >= max {
            return Err("It is too large to open here.".to_owned());
        }
    }
}

/// The bytes of a small stored binary (a manifest), page by page.
pub(super) async fn read_bytes(client: Client, id: String) -> Result<Vec<u8>, String> {
    // A manifest is kilobytes; this bounds a hostile one.
    const MAX: usize = 8 << 20;
    let mut bytes = Vec::new();
    loop {
        let (page, more) =
            container::parse_bytes(&call(&client, "read_artifact_bytes", container::bytes_arguments(&id, bytes.len())).await?)?;
        bytes.extend(page);
        if !more || bytes.len() >= MAX {
            return Ok(bytes);
        }
    }
}

fn file_icon(name: &str) -> RowIcon {
    let extension = name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "tim" => RowIcon::Image,
        "xml" | "plist" | "cnf" | "json" => RowIcon::Gear,
        "so" | "dll" | "dylib" | "elf" => RowIcon::Library,
        "dex" => RowIcon::Dex,
        "xbe" | "exe" => RowIcon::Terminal,
        "iso" => RowIcon::Disc,
        "bin" | "img" | "fw" | "rom" => RowIcon::Chip,
        _ => RowIcon::File,
    }
}
