//! An `ask` question in the chat (frame 198640, cell 200065 "It asks you a
//! question"): the question, what its choices imply, the choices as radios
//! (ticks when it takes several) with the recommended one marked and taken,
//! "Other…" with a field for the user's own answer (a question without
//! choices shows the field alone), then Dismiss and Send. Each question of
//! one `ask` is a card of its own, answered or dismissed on its own.

use std::{collections::HashMap, sync::Arc};

use dove_agents::{Approval, ApprovalKind, ApprovalOption, ask_reply};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Key,
    card::{outline, primary},
    key,
};
use crate::{
    agents::AgentSession,
    kit::Control as _,
    theme::{Tokens, tokens, with_alpha},
};

/// What `AskQuestion::approval` adds to the label of the option it suggests.
const RECOMMENDED: &str = " (recommended)";

/// The answers being given, per question.
#[derive(Default)]
struct Asks(HashMap<Key, Answering>);

impl Global for Asks {}

/// One question's answer so far.
#[derive(Default)]
struct Answering {
    /// The choices taken, by option id; `None` until one is clicked (the
    /// recommended choice is taken then).
    picked: Option<Vec<Arc<str>>>,
    /// "Other…" is taken: the field's text is the answer.
    other: bool,
    /// The field for the user's own answer, once shown, and its Enter.
    field: Option<(Entity<InputState>, Subscription)>,
}

/// What a question offers: its choices, whether several go together, its
/// "Other…" (or "Answer…"), its Dismiss.
struct Offer<'a> {
    choices: Vec<&'a ApprovalOption>,
    several: bool,
    typed: Option<&'a ApprovalOption>,
    dismiss: Option<&'a ApprovalOption>,
}

impl<'a> Offer<'a> {
    fn of(approval: &'a Approval) -> Self {
        Self {
            choices: approval.options.iter().filter(|option| matches!(option.kind, ApprovalKind::Choice | ApprovalKind::Pick)).collect(),
            several: approval.options.iter().any(|option| option.kind == ApprovalKind::Pick),
            typed: approval.options.iter().find(|option| option.kind == ApprovalKind::Typed),
            dismiss: approval.options.iter().find(|option| option.kind == ApprovalKind::RejectOnce),
        }
    }

    /// Only a written answer fits: the field shows from the start.
    fn written_only(&self) -> bool {
        self.choices.is_empty() && self.typed.is_some()
    }

