//! The bottom panel's Call tree: who calls the function in front and what
//! it calls, as a tree in Dove's style. Each function opens one level
//! further (its own callers, or its own callees) when its chevron is
//! clicked; a name goes there. A function already on its branch doesn't
//! open again (recursion).

use std::collections::{HashMap, HashSet};

use dove_binary::wire::{
    BinaryRef,
    calls::{CallDirection, CallPage, CallRow},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    binary::session::{BinaryKey, BinarySession, Place, SessionEvent},
    kit,
    theme::{Tokens, tokens},
};

const ROW: f32 = 24.;
const INDENT: f32 = 14.;

/// A node of the tree: which side, and the functions from the root down
/// to it (empty for the root).
type NodeKey = (CallDirection, Vec<u64>);

/// What was read under one node.
#[derive(Clone, Debug, PartialEq)]
enum Load {
    Loading,
    Read { rows: Vec<CallRow>, total: Option<usize> },
    Failed(SharedString),
}

/// One line of the flattened tree.
#[derive(Clone, Debug, PartialEq)]
enum Line {
    /// "Callers 3", "Calls 6".
    Side(CallDirection, Option<usize>),
    Row {
        key: NodeKey,
        depth: usize,
        row: CallRow,
        open: bool,
        opens: bool,
    },
    Loading(usize),
    Failed(usize, SharedString),
    /// "12 more not shown".
    More(usize, usize),
    Empty(usize, CallDirection),
}

pub struct CallTreeView {
    session: Entity<BinarySession>,
    /// The function in front: binary, start, name.
    root: Option<(BinaryKey, u64, Option<SharedString>)>,
    loads: HashMap<NodeKey, Load>,
    open: HashSet<NodeKey>,
    tasks: HashMap<NodeKey, Task<()>>,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

impl CallTreeView {
    pub fn new(session: Entity<BinarySession>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&session, |this, _, event: &SessionEvent, cx| {
            if !matches!(event, SessionEvent::Selected(_)) {
                this.follow(cx);
            }
        });
        let mut this = Self {
            session,
            root: None,
            loads: HashMap::new(),
            open: HashSet::new(),
            tasks: HashMap::new(),
            scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
        };
        this.follow(cx);
        this
    }

