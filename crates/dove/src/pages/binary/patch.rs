//! Patching instructions in a copy (frame C4). A patch is a named set of
//! byte changes the engine keeps with its analysis of a binary; the file
//! never changes. Saving writes a new file, the original's bytes with the
//! set's, where the user picks; it never replaces one.
//!
//! [`Patches`] (one per project) knows each open binary's sets, yours and
//! the agents', and the one being edited ([`PatchSet`]): while there is
//! one, the documents of the functions it changes show the patch bar
//! ([`bar`]), the bottom panel the Patch tab ([`tab`]), and the status bar
//! "Patch default-utf8 · draft".

pub mod bar;
mod model;
pub mod tab;

use std::path::PathBuf;

use dove_binary::{
    Client,
    wire::patch::{self as wire, Affected, Change, Op, Patch, Patched, SetSummary, Written},
};
use gpui_kit::*;

pub use model::{CLine, Draft, c_rows, next_name};

use super::{
    ContextBar, DocumentId,
    bottom::{self, Tool},
    code::fetch,
};
use crate::binary::{
    learn::Learn,
    session::{BinaryKey, BinarySession, SessionEvent},
};

/// The patch sets of a project's open binaries, and the one in front.
pub struct Patches {
    session: WeakEntity<BinarySession>,
    /// Each binary's sets, as last read.
    sets: Vec<(BinaryKey, Vec<SetSummary>)>,
    /// The set being edited: the bar, the tab and the status words show it.
    open: Option<Entity<PatchSet>>,
    bar: Option<Entity<bar::PatchBar>>,
    tab: Option<Entity<tab::PatchTab>>,
    reading: Vec<(BinaryKey, Task<()>)>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Default)]
struct Registry(Vec<(WeakEntity<BinarySession>, Entity<Patches>)>);

impl Global for Registry {}

impl Patches {
    /// The project's patches, made on first use.
    pub fn of(session: &Entity<BinarySession>, cx: &mut App) -> Entity<Patches> {
        let registry = cx.default_global::<Registry>();
        registry.0.retain(|(session, _)| session.upgrade().is_some());
        if let Some((_, patches)) = registry.0.iter().find(|(known, _)| known.entity_id() == session.entity_id()) {
            return patches.clone();
        }
        let patches = cx.new(|cx| Patches::new(session, cx));
        cx.default_global::<Registry>().0.push((session.downgrade(), patches.clone()));
        patches
    }

    fn new(session: &Entity<BinarySession>, cx: &mut Context<Self>) -> Self {
        let learn = Learn::of(session, cx);
        let subscriptions = vec![
            cx.subscribe(session, |this, _, event: &SessionEvent, cx| match *event {
                SessionEvent::Ready(key) => this.read_sets(key, cx),
                SessionEvent::Closed(key) => {
                    this.sets.retain(|(at, _)| *at != key);
                    if this.open.as_ref().is_some_and(|open| open.read(cx).key == key) {
                        this.close(cx);
                    }
                }
                SessionEvent::Navigated(_) | SessionEvent::Activated(_) => this.sync_bars(cx),
                _ => {}
            }),
            // An agent's `patch` call is an annotation write: Learn reads
            // the binary again, and so do the sets.
            cx.observe(&learn, |this, _, cx| {
                let keys: Vec<BinaryKey> = this.sets.iter().map(|(key, _)| *key).collect();
                for key in keys {
                    this.read_sets(key, cx);
                }
            }),
        ];
        let mut this = Self {
            session: session.downgrade(),
            sets: Vec::new(),
            open: None,
            bar: None,
            tab: None,
            reading: Vec::new(),
            _subscriptions: subscriptions,
        };
        let ready: Vec<BinaryKey> =
            session.read(cx).binaries().iter().filter(|binary| binary.is_ready()).map(|binary| binary.key).collect();
        for key in ready {
            this.read_sets(key, cx);
        }
        this
    }

    /// The set being edited.
    pub fn open(&self) -> Option<&Entity<PatchSet>> {
        self.open.as_ref()
    }

