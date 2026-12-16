//! The Types tab: Types | Classes.
//!
//! Types (B4, "Types: write C, see the code read better"): the types
//! stored for the active binary (`types`) in groups: YOURS (definitions
//! stated by you or an agent), APPLIED (the functions, parameters and
//! globals a type was applied to), FROM WINDOWS HEADERS (the platform's
//! built-in library, folded) and FROM A PDB (read from debug info, with
//! the link that loads it).
//!
//! Classes (B5, "C++ classes and their virtual tables"): `N CLASSES FROM
//! RTTI ⌄` (the ⌄ picks Objective-C or Swift metadata in a Mach-O image),
//! then the classes as a tree of bases and derived classes.

use std::collections::HashSet;

use dove_binary::{
    Client,
    wire::{
        Status,
        classes::{ClassPage, ClassRow, ClassSource, class_tree},
        types::{TypeFilter, TypeKind, TypePage, TypeRow, TypeSource, TypesQuery},
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::tooltip::{ManagedTooltipExt as _, Tooltip};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::{
    dropdown::{self, Item},
    fetch::{self, Source},
    paged::{Page, Paged},
    parts::{self, Needle, Notice},
};
use crate::{
    binary::{
        LoadDebugInfo,
        session::{BinaryKey, BinarySession, Place, SessionEvent},
    },
    kit::Control as _,
    panes::sidebar::parts::{skeleton_row, state_button, thousands},
    theme::{Tokens, tokens},
};

/// What the tab lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Show {
    #[default]
    Types,
    Classes,
}

/// The groups of the Types list, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Group {
    Yours,
    Applied,
    Platform,
    Debug,
}

/// The group a stored type belongs to (the platform's built-in types are
/// listed apart).
pub(super) fn group_of(row: &TypeRow) -> Group {
    match row.source {
        TypeSource::DebugInfo | TypeSource::DebugInfoForced => Group::Debug,
        TypeSource::Builtin => Group::Platform,
        _ if row.kind.is_definition() => Group::Yours,
        _ => Group::Applied,
    }
}

/// A group's header for a file in `format`.
pub(super) fn group_title(group: Group, format: &str) -> &'static str {
    match (group, format) {
        (Group::Yours, _) => "Yours",
        (Group::Applied, _) => "Applied",
        (Group::Platform, "PE") => "From Windows headers",
        (Group::Platform, "ELF") => "From Linux headers",
        (Group::Platform, "Mach-O") => "From Apple headers",
        (Group::Platform, _) => "Built-in",
        (Group::Debug, "PE") => "From a PDB",
        (Group::Debug, _) => "From debug info",
    }
}

/// The link under an empty debug group ("Load notepad.pdb to add its
/// types").
fn load_debug_text(file: &str, format: &str) -> String {
    match format {
        "PE" => {
            let stem = std::path::Path::new(file).file_stem().and_then(|stem| stem.to_str()).unwrap_or(file);
            format!("Load {stem}.pdb to add its types")
        }
        _ => "Load debug info to add its types".to_owned(),
    }
}

/// What a type row says after its name: an applied type's, or a
/// definition's size.
pub(super) fn type_detail(row: &TypeRow) -> Option<String> {
    match row.kind {
        TypeKind::Signature => {
            let decl = row.decl.as_deref()?;
            let returns = decl.split('(').next()?.trim();
            let returns = returns.rsplit_once(char::is_whitespace).map_or("", |(ty, _)| ty).trim();
            (!returns.is_empty()).then(|| format!("returns {}", dove_binary::wire::text::label(returns)))
        }
        TypeKind::Variable => {
            let ty = row.ty.as_deref()?;
            let name = row.variable.as_deref().unwrap_or(&row.name);
            Some(dove_binary::wire::text::label(&dove_binary::wire::types::declarator(ty, name)))
        }
        TypeKind::Global => row.ty.as_deref().map(dove_binary::wire::text::label),
        _ => row.size.map(dove_binary::wire::units::type_size_label),
    }
}

/// A line of the Types list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TypeLine {
    Header(Group),
    Stored(usize),
    Builtin(usize),
    /// The empty debug group's link.
    LoadDebug,
    /// The empty YOURS group's link to the Types document.
    WriteType,
}