    /// Root the tree at the active binary's function.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let root = self.session.read(cx).active().filter(|binary| binary.is_ready()).and_then(|binary| {
            let place = binary.place.as_ref()?;
            Some((binary.key, place.function?, place.name.clone()))
        });
        if root.as_ref().map(|(key, address, _)| (*key, *address)) == self.root.as_ref().map(|(key, address, _)| (*key, *address)) {
            return;
        }
        self.root = root;
        self.loads.clear();
        self.open.clear();
        self.tasks.clear();
        if self.root.is_some() {
            for direction in CallDirection::ALL {
                self.fetch((direction, Vec::new()), cx);
            }
        }
        cx.notify();
    }

    fn fetch(&mut self, node: NodeKey, cx: &mut Context<Self>) {
        let Some((key, root, _)) = self.root.clone() else {
            return;
        };
        let Some((client, id)) =
            self.session.read(cx).get(key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?)))
        else {
            return;
        };
        let (direction, path) = node.clone();
        let address = path.last().copied().unwrap_or(root);
        let arguments = direction.arguments(&BinaryRef::Id(id), address, 0);
        self.loads.insert(node.clone(), Load::Loading);
        let task_node = node.clone();
        let task = cx.spawn(async move |this, cx| {
            let reply = client.call(direction.tool(), arguments).await;
            let load = match reply {
                Ok(reply) => match CallPage::parse(&reply, direction) {
                    Ok(page) => match page.message {
                        Some(message) if page.rows.is_empty() => Load::Failed(message.into()),
                        _ => Load::Read { total: page.total.or(page.next_offset.is_none().then_some(page.rows.len())), rows: page.rows },
                    },
                    Err(message) => Load::Failed(message.into()),
                },
                Err(error) => Load::Failed(crate::binary::session::call_message(&error).into()),
            };
            let _ = this.update(cx, |this, cx| {
                this.loads.insert(task_node.clone(), load);
                this.tasks.remove(&task_node);
                cx.notify();
            });
        });
        self.tasks.insert(node, task);
    }

    fn toggle(&mut self, node: NodeKey, cx: &mut Context<Self>) {
        if !self.open.remove(&node) {
            if !self.loads.contains_key(&node) {
                self.fetch(node.clone(), cx);
            }
            self.open.insert(node);
        }
        cx.notify();
    }

    fn go(&mut self, row: &CallRow, cx: &mut Context<Self>) {
        let (Some((key, _, _)), Some(address)) = (self.root.as_ref(), row.address.filter(|_| row.navigable)) else {
            return;
        };
        let place = Place { function: Some(address), address: Some(address), name: Some(row.title().into()) };
        let key = *key;
        self.session.update(cx, |session, cx| session.navigate(key, place, cx));
    }

    fn lines(&self) -> Vec<Line> {
        flatten(&self.loads, &self.open)
    }

    fn render_line(&self, ix: usize, line: &Line, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let pad = |depth: usize| px(8. + INDENT * depth as f32);
        let base = || h_flex().id(("binary-call-tree", ix)).h(px(ROW)).w_full().gap(px(7.)).pr(px(8.)).rounded(px(5.)).items_center();
        match line {
            Line::Side(direction, count) => base()
                .pl(pad(0))
                .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(side_label(*direction)))
                .children(count.map(|count| div().text_size(px(11.5)).text_color(t.text_muted).child(count.to_string())))
                .into_any_element(),
            Line::Loading(depth) => base()
                .pl(pad(*depth))
                .child(kit::spinner(11., t.text_muted))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child("Reading…"))
                .into_any_element(),
            Line::Failed(depth, message) => base()
                .pl(pad(*depth))
                .child(div().text_size(px(12.)).text_color(t.danger).truncate().child(message.clone()))
                .into_any_element(),
            Line::More(depth, more) => base()
                .pl(pad(*depth))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("{more} more not shown")))
                .into_any_element(),
            Line::Empty(depth, direction) => base()
                .pl(pad(*depth))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(match direction {
                    CallDirection::Callers => "Nothing calls it directly.",
                    CallDirection::Callees => "It calls nothing directly.",
                }))
                .into_any_element(),
            Line::Row { key, depth, row, open, opens } => {
                let chevron = div().flex().flex_none().items_center().justify_center().size(px(12.)).when(*opens, |this| {
                    this.child(
                        Icon::new(if *open { IconName::ChevronDown } else { IconName::ChevronRight })
                            .size(px(12.))
                            .text_color(t.text_muted),
                    )
                });
                let icon = if row.import { IconName::Import } else { IconName::SquareFunction };
                let title = row.title();
                let named = !super::references::rows::is_generated(&title);
                let sites = match row.call_site_count {
                    0 | 1 => "1 site".to_owned(),
                    count => format!("{count} sites"),
                };
                let (toggle_key, go_row) = (key.clone(), row.clone());
                base()
                    .pl(pad(*depth))
                    .cursor_pointer()
                    .hover(|style| style.bg(t.veil(0x0a)))
                    .child(div().id(("binary-call-tree-chevron", ix)).child(chevron).when(*opens, |this| {
                        this.on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle(toggle_key.clone(), cx);
                        }))
                    }))
                    .child(Icon::new(icon).size(px(13.)).flex_none().text_color(t.text_muted))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(if named { t.syntax.function } else { t.text_secondary })
                            .child(title),
                    )
                    .when(row.import, |this| this.child(super::references::rows::tag("import", t)))
                    .child(div().flex_1())
                    .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(sites))
                    .on_click(cx.listener(move |this, _, _, cx| this.go(&go_row, cx)))
                    .into_any_element()
            }
        }
    }
}

fn side_label(direction: CallDirection) -> &'static str {
    match direction {
        CallDirection::Callers => "Called by",
        CallDirection::Callees => "Calls",
    }
}

