//! The left panel's Flow tab (sheet 156515, "A flow's own limit"): the
//! flow's name, its limit per run (with what runs typically cost), what
//! happens when a run reaches it, what starts it, and where it's saved.

use dove_flow::model::{OnBudget, TalkMode};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::*;

use super::{
    STARTS,
    doc::{DocEvent, FlowDoc, Place},
    inspector::step_money,
    start_index, ui,
};
use crate::theme::tokens;

pub struct FlowTab {
    doc: Entity<FlowDoc>,
    name: Entity<InputState>,
    /// What runs of this flow cost: typical (the median) and the highest.
    costs: Option<(f64, f64)>,
    _load: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// The median and the highest of `costs` (`None` for none).
pub fn typical(mut costs: Vec<f64>) -> Option<(f64, f64)> {
    if costs.is_empty() {
        return None;
    }
    costs.sort_by(f64::total_cmp);
    Some((costs[costs.len() / 2], costs[costs.len() - 1]))
}

impl FlowTab {
    pub fn new(doc: Entity<FlowDoc>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let value = doc.read(cx).flow().name.clone();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name").default_value(value));
        let subscriptions = vec![
            cx.subscribe(&name, |this: &mut Self, name, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = name.read(cx).value().to_string();
                    this.doc.update(cx, |doc, cx| doc.update_meta(Some("name"), |meta| meta.name = text, cx));
                }
            }),
            cx.subscribe_in(&doc, window, |this, doc, event: &DocEvent, window, cx| {
                if matches!(event, DocEvent::Changed) {
                    let value = doc.read(cx).flow().name.clone();
                    let focused = Focusable::focus_handle(this.name.read(cx), cx).is_focused(window);
                    if !focused && this.name.read(cx).value().as_ref() != value {
                        this.name.update(cx, |name, cx| name.set_value(value, window, cx));
                    }
                }
                cx.notify();
            }),
        ];
        let flow = doc.read(cx).flow().id.clone();
        let load = cx.spawn(async move |this, cx| {
            let costs = cx
                .background_executor()
                .spawn(async move {
                    let now = chrono::Utc::now().timestamp_millis();
                    let runs = crate::flow_runs::store().map(|store| store.list(&flow, now)).unwrap_or_default();
                    typical(runs.iter().filter(|run| !run.head.try_run && run.ended()).map(|run| run.cost()).collect())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.costs = costs;
                cx.notify();
            });
        });
        Self { doc, name, costs: None, _load: load, _subscriptions: subscriptions }
    }
}

impl Render for FlowTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let doc = self.doc.read(cx);
        let flow = doc.flow();
        let budget = flow.limits.budget;
        let on_budget = flow.limits.on_budget;
        let talk = flow.talk;
        let start = flow.graph.nodes.iter().find_map(|node| start_index(&node.kind)).unwrap_or(0);
        let saved_in = match doc.place() {
            Some(Place::Project(path)) => {
                let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                format!(".dove/flows/{file}, with git")
            }
            Some(Place::User(_)) => "Your flows, on this computer".to_owned(),
            None => "Not saved yet".to_owned(),
        };
        let label = |text: &'static str| div().text_size(px(11.5)).text_color(t.text_secondary).child(text);
        let doc_entity = self.doc.clone();
        let step = move |up: bool, _: &mut Window, cx: &mut App| {
            let next = step_money(budget, up);
            doc_entity.update(cx, |doc, cx| doc.update_meta(None, |meta| meta.limits.budget = next, cx));
        };
        let typical_line = match self.costs {
            Some((typical, highest)) => format!("Typical run: {}. The highest was {}.", ui::money(typical), ui::money(highest)),
            None => format!("No runs yet. About {} a run, by its models.", ui::money(super::models::run_cost(flow))),
        };
        let reached = {
            let doc = self.doc.clone();
            ui::select("flow-on-budget", if on_budget == OnBudget::Stop { "Stop the run" } else { "Pause and ask me" }, None, &t).on_click(
                move |event, window, cx| {
                    let items = [(OnBudget::Pause, "Pause and ask me"), (OnBudget::Stop, "Stop the run")]
                        .into_iter()
                        .map(|(choice, label)| {
                            let doc = doc.clone();
                            crate::kit::MenuItem::new(label).checked(choice == on_budget).on_select(move |_, cx| {
                                doc.update(cx, |doc, cx| doc.update_meta(None, |meta| meta.limits.on_budget = choice, cx));
                            })
                        })
                        .collect();
                    super::open_menu(items, event.position(), 200., window, cx);
                },
            )
        };
        let talk_mode = {
            let doc = self.doc.clone();
            ui::options("flow-talk-mode", &["Wired", "Open"], usize::from(talk == TalkMode::Open), &t, move |ix, _, cx| {
                let next = if ix == 1 { TalkMode::Open } else { TalkMode::Wired };
                doc.update(cx, |doc, cx| doc.update_meta(None, |meta| meta.talk = next, cx));
            })
        };
        let talk_note = match talk {
            TalkMode::Wired => "Only parent/child and Can talk wires can message each other.",
            TalkMode::Open => "Every agent in the run can message every other.",
        };
        let starts = ui::select("flow-tab-starts", STARTS[start].2, None, &t).on_click(move |event, window, cx| {
            let items = STARTS
                .iter()
                .enumerate()
                .map(|(ix, (_, _, label))| {
                    crate::kit::MenuItem::new(*label).checked(ix == start).on_select(move |_, cx| {
                        if let Some(editor) = cx.try_global::<super::Current>().and_then(|current| current.0.upgrade()) {
                            editor.update(cx, |editor, cx| editor.set_start(ix, cx));
                        }
                    })
                })
                .collect();
            super::open_menu(items, event.position(), 220., window, cx);
        });
        v_flex()
            .id("flow-tab")
            .size_full()
            .overflow_y_scroll()
            .p(px(14.))
            .gap(px(14.))
            .child(
                v_flex().gap(px(6.)).child(label("Name")).child(
                    ui::field_box(&t)
                        .h(px(32.))
                        .rounded(px(7.))
                        .child(Input::new(&self.name).appearance(false).px_0().py_0().text_size(px(12.5))),
                ),
            )
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Limit per run"))
                    .child(h_flex().child(ui::stepper("flow-budget", budget.map_or("none".to_owned(), ui::money), "a run", &t, step)))
                    .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(typical_line)),
            )
            .child(v_flex().gap(px(6.)).child(label("When it's reached")).child(h_flex().child(reached)))
            .child(v_flex().gap(px(6.)).child(label("Starts from")).child(h_flex().child(starts)))
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(label("Who can talk"))
                    .child(h_flex().child(talk_mode))
                    .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(talk_note)),
            )
            .child(
                v_flex().gap(px(6.)).child(label("Saved in")).child(
                    h_flex()
                        .gap(px(6.))
                        .child(Icon::new(IconName::FileText).size(px(13.)).text_color(t.text_secondary))
                        .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_secondary).child(saved_in)),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_typical_run_is_the_middle_one() {
        assert_eq!(typical(Vec::new()), None);
        assert_eq!(typical(vec![0.71, 0.30, 0.44]), Some((0.44, 0.71)));
    }
}