/// One binary's types and classes.
struct Binary {
    id: String,
    client: Client,
    format: String,
    file: String,
    stored: Paged<TypeRow, usize>,
    /// The platform's built-in types: the first page gives the count; the
    /// rest are read when the group opens.
    builtin: Paged<TypeRow, usize>,
    classes: Paged<ClassRow, usize>,
    source: ClassSource,
    tree: Vec<(usize, usize)>,
    tree_rows: usize,
    open: HashSet<Group>,
    /// Classes whose derived classes are folded, by row.
    folded: HashSet<usize>,
    /// The tables without type information (found from code) are listed:
    /// they wait folded under one row after the classes.
    show_inferred: bool,
}

pub struct TypesTab {
    session: Entity<BinarySession>,
    filter: Entity<InputState>,
    filters: parts::FilterMemory<(BinaryKey, Show)>,
    regex: bool,
    show: Show,
    binaries: std::collections::HashMap<BinaryKey, Binary>,
    selected: Option<(Show, usize)>,
    scroll: ScrollHandle,
    menu: dropdown::Open,
    _subscriptions: Vec<Subscription>,
}

impl TypesTab {
    pub fn new(session: Entity<BinarySession>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter types"));
        let learn = crate::binary::learn::Learn::of(&session, cx);
        let subscriptions = vec![
            cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change | InputEvent::Focus | InputEvent::Blur) {
                    cx.notify();
                }
            }),
            // Types stated by you or an agent are annotations: Learn hears
            // every change to them.
            cx.observe(&learn, |this, _, cx| this.reload_types(cx)),
            cx.subscribe_in(&session, window, |this, _, event: &SessionEvent, window, cx| match *event {
                SessionEvent::Ready(_) | SessionEvent::Activated(_) => {
                    this.show_filter(window, cx);
                    this.ensure(cx);
                }
                SessionEvent::Closed(key) => {
                    this.binaries.remove(&key);
                    this.filters.forget(|(shown, _)| *shown == key);
                }
                _ => {}
            }),
        ];
        let mut this = Self {
            session,
            filter,
            filters: parts::FilterMemory::new(),
            regex: false,
            show: Show::Types,
            binaries: std::collections::HashMap::new(),
            selected: None,
            scroll: ScrollHandle::new(),
            menu: None,
            _subscriptions: subscriptions,
        };
        this.show_filter(window, cx);
        this.ensure(cx);
        this
    }

    /// Put the active binary's own filter of the shown list in the field.
    fn show_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.session.read(cx).active_key() {
            parts::show_filter(&mut self.filters, &self.filter, (key, self.show), window, cx);
        }
    }

    fn set_show(&mut self, show: Show, window: &mut Window, cx: &mut Context<Self>) {
        if self.show == show {
            return;
        }
        self.show = show;
        let placeholder = if show == Show::Types { "Filter types" } else { "Filter classes" };
        self.filter.update(cx, |filter, cx| filter.set_placeholder(placeholder, window, cx));
        self.show_filter(window, cx);
        self.ensure(cx);
    }

    /// Read the active binary's stored types again (an agent or the Types
    /// document changed them).
    fn reload_types(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.session.read(cx).active_key() else {
            return;
        };
        if let Some(binary) = self.binaries.get_mut(&key)
            && binary.stored.loaded
            && binary.stored.loading.is_none()
        {
            binary.stored = Paged::new(0);
            self.load_types(key, false, cx);
        }
    }

    /// Start reading the active binary's lists.
    fn ensure(&mut self, cx: &mut Context<Self>) {
        let Some(source) = Source::active(&self.session, cx) else {
            return;
        };
        let (format, file) = self
            .session
            .read(cx)
            .active()
            .map(|binary| (binary.facts.as_ref().map(|facts| facts.format.to_string()).unwrap_or_default(), binary.name.to_string()))
            .unwrap_or_default();
        self.binaries.entry(source.key).or_insert_with(|| Binary {
            id: source.id.clone(),
            client: source.client.clone(),
            format,
            file,
            stored: Paged::new(0),
            builtin: Paged::new(0),
            classes: Paged::new(0),
            source: ClassSource::Cpp,
            tree: Vec::new(),
            tree_rows: 0,
            show_inferred: false,
            open: [Group::Yours, Group::Applied].into_iter().collect(),
            folded: HashSet::new(),
        });
        match self.show {
            Show::Types => {
                self.load_types(source.key, false, cx);
                self.load_types(source.key, true, cx);
            }
            Show::Classes => self.load_classes(source.key, cx),
        }
        cx.notify();
    }

    /// Read the next page of the stored (or built-in) types; every stored
    /// page is read, built-in ones once their group is open.
    fn load_types(&mut self, key: BinaryKey, builtin: bool, cx: &mut Context<Self>) {
        let Some(binary) = self.binaries.get_mut(&key) else {
            return;
        };
        let paged = if builtin { &mut binary.builtin } else { &mut binary.stored };
        let Some(&offset) = paged.wants() else {
            return;
        };
        if builtin && offset > 0 && !binary.open.contains(&Group::Platform) {
            return;
        }
        let filter = if builtin { TypeFilter::Builtin } else { TypeFilter::All };
        let arguments = TypesQuery { filter, query: String::new() }.arguments(&binary.id, offset);
        let client = binary.client.clone();
        paged.loading = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let page = fetch::call(&client, "types", arguments, &executor, |_| {}).await.and_then(|reply| read_types(&reply));
            let _ = this.update(cx, |this, cx| {
                if let Some(binary) = this.binaries.get_mut(&key) {
                    let paged = if builtin { &mut binary.builtin } else { &mut binary.stored };
                    paged.receive(page, &offset);
                    // The next page follows as soon as this one lands.
                    this.load_types(key, builtin, cx);
                }
                cx.notify();
            });
        }));
    }

    /// Read every page of the classes of the binary's source.
    fn load_classes(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(binary) = self.binaries.get_mut(&key) else {
            return;
        };
        let Some(&offset) = binary.classes.wants() else {
            return;
        };
        let source = binary.source;
        let arguments = source.list_arguments(&binary.id, "", offset);
        let client = binary.client.clone();
        let tool = source.tool();
        binary.classes.loading = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let page = fetch::call(&client, tool, arguments, &executor, |_| {}).await.and_then(|reply| read_classes(source, &reply));
            let _ = this.update(cx, |this, cx| {
                if let Some(binary) = this.binaries.get_mut(&key).filter(|binary| binary.source == source) {
                    binary.classes.receive(page, &offset);
                    this.load_classes(key, cx);
                }
                cx.notify();
            });
        }));
    }

    fn set_source(&mut self, key: BinaryKey, source: ClassSource, cx: &mut Context<Self>) {
        if let Some(binary) = self.binaries.get_mut(&key)
            && binary.source != source
        {
            binary.source = source;
            binary.classes = Paged::new(0);
            binary.tree.clear();
            binary.tree_rows = 0;
            binary.folded.clear();
        }
        self.load_classes(key, cx);
        cx.notify();
    }

    fn toggle_group(&mut self, key: BinaryKey, group: Group, cx: &mut Context<Self>) {
        if let Some(binary) = self.binaries.get_mut(&key)
            && !binary.open.remove(&group)
        {
            binary.open.insert(group);
        }
        if group == Group::Platform {
            self.load_types(key, true, cx);
        }
        cx.notify();
    }

    fn toggle_class(&mut self, key: BinaryKey, row: usize, cx: &mut Context<Self>) {
        if let Some(binary) = self.binaries.get_mut(&key)
            && !binary.folded.remove(&row)
        {
            binary.folded.insert(row);
        }
        cx.notify();
    }

    fn go(&mut self, key: BinaryKey, selected: (Show, usize), place: Option<Place>, cx: &mut Context<Self>) {
        self.selected = Some(selected);
        if let Some(place) = place {
            self.session.update(cx, |session, cx| session.navigate(key, place, cx));
        }
        cx.notify();
    }

    fn open_source_menu(&mut self, key: BinaryKey, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(binary) = self.binaries.get(&key) else {
            return;
        };
        let sources: &[ClassSource] = if binary.format == "Mach-O" { &ClassSource::ALL } else { &[ClassSource::Cpp] };
        let this = cx.weak_entity();
        let items = sources
            .iter()
            .map(|&source| {
                let this = this.clone();
                Item::new(source_title(source)).checked(binary.source == source).on_select(move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.set_source(key, source, cx));
                })
            })
            .collect();
        let below = point(position.x - px(4.), position.y + px(10.));
        self.menu = Some(dropdown::open(|this: &mut Self| &mut this.menu, items, 220., below, window, cx));
        cx.notify();
    }

    /// The Types list's lines: each group's header, then its rows when open.
    fn type_lines(binary: &Binary, needle: &Needle) -> Vec<TypeLine> {
        let keep = |row: &TypeRow| needle.matches([row.display_name()]);
        let mut lines = Vec::new();
        for group in [Group::Yours, Group::Applied, Group::Platform, Group::Debug] {
            lines.push(TypeLine::Header(group));
            // Nothing declared yet: the link to write a type.
            if group == Group::Yours && binary.stored.loaded && !binary.stored.rows.iter().any(|row| group_of(row) == Group::Yours) {
                lines.push(TypeLine::WriteType);
                continue;
            }
            // No debug info yet: the link that loads it shows, open or not.
            if group == Group::Debug && binary.stored.loaded && !binary.stored.rows.iter().any(|row| group_of(row) == Group::Debug) {
                lines.push(TypeLine::LoadDebug);
                continue;
            }
            if !binary.open.contains(&group) {
                continue;
            }
            match group {
                Group::Platform => {
                    lines.extend(binary.builtin.rows.iter().enumerate().filter(|(_, row)| keep(row)).map(|(ix, _)| TypeLine::Builtin(ix)))
                }
                _ => lines.extend(
                    binary
                        .stored
                        .rows
                        .iter()
                        .enumerate()
                        .filter(|(_, row)| group_of(row) == group && keep(row))
                        .map(|(ix, _)| TypeLine::Stored(ix)),
                ),
            }
        }
        lines
    }

    fn group_count(binary: &Binary, group: Group) -> Option<usize> {
        match group {
            Group::Platform => binary.builtin.total,
            _ => binary.stored.loaded.then(|| binary.stored.rows.iter().filter(|row| group_of(row) == group).count()),
        }
    }

    fn render_type_line(
        &self,
        key: BinaryKey,
        binary: &Binary,
        line: TypeLine,
        ix: usize,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match line {
            TypeLine::Header(group) => {
                let open = binary.open.contains(&group);
                let count = Self::group_count(binary, group).map(thousands);
                h_flex()
                    .id(("binary-types-group", ix))
                    .control(accesskit::Role::Button, group_title(group, &binary.format), t)
                    .aria_expanded(open)
                    .flex_none()
                    .w_full()
                    .h(px(26.))
                    .pt(px(9.))
                    .pb(px(4.))
                    .px(px(14.))
                    .gap(px(5.))
                    .cursor_pointer()
                    .child(
                        Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                            .flex_none()
                            .size(px(if open { 10. } else { 9. }))
                            .text_color(t.text_muted),
                    )
                    .child(parts::caps(group_title(group, &binary.format), t))
                    .children(
                        count.map(|count| div().flex_none().text_size(px(10.5)).line_height(px(13.)).text_color(t.text_faint).child(count)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(key, group, cx)))
                    .into_any_element()
            }
            TypeLine::WriteType => div()
                .id("binary-types-write")
                .control(accesskit::Role::Link, "Write a type in C", t)
                .flex_none()
                .w_full()
                .h(px(16.))
                .pl(px(36.))
                .cursor_pointer()
                .text_size(px(11.5))
                .line_height(px(14.))
                .text_color(t.blue)
                .child("Write a type in C")
                .on_click(cx.listener(move |this, _, window, cx| crate::pages::binary::types::show(&this.session, key, None, window, cx)))
                .into_any_element(),
            TypeLine::LoadDebug => div()
                .id("binary-types-load-debug")
                .control(accesskit::Role::Link, load_debug_text(&binary.file, &binary.format), t)
                .flex_none()
                .w_full()
                .h(px(16.))
                .pl(px(36.))
                .cursor_pointer()
                .text_size(px(11.5))
                .line_height(px(14.))
                .text_color(t.blue)
                .child(load_debug_text(&binary.file, &binary.format))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(LoadDebugInfo), cx))
                .into_any_element(),
            TypeLine::Stored(row) | TypeLine::Builtin(row) => {
                let builtin = matches!(line, TypeLine::Builtin(_));
                let Some(row_data) = (if builtin { binary.builtin.rows.get(row) } else { binary.stored.rows.get(row) }) else {
                    return div().into_any_element();
                };
                let selected = !builtin && self.selected == Some((Show::Types, row));
                self.render_type(key, row_data, row, ix, selected, t, cx).into_any_element()
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_type(
        &self,
        key: BinaryKey,
        row: &TypeRow,
        row_ix: usize,
        ix: usize,
        selected: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (icon, size) = match row.kind {
            TypeKind::Struct | TypeKind::Union => (IconName::Braces, 10.),
            TypeKind::Enum => (IconName::ListFilter, 13.),
            TypeKind::Typedef => (IconName::Type, 13.),
            TypeKind::Signature | TypeKind::Variable => (IconName::SquareFunction, 13.),
            TypeKind::Global => (IconName::Hash, 13.),
            TypeKind::DebugFile | TypeKind::Other => (IconName::FileCode, 13.),
        };
        let place = match row.kind {
            TypeKind::Signature | TypeKind::Variable => row.address.map(|address| Place {
                function: Some(address),
                address: Some(address),
                name: (row.kind == TypeKind::Signature).then(|| row.display_name().to_owned().into()),
            }),
            TypeKind::Global => row.address.map(|address| Place {
                function: None,
                address: Some(address),
                name: Some(row.display_name().to_owned().into()),
            }),
            _ => None,
        };
        let definition = row.kind.is_definition();
        let name: AnyElement = match row.kind {
            // A global without a name is its address, in the mono font.
            TypeKind::Global if row.display_name().starts_with("0x") || row.display_name().starts_with("g_") => {
                parts::mono_cell(row.display_name().to_owned(), t.text, selected, t)
                    .text_size(px(12.5))
                    .line_height(px(17.))
                    .into_any_element()
            }
            _ => parts::name_cell(row.display_name().to_owned(), t.text, selected).into_any_element(),
        };
        let detail = type_detail(row);
        let name_for_doc = row.name.clone();
        let mine = row.source == TypeSource::Declared;
        let by_agent = row.by.as_deref() == Some("agent");
        let tooltip =
            format!("{}\n{} · {}", row.display_decl().map_or_else(|| row.c_text(), str::to_owned), row.source.label(), row.source.tip());
        parts::row_frame(("binary-type", ix), 0., selected, t)
            .control(accesskit::Role::ListItem, format!("{} {}", row.kind.label(), row.display_name()), t)
            .aria_selected(selected)
            .child(div().flex_none().w(px(13.)).flex().justify_center().child(Icon::new(icon).size(px(size)).text_color(t.text_muted)))
            .child(name)
            .when(!definition, |this| {
                this.children(detail.clone().map(|detail| {
                    div()
                        .flex_shrink(1.)
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .line_height(px(14.))
                        .text_color(t.text_faint)
                        .child(detail)
                }))
            })
            .child(div().flex_1())
            .when(definition && mine, |this| {
                this.child(Icon::new(IconName::Pencil).flex_none().size(px(10.)).text_color(if by_agent { t.pink } else { t.blue }))
            })
            .when(definition, |this| this.children(detail.map(|detail| parts::detail_cell(detail, t))))
            .when(row.source.warns(), |this| this.child(Icon::new(IconName::TriangleAlert).flex_none().size(px(11.)).text_color(t.yellow)))
            .managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                // A definition opens in the Types document; an applied type
                // goes to what it was applied to.
                if let Some(name) = definition.then(|| name_for_doc.clone()) {
                    this.selected = Some((Show::Types, row_ix));
                    crate::pages::binary::types::show(&this.session, key, Some(name), window, cx);
                    cx.notify();
                } else {
                    this.go(key, (Show::Types, row_ix), place.clone(), cx);
                }
            }))
    }

    /// The row the tables without type information fold under.
    fn render_inferred_group(&self, key: BinaryKey, count: usize, open: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let label = match count {
            1 => "1 table without type information".to_owned(),
            count => format!("{count} tables without type information"),
        };
        parts::row_frame("binary-class-inferred", 0., false, t)
            .gap(px(6.))
            .control(accesskit::Role::TreeItem, label.clone(), t)
            .aria_expanded(open)
            .child(
                div().flex_none().w(px(11.)).flex().justify_center().child(
                    Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(10.)).text_color(t.text_muted),
                ),
            )
            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(binary) = this.binaries.get_mut(&key) {
                    binary.show_inferred = !binary.show_inferred;
                }
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_class(&self, key: BinaryKey, binary: &Binary, entry: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(&(row_ix, depth)) = binary.tree.get(entry) else {
            return div().into_any_element();
        };
        let row = &binary.classes.rows[row_ix];
        let parent = binary.tree.get(entry + 1).is_some_and(|&(_, next)| next > depth);
        let folded = binary.folded.contains(&row_ix);
        let selected = self.selected == Some((Show::Classes, row_ix));
        let tooltip =
            [Some(row.summary()).filter(|summary| !summary.is_empty()), row.kind_text(), row.partial.then(|| "Read in part".to_owned())]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n");
        let class_name = row.name.clone();
        let toggle: AnyElement = if parent {
            div()
                .id(("binary-class-fold", entry))
                .flex_none()
                .w(px(11.))
                .flex()
                .justify_center()
                .child(
                    Icon::new(if folded { IconName::ChevronRight } else { IconName::ChevronDown })
                        .size(px(if folded { 10. } else { 11. }))
                        .text_color(t.text_muted),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_class(key, row_ix, cx);
                }))
                .into_any_element()
        } else {
            div().flex_none().w(px(12.)).into_any_element()
        };
        parts::row_frame(("binary-class", entry), 14. * depth.min(8) as f32, selected, t)
            .gap(px(6.))
            .control(accesskit::Role::TreeItem, row.display_name().to_owned(), t)
            .aria_level(depth + 1)
            .aria_selected(selected)
            .when(parent, |this| this.aria_expanded(!folded))
            .child(toggle)
            .child(Icon::new(IconName::Box).flex_none().size(px(13.)).text_color(t.text_muted))
            .child(parts::mono_cell(row.display_name().to_owned(), if row.inferred { t.text_secondary } else { t.text }, selected, t))
            .when(row.inferred, |this| this.child(Icon::new(IconName::CircleDashed).flex_none().size(px(10.)).text_color(t.text_muted)))
            .child(div().flex_1())
            .when(!tooltip.is_empty(), |this| this.managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)))
            .on_click(cx.listener(move |this, _, _, cx| {
                // The class opens in its own document (B5).
                this.selected = Some((Show::Classes, row_ix));
                crate::pages::binary::class::show(&this.session, key, &class_name, cx);
                cx.notify();
            }))
            .into_any_element()
    }
}