    /// The set being edited in `key`, when it changes `function`.
    pub fn open_in(&self, key: BinaryKey, function: u64, cx: &App) -> Option<Entity<PatchSet>> {
        self.open.clone().filter(|open| {
            let open = open.read(cx);
            open.key == key && (open.functions().contains(&function) || open.started_in == Some(function))
        })
    }

    /// The sets of `key`.
    pub fn sets(&self, key: BinaryKey) -> &[SetSummary] {
        self.sets.iter().find(|(at, _)| *at == key).map_or(&[], |(_, sets)| sets.as_slice())
    }

    /// Read `key`'s sets again; a set that appeared opens (an agent's
    /// draft shows as yours), one that went away closes.
    pub fn read_sets(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        if self.reading.iter().any(|(at, _)| *at == key) {
            return;
        }
        let Some(session) = self.session.upgrade() else { return };
        let Some((client, binary_id)) =
            session.read(cx).get(key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let executor = cx.background_executor().clone();
        let task = cx.spawn(async move |this, cx| {
            let reply = fetch::call(&client, "patches", wire::patches_arguments(&binary_id, None), &executor, |_| {}).await;
            let _ = this.update(cx, |this, cx| {
                this.reading.retain(|(at, _)| *at != key);
                let Ok(reply) = reply else { return };
                let sets = wire::parse_sets(&reply);
                let before: Vec<String> = this.sets(key).iter().map(|set| set.name.clone()).collect();
                let appeared = sets.iter().filter(|set| !before.contains(&set.name)).max_by_key(|set| set.time_ms).cloned();
                this.sets.retain(|(at, _)| *at != key);
                this.sets.push((key, sets.clone()));
                match &this.open {
                    Some(open) if open.read(cx).key == key => {
                        let name = open.read(cx).name.clone();
                        match sets.iter().find(|set| set.name == name.as_ref()) {
                            Some(set) if Some(set.version) != open.read(cx).summary.as_ref().map(|summary| summary.version) => {
                                open.update(cx, |open, cx| open.reload(cx));
                            }
                            Some(_) => {}
                            // Dropped elsewhere; a set not saved yet has
                            // no version to lose.
                            None if open.read(cx).summary.is_some() => this.close(cx),
                            None => {}
                        }
                    }
                    Some(_) => {}
                    None => {
                        if let Some(set) = appeared {
                            this.show_set(key, set.name.into(), None, cx);
                        }
                    }
                }
                cx.notify();
            });
        });
        self.reading.push((key, task));
    }

    /// Edit set `name` of `key` (a new one is saved with its first
    /// change): its tab, bar and status words show.
    pub fn show_set(
        &mut self,
        key: BinaryKey,
        name: SharedString,
        started_in: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Option<Entity<PatchSet>> {
        if let Some(open) = self.open.clone().filter(|open| open.read(cx).key == key && open.read(cx).name == name) {
            return Some(open);
        }
        let session = self.session.upgrade()?;
        let (client, binary_id) = session.read(cx).get(key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))?;
        let patches = cx.entity().downgrade();
        let set = cx.new(|cx| PatchSet::new(session.clone(), patches, key, client, binary_id, name, started_in, cx));
        self._subscriptions.push(cx.observe(&set, |this, _, cx| {
            this.sync_bars(cx);
            cx.notify();
        }));
        self.open = Some(set.clone());
        self.bar = Some(cx.new(|cx| bar::PatchBar::new(set.clone(), cx)));
        let tab = cx.new(|cx| tab::PatchTab::new(set.clone(), cx));
        self.tab = Some(tab.clone());
        self.with_window(cx, move |session, window, cx| bottom::show_tool(&session, Tool::Patch, Some(tab.into()), window, cx));
        self.sync_bars(cx);
        cx.notify();
        Some(set)
    }

    /// Stop editing: the tab and the bar go.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open.take().is_none() {
            return;
        }
        self.bar = None;
        self.tab = None;
        self.with_window(cx, |session, window, cx| bottom::close_tool(&session, Tool::Patch, window, cx));
        self.sync_bars(cx);
        cx.notify();
    }

    /// The patch bar on the documents of the functions the open set
    /// changes, none elsewhere.
    fn sync_bars(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.upgrade() else { return };
        let wanted: Vec<DocumentId> = match &self.open {
            Some(open) => {
                let open = open.read(cx);
                open.functions().into_iter().chain(open.started_in).map(|function| DocumentId::function(open.key, function)).collect()
            }
            None => Vec::new(),
        };
        // "Patch 1": the tab counts the set's changes.
        if let Some(count) = self.open.as_ref().map(|open| open.read(cx).changes.len()) {
            bottom::set_tool_count(&session, Tool::Patch, Some(count), cx);
        }
        let bar = self.bar.clone();
        for panel in super::documents(&session, cx) {
            let id = panel.read(cx).id(cx);
            let ours = panel.read(cx).bar().is_some_and(|shown| bar.as_ref().is_some_and(|bar| shown.view.entity_id() == bar.entity_id()));
            match (&bar, wanted.contains(&id)) {
                (Some(bar), true) if !ours => panel
                    .update(cx, |panel, cx| panel.set_bar(Some(ContextBar { view: bar.clone().into(), replaces_breadcrumb: false }), cx)),
                (_, false) if ours || panel.read(cx).bar().is_some_and(|shown| shown.view.clone().downcast::<bar::PatchBar>().is_ok()) => {
                    panel.update(cx, |panel, cx| panel.set_bar(None, cx))
                }
                _ => {}
            }
        }
    }

    /// Run `f` in the project's window, after this update.
    fn with_window(&self, cx: &mut Context<Self>, f: impl FnOnce(Entity<BinarySession>, &mut Window, &mut App) + 'static) {
        let Some(session) = self.session.upgrade() else { return };
        let Some(workspace) = session.read(cx).workspace().upgrade() else { return };
        let Some(handle) = crate::projects::window_of(workspace.entity_id(), cx) else { return };
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| f(session, window, cx));
        });
    }
}

