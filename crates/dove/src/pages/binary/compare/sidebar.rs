//! The sidebar while two builds are compared (frame C1, "Sidebar ·
//! Binary" under its tabs): the two files, how many functions were matched
//! and how fast, the Changed · Added · Removed segments, the three lists
//! (a changed function with its similarity, an added one "new", a removed
//! one "gone"), and the note that every match is inferred.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    comparison::{Comparison, Kind, Load},
    model,
};
use crate::{
    binary::learn::Learn,
    kit::spinner,
    pages::binary::{code::fetch, sidebar::parts},
    theme::{Tokens, tokens},
};

const HINT: &str =
    "Functions are matched by their shape, not their address. Every match is inferred; the bytes on each side are read from the files.";

pub struct CompareSidebar {
    comparison: Entity<Comparison>,
    learn: Entity<Learn>,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl CompareSidebar {
    pub fn new(comparison: Entity<Comparison>, cx: &mut Context<Self>) -> Self {
        let session = comparison.read(cx).session().clone();
        let learn = Learn::of(&session, cx);
        let subscriptions = vec![cx.observe(&comparison, |_, _, cx| cx.notify()), cx.observe(&learn, |_, _, cx| cx.notify())];
        Self { comparison, learn, scroll: ScrollHandle::new(), _subscriptions: subscriptions }
    }

    /// The two files: the older above, the newer below with "newer".
    fn render_pair(comparison: &Comparison, t: &Tokens) -> Div {
        let file = |name: SharedString, newer: bool| {
            let icon = crate::panes::file_icon(std::path::Path::new(name.as_ref()), t.text_muted, t).flex_none().size(px(14.));
            h_flex()
                .gap(px(7.))
                .child(icon)
                .child(
                    div()
                        .flex_shrink(1.)
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.5))
                        .line_height(px(15.))
                        .when(newer, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!newer, |this| this.text_color(t.text_secondary))
                        .child(name),
                )
                .when(newer, |this| {
                    this.child(div().flex_none().text_size(px(11.)).line_height(px(13.)).text_color(t.text_muted).child("newer"))
                })
        };
        div().flex_none().w_full().px(px(6.)).child(
            v_flex()
                .w_full()
                .gap(px(2.))
                .px(px(8.))
                .py(px(6.))
                .rounded(px(7.))
                .bg(t.veil(0x0d))
                .child(file(comparison.old.name.clone(), false))
                .child(file(comparison.new.name.clone(), true)),
        )
    }

    fn render_list(&self, comparison: &Comparison, kind: Kind, t: &Tokens, cx: &App) -> Vec<AnyElement> {
        let count = comparison.count(kind);
        let label = match kind {
            Kind::Changed => "Changed",
            Kind::Added => "Added",
            Kind::Removed => "Removed",
        };
        let folded = comparison.folded.contains(&kind);
        let entity = self.comparison.clone();
        let head = parts::header_menu(label, Some(count.to_string()), t)
            .on_click(move |_, _, cx| entity.update(cx, |comparison, cx| comparison.toggle_fold(kind, cx)))
            .into_any_element();
        let mut out = vec![parts::list_header(head, (kind == Kind::Changed).then_some("Similar"), t).into_any_element()];
        if folded || count == 0 {
            return out;
        }
        let learn = self.learn.read(cx);
        let rows = (0..count).map(|index| {
            let selected = comparison.selected == Some((kind, index));
            let (name, right, bar, pencil) = match kind {
                Kind::Changed => {
                    let pair = &comparison.changed[index];
                    let pencil = comparison.new.key.is_some_and(|key| learn.changed_by_agent(key, pair.new.address))
                        || comparison.old.key.is_some_and(|key| learn.changed_by_agent(key, pair.old.address));
                    (comparison.name(true, &pair.new), format!("{}%", pair.percent()), t.yellow, pencil)
                }
                Kind::Added => {
                    let function = &comparison.added[index];
                    let pencil = comparison.new.key.is_some_and(|key| learn.changed_by_agent(key, function.address));
                    (comparison.name(true, function), "new".to_owned(), t.green, pencil)
                }
                Kind::Removed => {
                    let function = &comparison.removed[index];
                    let pencil = comparison.old.key.is_some_and(|key| learn.changed_by_agent(key, function.address));
                    (comparison.name(false, function), "gone".to_owned(), t.red, pencil)
                }
            };
            let entity = self.comparison.clone();
            parts::row_frame(SharedString::from(format!("binary-compare-{label}-{index}")), 0., selected, t)
                .child(div().flex_none().w(px(3.)).h(px(14.)).rounded(px(2.)).bg(bar))
                .child(parts::name_cell(name, if selected { t.text } else { t.text_secondary }, selected))
                .when(pencil, |this| this.child(Icon::new(IconName::Pencil).flex_none().size(px(9.53)).text_color(t.pink)))
                .child(div().flex_1())
                .child(parts::count_cell(right, t))
                .on_click(move |_, _, cx| entity.update(cx, |comparison, cx| comparison.select(kind, index, cx)))
                .into_any_element()
        });
        out.push(v_flex().flex_none().w_full().px(px(6.)).gap(px(parts::ROW_GAP)).children(rows).into_any_element());
        out
    }
}

impl Render for CompareSidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let comparison = self.comparison.clone();
        let comparison = comparison.read(cx);
        let mut body = v_flex().id("binary-compare-sidebar").size_full().overflow_y_scroll().track_scroll(&self.scroll).pb(px(12.));
        body = body.child(Self::render_pair(comparison, &t));
        match &comparison.load {
            Load::Opening(preparing) => {
                let text = fetch::preparing_label(preparing.as_ref()).unwrap_or_else(|| "Matching the functions…".to_owned());
                body = body.child(parts::status_line(Some(spinner(12., t.text_muted).into_any_element()), text, &t));
            }
            Load::Failed(message) => {
                body = body.child(parts::notice("binary-compare-failed", parts::Notice::Failed(message.to_string()), &t).mt(px(6.)));
            }
            Load::Ready => {
                let matched = comparison.counts.map_or(0, |counts| counts.matched);
                let icon = parts::status_icon(IconName::ArrowLeftRight, 12., t.text_muted);
                body = body.child(parts::status_line(Some(icon), model::matched_line(matched, comparison.elapsed.as_secs_f32()), &t));
                let chosen = comparison.selected.map_or(Kind::Changed, |(kind, _)| kind);
                let options: Vec<(Kind, SharedString)> = Kind::ALL
                    .into_iter()
                    .map(|kind| {
                        let label = match kind {
                            Kind::Changed => "Changed",
                            Kind::Added => "Added",
                            Kind::Removed => "Removed",
                        };
                        (kind, format!("{label} {}", comparison.count(kind)).into())
                    })
                    .collect();
                let entity = self.comparison.clone();
                let segments = parts::segments("binary-compare-kinds", &options, chosen, &t, move |kind, _, cx| {
                    entity.update(cx, |comparison, cx| {
                        comparison.folded.remove(&kind);
                        comparison.select(kind, 0, cx);
                    })
                });
                body = body.child(div().flex_none().w_full().px(px(10.)).pb(px(6.)).child(segments));
                for kind in Kind::ALL {
                    body = body.children(self.render_list(comparison, kind, &t, cx));
                }
                body = body.child(parts::footnote(HINT, 12., &t));
            }
        }
        body
    }
}