/// The class list's header for a source ("38 classes from RTTI").
fn source_title(source: ClassSource) -> &'static str {
    match source {
        ClassSource::Cpp => "Classes from RTTI",
        ClassSource::Objc => "Classes from Objective-C metadata",
        ClassSource::Swift => "Types from Swift metadata",
    }
}

/// The note under the classes.
fn class_note(source: ClassSource) -> &'static str {
    match source {
        ClassSource::Cpp => "Names come from the C++ type information in the file. Shapes and links are inferred.",
        ClassSource::Objc => "Names come from the Objective-C metadata in the file. Which functions are methods is inferred.",
        ClassSource::Swift => "Names come from the Swift metadata in the file. Which functions are methods is inferred.",
    }
}

/// The entries of `tree` left after folding: a folded class hides every
/// class under it.
pub(super) fn unfolded(tree: &[(usize, usize)], folded: &HashSet<usize>) -> Vec<usize> {
    let mut shown = Vec::with_capacity(tree.len());
    let mut hide_below: Option<usize> = None;
    for (entry, &(row, depth)) in tree.iter().enumerate() {
        if let Some(limit) = hide_below {
            if depth > limit {
                continue;
            }
            hide_below = None;
        }
        shown.push(entry);
        if folded.contains(&row) {
            hide_below = Some(depth);
        }
    }
    shown
}