/// Where a set stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Saving {
    Idle,
    Writing,
    Saved(Written),
    Failed(SharedString),
}

/// One patch set being edited: its changes and their preview.
pub struct PatchSet {
    session: Entity<BinarySession>,
    patches: WeakEntity<Patches>,
    pub key: BinaryKey,
    client: Client,
    binary_id: String,
    pub name: SharedString,
    /// The function whose instruction started a set not saved yet.
    started_in: Option<u64>,
    /// The saved version; none before its first change is saved.
    pub summary: Option<SetSummary>,
    pub changes: Vec<Change>,
    pub preview: Option<Vec<Affected>>,
    pub previewing: bool,
    pub saving: Saving,
    /// The last edit's refusal.
    pub error: Option<SharedString>,
    tasks: Vec<Task<()>>,
}

impl PatchSet {
    #[allow(clippy::too_many_arguments)]
    fn new(
        session: Entity<BinarySession>,
        patches: WeakEntity<Patches>,
        key: BinaryKey,
        client: Client,
        binary_id: String,
        name: SharedString,
        started_in: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            session,
            patches,
            key,
            client,
            binary_id,
            name,
            started_in,
            summary: None,
            changes: Vec::new(),
            preview: None,
            previewing: false,
            saving: Saving::Idle,
            error: None,
            tasks: Vec::new(),
        };
        this.reload(cx);
        this
    }

    /// The functions its changes are in.
    pub fn functions(&self) -> Vec<u64> {
        let mut functions: Vec<u64> = self.changes.iter().filter_map(|change| change.function).collect();
        functions.dedup();
        functions
    }

    /// "draft · 1 change".
    pub fn state_words(&self) -> String {
        let state = match &self.saving {
            Saving::Saved(Written::Written { .. }) => "saved as a copy",
            _ => "draft",
        };
        format!("{state} · {}", model::count(self.changes.len(), "change"))
    }

    /// Read the set's changes and its preview again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let (client, executor) = (self.client.clone(), cx.background_executor().clone());
        let arguments = wire::patches_arguments(&self.binary_id, Some(&self.name));
        let preview_arguments = wire::preview_arguments(&self.binary_id, &self.name);
        self.previewing = true;
        self.tasks.push(cx.spawn(async move |this, cx| {
            let set = fetch::call(&client, "patches", arguments, &executor, |_| {}).await.ok().as_ref().and_then(wire::parse_set);
            let saved = set.is_some();
            let _ = this.update(cx, |this, cx| {
                if let Some((summary, changes)) = set {
                    this.summary = Some(summary);
                    this.changes = changes;
                }
                cx.notify();
            });
            let preview = match saved {
                true => fetch::call(&client, "patch_preview", preview_arguments, &executor, |_| {})
                    .await
                    .ok()
                    .map(|reply| wire::parse_preview(&reply)),
                false => None,
            };
            let _ = this.update(cx, |this, cx| {
                this.preview = preview;
                this.previewing = false;
                cx.notify();
            });
        }));
    }

    /// Save `op` as the set's next version.
    pub fn apply(&mut self, op: Op, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let request = Patch { binary_id: self.binary_id.clone(), set: self.name.to_string(), ops: vec![op], drop: false };
        self.call(request, cx)
    }

    /// Drop the whole set (its versions stay in the analysis' history).
    pub fn discard(&mut self, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        if self.summary.is_none() {
            let _ = self.patches.update(cx, |patches, cx| patches.close(cx));
            return Task::ready(Ok(()));
        }
        let request = Patch { binary_id: self.binary_id.clone(), set: self.name.to_string(), ops: Vec::new(), drop: true };
        let task = self.call(request, cx);
        let patches = self.patches.clone();
        cx.spawn(async move |_, cx| {
            task.await?;
            let _ = patches.update(cx, |patches, cx| patches.close(cx));
            Ok(())
        })
    }

    fn call(&mut self, request: Patch, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let client = self.client.clone();
        let (patches, key) = (self.patches.clone(), self.key);
        let drop = request.drop;
        cx.spawn(async move |this, cx| {
            // `applied` is an answer the settling call takes for a refusal: read it here.
            let reply = client
                .call("patch", request.arguments())
                .await
                .map_err(|error| SharedString::from(crate::binary::session::call_message(&error)))?;
            let result = match Patched::parse(&reply) {
                Patched::Applied { .. } | Patched::Unchanged => Ok(()),
                Patched::Rejected { reasons } => Err(SharedString::from(reasons.join(" "))),
            };
            let _ = this.update(cx, |this, cx| {
                this.error = result.as_ref().err().cloned();
                if result.is_ok() {
                    this.saving = Saving::Idle;
                    if !drop {
                        this.reload(cx);
                    }
                }
                cx.notify();
            });
            let _ = patches.update(cx, |patches, cx| patches.read_sets(key, cx));
            result
        })
    }

    /// Ask where to save the patched copy, then write it there: the
    /// engine writes it from its own copy of the original, fixes the
    /// format's checksum and refuses an existing file.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving == Saving::Writing || self.summary.is_none() {
            return;
        }
        let Some(binary) = self.session.read(cx).get(self.key) else { return };
        let root = self.session.read(cx).root(cx);
        let folder = binary.path.parent().map(PathBuf::from).unwrap_or_else(|| root.clone());
        let suggested = model::copy_name(&binary.name, &self.name);
        let picked = cx.prompt_for_new_path(&folder, Some(&suggested));
        let (binary_id, set) = (self.binary_id.clone(), self.name.to_string());
        self.tasks.push(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(out))) = picked.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.saving = Saving::Writing;
                cx.notify();
            });
            let write = dove_binary::Engine::global().write_patched_copy(Some(&root), &binary_id, &set, &out);
            let answer = write.await;
            let _ = this.update(cx, |this, cx| {
                this.saving = match answer {
                    Ok(reply) => match Written::parse(&reply) {
                        Written::Refused { reason, .. } if reason == "exists" => Saving::Failed(
                            format!("{} exists already. The copy never replaces a file: pick another name.", out.display()).into(),
                        ),
                        Written::Refused { message, .. } => Saving::Failed(message.into()),
                        written => Saving::Saved(written),
                    },
                    Err(error) => Saving::Failed(format!("{error:#}").into()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }
}