    /// The choices taken: as clicked, else the recommended one (it comes
    /// first) where one is asked for.
    fn picked(&self, answering: Option<&Answering>) -> Vec<Arc<str>> {
        match answering.and_then(|answering| answering.picked.clone()) {
            Some(picked) => picked,
            None if !self.several => self
                .choices
                .first()
                .filter(|option| option.label.ends_with(RECOMMENDED))
                .map(|option| vec![option.id.clone()])
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

/// The card of `approval` from `session`'s task, or `None` when it is no
/// `ask` question.
pub fn card(session: &Entity<AgentSession>, approval: &Approval, cx: &mut App) -> Option<AnyElement> {
    if !Approval::is_ask(&approval.id) {
        return None;
    }
    let t = tokens(cx);
    let offer = Offer::of(approval);
    let this = key(session, approval);
    let state = cx.try_global::<Asks>().and_then(|asks| asks.0.get(&this));
    let picked = offer.picked(state);
    let other = state.is_some_and(|state| state.other);
    let field = state.and_then(|state| state.field.as_ref().map(|(field, _)| field.clone()));
    let writing = other || offer.written_only();
    // Ids repeat across tasks (every task's first question is `ask-1-0`).
    let id = format!("{}-{}", session.entity_id(), approval.id);

    let header =
        h_flex().w_full().items_start().gap(px(6.)).child(Icon::new(IconName::MessageCircle).size(px(15.)).text_color(t.blue)).child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .line_height(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child(approval.title.clone()),
        );
    let detail = approval
        .detail
        .clone()
        .map(|detail| div().w_full().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(detail));

    let mut rows: Vec<AnyElement> = offer
        .choices
        .iter()
        .enumerate()
        .map(|(ix, option)| {
            let on = picked.contains(&option.id);
            let (session, approval, choice) = (session.clone(), approval.clone(), option.id.clone());
            let (label, recommended) = match option.label.strip_suffix(RECOMMENDED) {
                Some(label) => (label.to_owned(), true),
                None => (option.label.clone(), false),
            };
            option_row(format!("ask-option-{id}-{ix}"), label, recommended, on, offer.several, &t)
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    pick(&session, &approval, choice.clone(), cx);
                })
                .into_any_element()
        })
        .collect();
    if let Some(typed) = offer.typed.filter(|_| !offer.written_only()) {
        let (session, approval) = (session.clone(), approval.clone());
        rows.push(
            option_row(format!("ask-other-{id}"), typed.label.clone(), false, other, offer.several, &t)
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    take_other(&session, &approval, window, cx);
                })
                .into_any_element(),
        );
    }

    let field = writing.then(|| {
        let frame = div()
            .w_full()
            .h(px(30.))
            .px(px(8.))
            .rounded(px(6.))
            .bg(t.input_bg)
            .border_1()
            .border_color(if field.is_some() { t.blue } else { t.border_strong })
            .flex()
            .items_center();
        match field {
            Some(field) => frame.child(Input::new(&field).appearance(false).px_0().py_0().text_size(px(12.))).into_any_element(),
            // Its field is made on the first click (a field needs the
            // window, which drawing doesn't have).
            None => {
                let (session, approval) = (session.clone(), approval.clone());
                frame
                    .id(SharedString::from(format!("ask-field-{id}")))
                    .control(accesskit::Role::TextInput, "Your answer", &t)
                    .cursor_text()
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child("Your answer…"))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        open_field(&session, &approval, window, cx);
                    })
                    .into_any_element()
            }
        }
    });

    let can_send = !picked.is_empty() || writing;
    let dismiss = offer.dismiss.map(|dismiss| {
        let (session, approval, option) = (session.clone(), approval.clone(), dismiss.id.clone());
        outline(format!("ask-dismiss-{id}").into(), dismiss.label.clone(), false, &t).on_click(move |_, _, cx| {
            cx.stop_propagation();
            respond(&session, &approval, option.clone(), cx);
        })
    });
    let send = {
        let (session, approval) = (session.clone(), approval.clone());
        primary(format!("ask-send-{id}").into(), "Send", false, &t).when(!can_send, |this| this.opacity(0.5).cursor_default()).on_click(
            move |_, window, cx| {
                cx.stop_propagation();
                send(&session, &approval, window, cx);
            },
        )
    };
    Some(
        v_flex()
            .id(SharedString::from(format!("ask-{id}")))
            .w_full()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(with_alpha(t.blue, 0x0f))
            .border_1()
            .border_color(with_alpha(t.blue, 0x59))
            .child(header)
            .children(detail)
            .when(!rows.is_empty(), |this| this.child(v_flex().w_full().gap(px(2.)).children(rows)))
            .children(field)
            .child(h_flex().w_full().gap(px(6.)).children(dismiss).child(div().flex_1()).child(send))
            .into_any_element(),
    )
}

/// A choice: its radio (a tick box when several go together), its label,
/// "recommended" after the one the agent suggests.
fn option_row(id: String, label: String, recommended: bool, on: bool, several: bool, t: &Tokens) -> Stateful<Div> {
    let mark = div()
        .flex_none()
        .size(px(14.))
        .border(px(1.5))
        .border_color(if on { t.blue } else { t.surface_step(0.302) })
        .flex()
        .items_center()
        .justify_center();
    let mark = if several {
        mark.rounded(px(3.)).when(on, |this| this.bg(t.accent).child(Icon::new(IconName::Check).size(px(10.)).text_color(t.on_accent)))
    } else {
        mark.rounded_full().when(on, |this| this.child(div().size(px(6.)).rounded_full().bg(t.blue)))
    };
    let role = if several { accesskit::Role::CheckBox } else { accesskit::Role::RadioButton };
    let name = if recommended { format!("{label}, recommended") } else { label.clone() };
    h_flex()
        .id(SharedString::from(id))
        .control(role, name, t)
        .aria_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False })
        .w_full()
        .min_h(px(22.))
        .gap(px(8.))
        .cursor_pointer()
        .child(mark)
        .child(div().min_w_0().text_size(px(12.)).line_height(px(15.)).text_color(if on { t.text } else { t.text_secondary }).child(label))
        .when(recommended, |this| {
            this.child(
                div()
                    .flex_none()
                    .px(px(5.))
                    .rounded(px(4.))
                    .bg(t.surface_subtle)
                    .text_size(px(10.5))
                    .line_height(px(13.))
                    .text_color(t.text_muted)
                    .child("recommended"),
            )
        })
}

/// The answer being given to `approval`, made as it is first touched.
fn answering<'a>(session: &Entity<AgentSession>, approval: &Approval, cx: &'a mut App) -> &'a mut Answering {
    cx.default_global::<Asks>().0.entry(key(session, approval)).or_default()
}