fn read_types(reply: &Value) -> Result<Page<TypeRow, usize>, String> {
    let page = TypePage::parse(reply)?;
    let mut notes = Vec::new();
    notes.extend(page.skipped_note());
    notes.extend(page.message.clone());
    // An empty store answers not_found: an empty list.
    let status = if page.status == Status::NotFound { Status::Complete } else { page.status.clone() };
    Ok(Page { rows: page.rows, total: page.total, next: page.next_offset, status, notes })
}

fn read_classes(source: ClassSource, reply: &Value) -> Result<Page<ClassRow, usize>, String> {
    let page = ClassPage::parse(source, reply)?;
    let notes = [page.message].into_iter().flatten().collect();
    Ok(Page { rows: page.rows, total: page.total, next: page.next_offset, status: page.status, notes })
}

impl Render for TypesTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(key) = self.session.read(cx).active_key() else {
            return div().into_any_element();
        };
        let show = self.show;
        let this = cx.weak_entity();
        let options = [(Show::Types, SharedString::from("Types")), (Show::Classes, SharedString::from("Classes"))];
        let switch = h_flex().flex_none().w_full().py(px(6.)).px(px(10.)).child(parts::segments(
            "binary-types-show",
            &options,
            show,
            &t,
            move |show, window, cx| {
                let _ = this.update(cx, |this, cx| this.set_show(show, window, cx));
            },
        ));
        let focused = self.filter.read(cx).focus_handle(cx).is_focused(window);
        let regex = parts::regex_toggle(
            "binary-types-regex",
            self.regex,
            &t,
            cx.listener(|this, _, _, cx| {
                this.regex = !this.regex;
                cx.notify();
            }),
        );
        let field = parts::filter_field(&self.filter, focused, Some(regex), &t);
        let needle = Needle::new(&self.filter.read(cx).value(), self.regex);
        if let Some(binary) = self.binaries.get_mut(&key)
            && binary.tree_rows != binary.classes.rows.len()
        {
            binary.tree = class_tree(&binary.classes.rows);
            binary.tree_rows = binary.classes.rows.len();
        }
        let Some(binary) = self.binaries.get(&key) else {
            return v_flex().size_full().child(switch).child(field).into_any_element();
        };
        let paged_state = match show {
            Show::Types => (binary.stored.error.clone(), binary.stored.preparing.clone(), binary.stored.loaded),
            Show::Classes => (binary.classes.error.clone(), binary.classes.preparing.clone(), binary.classes.loaded),
        };
        let notice = match (&paged_state.0, &paged_state.1, &needle) {
            (_, _, Needle::Invalid(message)) => Some(parts::notice("binary-types-notice", Notice::Failed(message.clone()), &t)),
            (Some(error), _, _) => Some(parts::notice("binary-types-notice", Notice::Failed(error.clone()), &t)),
            (None, Some(preparing), _) => {
                Some(parts::notice("binary-types-notice", Notice::Preparing(fetch::preparing_text(Some(preparing), "the types")), &t))
            }
            _ => None,
        };
        let failed = paged_state.0.is_some();
        let body: Vec<AnyElement> = match show {
            Show::Types => {
                if !paged_state.2 && !failed {
                    (0..4)
                        .map(|ix| {
                            skeleton_row(("binary-type-skeleton", ix), 0., 100. + 11. * (ix % 3) as f32, 0x0f, &t, cx).into_any_element()
                        })
                        .collect()
                } else {
                    let lines = Self::type_lines(binary, &needle);
                    lines.into_iter().enumerate().map(|(ix, line)| self.render_type_line(key, binary, line, ix, &t, cx)).collect()
                }
            }
            Show::Classes => {
                // Classes from type information; the tables found from code
                // without it wait folded under one row after them.
                let (known, inferred): (Vec<usize>, Vec<usize>) = unfolded(&binary.tree, &binary.folded)
                    .into_iter()
                    .filter(|&entry| needle.is_empty() || needle.matches([binary.classes.rows[binary.tree[entry].0].display_name()]))
                    .partition(|&entry| !binary.classes.rows[binary.tree[entry].0].inferred);
                let mut body: Vec<AnyElement> = known.into_iter().map(|entry| self.render_class(key, binary, entry, &t, cx)).collect();
                if !inferred.is_empty() {
                    body.push(self.render_inferred_group(key, inferred.len(), binary.show_inferred, &t, cx));
                    if binary.show_inferred {
                        body.extend(inferred.into_iter().map(|entry| self.render_class(key, binary, entry, &t, cx)));
                    }
                }
                body
            }
        };
        let class_header = (show == Show::Classes).then(|| {
            let total = binary.classes.rows.iter().filter(|row| !row.inferred).count();
            let label = format!("{} {}", thousands(total), source_title(binary.source).to_lowercase());
            parts::list_header(
                parts::header_menu(label, None, &t)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| this.open_source_menu(key, event.position, window, cx)),
                    )
                    .into_any_element(),
                None,
                &t,
            )
        });
        let note = (show == Show::Classes && binary.classes.loaded).then(|| {
            let text = if binary.classes.rows.is_empty() {
                binary.classes.notes.first().cloned().unwrap_or_else(|| "No classes in this file.".to_owned())
            } else {
                class_note(binary.source).to_owned()
            };
            parts::footnote(text, 12., &t)
        });
        let menu = self.menu.as_ref().map(|(menu, _)| dropdown::overlay(menu, cx));
        v_flex()
            .id("binary-types-tab")
            .size_full()
            .child(switch)
            .child(field)
            .children(notice)
            .when(failed, |this| {
                this.child(div().px(px(10.)).pb(px(6.)).child(state_button(
                    "binary-types-retry",
                    Some(IconName::RotateCcw),
                    "Try again",
                    &t,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(binary) = this.binaries.get_mut(&key) {
                            binary.stored.error = None;
                            binary.classes.error = None;
                        }
                        this.ensure(cx);
                    }),
                )))
            })
            .children(class_header)
            .child(
                div().id("binary-types-list").flex_1().min_h_0().w_full().overflow_y_scroll().track_scroll(&self.scroll).child(
                    v_flex()
                        .w_full()
                        .when(show == Show::Classes, |this| this.px(px(6.)).gap(px(1.)))
                        .when(show == Show::Types, |this| this.child(div()))
                        .children(body)
                        .children(note),
                ),
            )
            .children(menu)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    fn row(value: Value) -> TypeRow {
        TypeRow::parse(&value).unwrap()
    }

    #[test]
    fn types_fall_in_the_designs_groups() {
        let mine = row(json!({"kind": "struct", "name": "FILE_STATE", "size": 536, "source": "declared", "by": "user"}));
        let applied = row(
            json!({"kind": "function_signature", "key": "0x14000ca10", "name": "detect_encoding", "decl": "ENCODING detect_encoding(FILE_STATE *p)", "source": "declared"}),
        );
        let global = row(json!({"kind": "global", "key": "0x140035638", "type": "ENCODING", "source": "declared"}));
        let pdb = row(json!({"kind": "struct", "name": "_IMAGE_DOS_HEADER", "source": "debug_info"}));
        assert_eq!(group_of(&mine), Group::Yours);
        assert_eq!(group_of(&applied), Group::Applied);
        assert_eq!(group_of(&global), Group::Applied);
        assert_eq!(group_of(&pdb), Group::Debug);
        assert_eq!(type_detail(&mine).as_deref(), Some("536 B"));
        assert_eq!(type_detail(&applied).as_deref(), Some("returns ENCODING"));
        assert_eq!(type_detail(&global).as_deref(), Some("ENCODING"));
        assert_eq!(group_title(Group::Platform, "PE"), "From Windows headers");
        assert_eq!(group_title(Group::Debug, "PE"), "From a PDB");
        assert_eq!(load_debug_text("notes.exe", "PE"), "Load notes.pdb to add its types");
    }

    #[test]
    fn a_folded_class_hides_what_derives_from_it() {
        // std::exception > std::bad_alloc > std::bad_array_new_length,
        // std::exception > std::bad_cast, then type_info.
        let tree = [(0, 0), (1, 1), (2, 2), (3, 1), (4, 0)];
        assert_eq!(unfolded(&tree, &HashSet::new()), [0, 1, 2, 3, 4]);
        assert_eq!(unfolded(&tree, &[1].into_iter().collect()), [0, 1, 3, 4]);
        assert_eq!(unfolded(&tree, &[0].into_iter().collect()), [0, 4]);
    }
}