/// The tree's lines: each side under its title, each open node's rows
/// under it.
fn flatten(loads: &HashMap<NodeKey, Load>, open: &HashSet<NodeKey>) -> Vec<Line> {
    let mut lines = Vec::new();
    for direction in CallDirection::ALL {
        let root = (direction, Vec::new());
        let count = match loads.get(&root) {
            Some(Load::Read { rows, total }) => Some(total.unwrap_or(rows.len())),
            _ => None,
        };
        lines.push(Line::Side(direction, count));
        children(&root, 1, loads, open, &mut lines);
    }
    lines
}

fn children(node: &NodeKey, depth: usize, loads: &HashMap<NodeKey, Load>, open: &HashSet<NodeKey>, lines: &mut Vec<Line>) {
    let (direction, path) = node;
    match loads.get(node) {
        None => {}
        Some(Load::Loading) => lines.push(Line::Loading(depth)),
        Some(Load::Failed(message)) => lines.push(Line::Failed(depth, message.clone())),
        Some(Load::Read { rows, total }) => {
            if rows.is_empty() {
                lines.push(Line::Empty(depth, *direction));
            }
            for row in rows {
                let address = row.address.filter(|_| row.navigable);
                // A function already on this branch would open forever.
                let opens = address.is_some_and(|address| !path.contains(&address));
                let key = (*direction, address.map(|address| [path.as_slice(), &[address]].concat()).unwrap_or_default());
                let is_open = opens && open.contains(&key);
                lines.push(Line::Row { key: key.clone(), depth, row: row.clone(), open: is_open, opens });
                if is_open {
                    children(&key, depth + 1, loads, open, lines);
                }
            }
            if let Some(more) = total.and_then(|total| total.checked_sub(rows.len())).filter(|more| *more > 0) {
                lines.push(Line::More(depth, more));
            }
        }
    }
}

impl Render for CallTreeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if let Some(state) = super::binary_state("binary-call-tree-state", &self.session, &t, cx) {
            return state.into_any_element();
        }
        if self.root.is_none() {
            return super::empty_state(
                "binary-call-tree-state",
                IconName::ListTree,
                "No function in front".into(),
                "Open a function to see who calls it and what it calls.".into(),
                &t,
            )
            .into_any_element();
        }
        let count = self.lines().len();
        v_flex()
            .id("binary-call-tree")
            .size_full()
            .py(px(6.))
            .px(px(8.))
            .child(
                uniform_list("binary-call-tree-rows", count, {
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let t = tokens(cx);
                        let lines = this.lines();
                        range.filter_map(|ix| lines.get(ix).map(|line| this.render_line(ix, line, &t, cx))).collect::<Vec<_>>()
                    })
                })
                .flex_1()
                .track_scroll(&self.scroll),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn row(address: u64) -> CallRow {
        CallRow { address: Some(address), navigable: true, call_site_count: 1, call_sites: vec![address + 1], ..CallRow::default() }
    }

    #[test]
    fn open_nodes_list_their_calls_and_a_cycle_stays_shut() {
        let mut loads = HashMap::new();
        loads.insert((CallDirection::Callers, vec![]), Load::Read { rows: vec![row(0x10)], total: Some(1) });
        loads.insert((CallDirection::Callees, vec![]), Load::Read { rows: vec![row(0x20), row(0x30)], total: Some(5) });
        loads.insert((CallDirection::Callees, vec![0x20]), Load::Read { rows: vec![row(0x20)], total: None });
        let mut open = HashSet::new();
        open.insert((CallDirection::Callees, vec![0x20]));
        let lines = flatten(&loads, &open);
        assert_eq!(lines[0], Line::Side(CallDirection::Callers, Some(1)));
        assert!(matches!(&lines[1], Line::Row { depth: 1, open: false, opens: true, .. }));
        assert_eq!(lines[2], Line::Side(CallDirection::Callees, Some(5)));
        assert!(matches!(&lines[3], Line::Row { depth: 1, open: true, .. }));
        // 0x20 calls itself: listed, but it doesn't open again.
        assert!(matches!(&lines[4], Line::Row { depth: 2, opens: false, .. }));
        assert!(matches!(&lines[5], Line::Row { depth: 1, .. }));
        assert_eq!(lines[6], Line::More(1, 3), "the rest the page didn't list");
        assert_eq!(lines.len(), 7);
    }
}