/// Take choice `choice`: the only one, or one more (or one less) where
/// several go together.
fn pick(session: &Entity<AgentSession>, approval: &Approval, choice: Arc<str>, cx: &mut App) {
    let offer = Offer::of(approval);
    let now = offer.picked(cx.try_global::<Asks>().and_then(|asks| asks.0.get(&key(session, approval))));
    let state = answering(session, approval, cx);
    if offer.several {
        let mut picked = now;
        match picked.iter().position(|known| *known == choice) {
            Some(at) => {
                picked.remove(at);
            }
            None => picked.push(choice),
        }
        state.picked = Some(picked);
    } else {
        state.picked = Some(vec![choice]);
        state.other = false;
    }
    cx.refresh_windows();
}

/// "Other…": the user writes the answer (beside the choices taken where
/// several go together, instead of them where one is asked for).
fn take_other(session: &Entity<AgentSession>, approval: &Approval, window: &mut Window, cx: &mut App) {
    let several = Offer::of(approval).several;
    let state = answering(session, approval, cx);
    state.other = !(several && state.other);
    if !several {
        state.picked = Some(Vec::new());
    }
    if state.other {
        open_field(session, approval, window, cx);
    }
    cx.refresh_windows();
}

/// The field for the user's own answer, focused; Enter sends.
fn open_field(session: &Entity<AgentSession>, approval: &Approval, window: &mut Window, cx: &mut App) {
    let open = answering(session, approval, cx).field.as_ref().map(|(field, _)| field.clone());
    let field = match open {
        Some(field) => field,
        None => {
            let field = cx.new(|cx| InputState::new(window, cx).placeholder("Your answer…"));
            let enter = {
                let (session, approval) = (session.clone(), approval.clone());
                window.subscribe(&field, cx, move |_, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        send(&session, &approval, window, cx);
                    }
                })
            };
            answering(session, approval, cx).field = Some((field.clone(), enter));
            field
        }
    };
    field.update(cx, |field, cx| field.focus(window, cx));
    cx.refresh_windows();
}

/// Send: the choices taken and what the field says; nothing while neither
/// is there (an empty field gets the focus).
fn send(session: &Entity<AgentSession>, approval: &Approval, window: &mut Window, cx: &mut App) {
    let offer = Offer::of(approval);
    let (picked, typed) = {
        let state = cx.try_global::<Asks>().and_then(|asks| asks.0.get(&key(session, approval)));
        let writing = state.is_some_and(|state| state.other) || offer.written_only();
        let typed = state
            .and_then(|state| state.field.as_ref())
            .filter(|_| writing)
            .map(|(field, _)| field.read(cx).value().trim().to_owned())
            .filter(|typed| !typed.is_empty());
        (offer.picked(state), typed)
    };
    if picked.is_empty() && typed.is_none() {
        if offer.written_only()
            || cx.try_global::<Asks>().and_then(|asks| asks.0.get(&key(session, approval))).is_some_and(|state| state.other)
        {
            open_field(session, approval, window, cx);
        }
        return;
    }
    let picked: Vec<&str> = picked.iter().map(|id| &**id).collect();
    respond(session, approval, ask_reply(&picked, typed.as_deref()), cx);
}

/// Answer `approval` with `option` (a reply, or Dismiss); the card's state
/// goes with it.
fn respond(session: &Entity<AgentSession>, approval: &Approval, option: Arc<str>, cx: &mut App) {
    cx.default_global::<Asks>().0.remove(&key(session, approval));
    let id = approval.id.clone();
    session.update(cx, |session, cx| session.respond(id, option, cx));
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use dove_agent::tools::{AskOption, AskQuestion};

    use super::*;

    /// The dialog the runtime makes of a question (`ask-1-0`).
    fn question(options: &[&str], multiple: bool, recommended: Option<usize>) -> Approval {
        let options = options.iter().map(|label| AskOption { label: (*label).to_owned(), detail: None }).collect();
        AskQuestion { id: "q".into(), text: "Which?".into(), detail: None, options, multiple, other: true, recommended }
            .approval("ask-1-0".into())
    }

    #[test]
    fn the_recommended_choice_is_taken_until_another_is_clicked() {
        let store = question(&["JSON", "SQLite"], false, Some(1));
        let offer = Offer::of(&store);
        assert_eq!(offer.picked(None), [Arc::<str>::from("1")], "Send sends the suggestion as it stands");
        let clicked = Answering { picked: Some(vec!["0".into()]), ..Default::default() };
        assert_eq!(offer.picked(Some(&clicked)), [Arc::<str>::from("0")]);
        assert!(Offer::of(&question(&["JSON", "SQLite"], false, None)).picked(None).is_empty());
        assert!(
            Offer::of(&question(&["auth", "billing"], true, Some(0))).picked(None).is_empty(),
            "nothing is ticked for you where several go"
        );
        let free = question(&[], false, None);
        let offer = Offer::of(&free);
        assert!(offer.written_only() && offer.dismiss.is_some(), "a question without choices shows its field and Dismiss");
    }
}
