//! The web, a real browser and your screen (frame "Agent at work", cells
//! 17–20): `web` searches and fetches, `browser` and `computer` calls.
//!
//! - A search that found something is a card of its own ("Searched the
//!   web", 4 sources): the query, the answer it took away, its sources as
//!   chips that open in your browser, who searched and what it cost.
//! - A fetched page is a card: "Fetched docs.rs/notify/7.0 · 18,204
//!   chars", "HTML · HTTP 200", Open page; opened, its title and first
//!   sentence. A page that failed says why ("HTTP 404": that page doesn't
//!   exist) and what the agent did next.
//! - Each browser op is a step: "Opened localhost:4321/settings", "Clicked
//!   “Save changes”", "Took a screenshot" with the screenshot under it,
//!   "Read the console" with its errors; Show browser under a log at work
//!   brings its live window to the front.
//! - Other apps (`computer`): "Looked at Dove Preview" with what it saw
//!   ("1280 × 720 · captured from Dove Preview"), "Clicked “Reload”", and
//!   "Wants to click “Reload”" while it waits for you.
//!
//! A screenshot a step took (an `Item::Image` after its call) shows in the
//! step, not as an image of its own ([`shows_image`]); a click opens it in
//! the image viewer.

use dove_agent::tools::browser::live::display_url;
use dove_agents::{ImageSource, Item, ToolCall, ToolCard, ToolStatus, WebCard, WebSource};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    h_flex,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Badge, Body, End, GroupLine, Kind, Object, Step, Tone, card, count, group_end, is_work, line, log::pill, tool_is};
use crate::{
    kit::Control as _,
    panes::agents_panel::{chat::From, task_view::TaskView},
    theme::{Tokens, with_alpha},
};

pub(super) struct Web;

/// The widest a screenshot shows in a step, and its tallest: a taller one
/// shows its top.
const SHOT_WIDTH: f32 = 256.;
const SHOT_HEIGHT: f32 = 240.;
/// The console lines an opened step shows.
const CONSOLE_LINES: usize = 8;

impl Kind for Web {
    fn id(&self) -> &'static str {
        "web"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        tool(call) != Tool::Other || call.kind == dove_agents::ToolKind::Fetch
    }

    fn step(&self, call: &ToolCall, step: Step) -> Step {
        match tool(call) {
            Tool::Search => search_step(call, step),
            Tool::Fetch => fetch_step(call, step),
            Tool::Browser => browser_step(call, step),
            Tool::Computer => computer_step(call, step),
            Tool::Other => step,
        }
    }

    fn body(&self, call: &ToolCall, _: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        let t = body.t;
        let shots = match tool(call) {
            Tool::Browser | Tool::Computer => shots(call, body, cx),
            _ => Vec::new(),
        };
        let content: AnyElement = match web_body(call, !shots.is_empty())? {
            WebBody::Reason => reason(&call.output, t),
            WebBody::Console(lines) => console_view(&lines, t),
            WebBody::Network(lines) => lines_view(&lines, t),
            WebBody::Steps(captions) => {
                let mut block = v_flex().w_full().gap(px(6.));
                if !captions.is_empty() {
                    block = block.child(lines_view(&captions, t));
                }
                block.children(shots).into_any_element()
            }
            WebBody::BrowserShots => v_flex().w_full().gap(px(6.)).children(shots).into_any_element(),
            WebBody::ComputerShots => v_flex().w_full().gap(px(5.)).children(shots).into_any_element(),
        };
        Some(div().w_full().pl(px(body.indent)).child(content).into_any_element())
    }

    fn group_key(&self, call: &ToolCall) -> SharedString {
        SharedString::from(match tool(call) {
            Tool::Search => "web-search",
            Tool::Fetch => "web-fetch",
            Tool::Browser => "web-browser",
            Tool::Computer => "web-computer",
            Tool::Other => "web",
        })
    }

    fn group(&self, calls: &[&ToolCall], steps: &[&Step]) -> GroupLine {
        let n = steps.len();
        let (icon, verb, object) = match calls.first().map(|call| tool(call)) {
            Some(Tool::Search) => (IconName::Globe, "Searched the web", count(n, "time", "times")),
            Some(Tool::Fetch) => (IconName::Globe, "Fetched", count(n, "page", "pages")),
            Some(Tool::Browser) => (IconName::Globe, "Used the browser", count(n, "step", "steps")),
            Some(Tool::Computer) => (IconName::Monitor, "Used other apps", count(n, "step", "steps")),
            _ => (steps[0].icon, "Used", count(n, "time", "times")),
        };
        GroupLine { icon, verb: verb.into(), object: Object::Note(object.into()), counts: None, end: group_end(steps) }
    }

    fn tally(&self, calls: &[&ToolCall]) -> Option<String> {
        let of = |which: Tool| calls.iter().filter(|call| tool(call) == which).count();
        let parts: Vec<String> = [
            (of(Tool::Search) > 0).then(|| count(of(Tool::Search), "web search", "web searches")),
            (of(Tool::Fetch) > 0).then(|| format!("fetched {}", count(of(Tool::Fetch), "page", "pages"))),
            (of(Tool::Browser) > 0).then(|| count(of(Tool::Browser), "browser step", "browser steps")),
            (of(Tool::Computer) > 0).then(|| count(of(Tool::Computer), "step in other apps", "steps in other apps")),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    fn is_card(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Web(_)))
    }

    fn card(&self, call: &ToolCall, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        match &call.card {
            Some(ToolCard::Web(WebCard::Search { query, answer, sources, cost, .. })) => {
                let who = who_searched(body, cx);
                Some(search_card(query, answer, sources, &who, *cost, body))
            }
            Some(ToolCard::Web(WebCard::Fetch { url, status, kind, size, title, quote })) => {
                let page = Page { url, status: *status, kind, size: *size, title: title.as_deref(), quote: quote.as_deref() };
                Some(fetch_card(&page, body, cx))
            }
            _ => None,
        }
    }

    fn after_log(&self, calls: &[&ToolCall], at: super::At, t: &Tokens, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        // While the log is at work with a browser open: Show browser.
        let last = calls.iter().rev().find(|call| tool(call) == Tool::Browser)?;
        if browser_op(last).0 == "close" {
            return None;
        }
        let id = at.id("show-browser");
        Some(
            h_flex()
                .id(id)
                .control(accesskit::Role::Button, "Show browser", t)
                .gap(px(6.))
                .rounded(px(3.))
                .cursor_pointer()
                .hover(|this| this.underline())
                .child(gpui_kit::component::Icon::new(IconName::AppWindow).size(px(15.)).text_color(t.blue))
                .child(div().text_size(px(11.5)).text_color(t.blue).child("Show browser"))
                .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
                    let root = cx.global::<crate::panes::PaneDeps>().project.read(cx).root().to_path_buf();
                    crate::browser_live::show_all(&root, window, cx)
                }))
                .into_any_element(),
        )
    }

    fn has_after_log(&self) -> bool {
        true
    }
}

/// What structured body a `Web` step draws; `None` lets a failed step fall
/// back to the work log's generic error box instead of rendering an empty div.
#[derive(Debug, PartialEq, Eq)]
enum WebBody {
    Reason,
    Console(Vec<ConsoleLine>),
    Network(Vec<String>),
    Steps(Vec<String>),
    BrowserShots,
    ComputerShots,
}

fn web_body(call: &ToolCall, has_shots: bool) -> Option<WebBody> {
    match tool(call) {
        Tool::Search | Tool::Fetch => (!call.output.trim().is_empty()).then_some(WebBody::Reason),
        Tool::Browser => match browser_op(call).0.as_str() {
            "console" => {
                let lines = console_lines(&call.output);
                (!lines.is_empty()).then_some(WebBody::Console(lines))
            }
            "network" => {
                let lines = network_failures(&call.output);
                (!lines.is_empty()).then_some(WebBody::Network(lines))
            }
            "steps" => {
                let captions = step_captions(&call.output);
                (!captions.is_empty() || has_shots).then_some(WebBody::Steps(captions))
            }
            _ => has_shots.then_some(WebBody::BrowserShots),
        },
        Tool::Computer => has_shots.then_some(WebBody::ComputerShots),
        Tool::Other => None,
    }
}

/// Which of the tools a call is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Search,
    Fetch,
    Browser,
    Computer,
    Other,
}

fn tool(call: &ToolCall) -> Tool {
    match &call.card {
        Some(ToolCard::Web(WebCard::Search { .. })) => return Tool::Search,
        Some(ToolCard::Web(WebCard::Fetch { .. })) => return Tool::Fetch,
        _ => {}
    }
    let title = call.title.trim();
    if tool_is(call, "browser") {
        Tool::Browser
    } else if tool_is(call, "computer") {
        Tool::Computer
    } else if tool_is(call, "web_search") {
        Tool::Search
    } else if tool_is(call, "web") || tool_is(call, "fetch") {
        // `web: notify debouncer` searches; a fetch's title is its url.
        if is_url(rest(title)) { Tool::Fetch } else { Tool::Search }
    } else if (title.starts_with("http://") || title.starts_with("https://")) && call.kind == dove_agents::ToolKind::Fetch {
        Tool::Fetch
    } else {
        Tool::Other
    }
}

/// What follows `tool: ` in a title.
fn rest(title: &str) -> &str {
    title.split_once(": ").map_or("", |(_, rest)| rest).trim()
}

fn is_url(text: &str) -> bool {
    text.starts_with("http://") || text.starts_with("https://")
}

fn pick(running: bool, now: &'static str, done: &'static str) -> SharedString {
    SharedString::from(if running { now } else { done })
}

/// "Searching the web  notify debouncer"; failed, it opens to why.
fn search_step(call: &ToolCall, mut step: Step) -> Step {
    let running = step.end == End::Running;
    step.icon = IconName::Globe;
    step.verb = pick(running, "Searching the web", "Searched the web");
    let query = rest(&call.title);
    step.object = if query.is_empty() { Object::Nothing } else { Object::Code(query.to_string().into()) };
    step.opens = matches!(step.end, End::Failed(_)) && !call.output.trim().is_empty();
    step
}

/// "Fetching docs.rs/notify/7.0"; failed (no page came), it opens to why.
fn fetch_step(call: &ToolCall, mut step: Step) -> Step {
    let running = step.end == End::Running;
    step.icon = IconName::Globe;
    step.verb = pick(running, "Fetching", "Fetched");
    let title = call.title.trim();
    let url = if is_url(title) { title } else { rest(title) };
    step.object = if url.is_empty() { Object::Note("a page".into()) } else { Object::Code(display_url(url).into()) };
    step.opens = matches!(step.end, End::Failed(_)) && !call.output.trim().is_empty();
    step
}

/// A browser op's words: (running, done, what it waits to do, icon).
fn browser_words(op: &str) -> Option<(&'static str, &'static str, &'static str, IconName)> {
    Some(match op {
        "open" => ("Opening", "Opened", "open", IconName::Globe),
        "navigate" => ("Going to", "Went to", "go to", IconName::Globe),
        "back" => ("Going back", "Went back", "go back", IconName::ArrowLeft),
        "reload" => ("Reloading", "Reloaded", "reload", IconName::RotateCw),
        "snapshot" => ("Reading the page", "Read the page", "read the page", IconName::ScanText),
        "text" => ("Reading the page's text", "Read the page's text", "read the page's text", IconName::ScanText),
        "screenshot" => ("Taking a screenshot", "Took a screenshot", "take a screenshot", IconName::Camera),
        "click" => ("Clicking", "Clicked", "click", IconName::MousePointerClick),
        "type" => ("Typing into", "Typed into", "type into", IconName::Keyboard),
        "press" => ("Pressing", "Pressed", "press", IconName::Keyboard),
        "select" => ("Choosing", "Chose", "choose", IconName::ListChecks),
        "scroll" => ("Scrolling", "Scrolled", "scroll", IconName::ArrowDownUp),
        "wait" => ("Waiting for", "Waited for", "wait for", IconName::Hourglass),
        "eval" => ("Running a script", "Ran a script", "run a script", IconName::Braces),
        "console" => ("Reading the console", "Read the console", "read the console", IconName::SquareTerminal),
        "network" => ("Checking the network", "Checked the network", "check the network", IconName::Network),
        "tabs" => ("Listing the tabs", "Listed the tabs", "list the tabs", IconName::AppWindow),
        "close" => ("Closing the tab", "Closed the tab", "close the tab", IconName::X),
        "steps" => ("Using the browser", "Used the browser", "use the browser", IconName::Globe),
        _ => return None,
    })
}

/// A browser call's op and what it acts on, from its title (`browser:
/// click “Save”`); a call saved before titles said the op reads as
/// opening its url.
fn browser_op(call: &ToolCall) -> (String, String) {
    let rest = rest(&call.title);
    match rest.split_once(' ') {
        Some((op, subject)) if browser_words(op).is_some() => (op.to_string(), subject.trim().to_string()),
        None if browser_words(rest).is_some() => (rest.to_string(), String::new()),
        _ if is_url(rest) => ("open".to_string(), rest.to_string()),
        _ => (String::new(), rest.to_string()),
    }
}

fn browser_step(call: &ToolCall, mut step: Step) -> Step {
    let (op, subject) = browser_op(call);
    let Some((now, done, wants, icon)) = browser_words(&op) else {
        step.icon = IconName::Globe;
        step.verb = pick(step.end == End::Running, "Using the browser", "Used the browser");
        step.object = Object::Nothing;
        return step;
    };
    step.icon = icon;
    step.verb = match step.end {
        End::Running => now.into(),
        End::NeedsYou => format!("Wants to {wants}").into(),
        _ => done.into(),
    };
    let finished = matches!(step.end, End::Took(_) | End::Failed(_));
    step.object = match op.as_str() {
        "open" | "navigate" if !subject.is_empty() => Object::Code(display_url(&subject).into()),
        "click" | "type" | "select" => match acted_on(&call.output, &op) {
            Some(name) => Object::Name(name.into()),
            None => subject_object(&subject),
        },
        "press" | "scroll" | "wait" | "screenshot" => subject_object(&subject),
        "snapshot" | "text" => page_title(&call.output).map_or(Object::Nothing, |title| Object::Name(title.into())),
        "steps" => Object::Note(subject_count(&subject).into()),
        _ => Object::Nothing,
    };
    match op.as_str() {
        "console" if finished => {
            let lines = console_lines(&call.output);
            let errors = lines.iter().filter(|line| line.error).count();
            if errors > 0 {
                step.badge = Some(Badge::pill(count(errors, "error", "errors"), Tone::Bad));
            } else if lines.is_empty() && step.end != End::Failed(None) {
                step.detail = Some("nothing new".into());
            }
            step.opens = !lines.is_empty();
            // Errors are worth seeing without opening it.
            step.shows_body = errors > 0;
        }
        "network" if finished => {
            let failed = network_failures(&call.output).len();
            if failed > 0 {
                step.badge = Some(Badge::pill(format!("{failed} failed"), Tone::Bad));
            }
            step.opens = failed > 0;
        }
        "steps" => step.opens = finished && !step_captions(&call.output).is_empty(),
        "screenshot" => step.shows_body = finished && takes_screenshots(call),
        _ => {}
    }
    step
}

/// "3 steps" of `browser: steps 3`.
fn subject_count(subject: &str) -> String {
    subject.parse::<usize>().map_or_else(|_| "several steps".to_string(), |n| count(n, "step", "steps"))
}

/// What a title names: “Save” as it is, `e12` or a selector in mono.
fn subject_object(subject: &str) -> Object {
    if subject.is_empty() {
        Object::Nothing
    } else if subject.starts_with('“') {
        Object::Name(subject.to_string().into())
    } else {
        Object::Code(subject.to_string().into())
    }
}

/// The element an op's result says it acted on: `Clicked button "Save
/// changes".` → “Save changes”.
fn acted_on(output: &str, op: &str) -> Option<String> {
    let lead = match op {
        "click" => "Clicked ",
        "type" => "Typed ",
        "select" => "Selected ",
        _ => return None,
    };
    let line = output.lines().map(str::trim).find(|line| line.starts_with(lead))?;
    let label = &line[lead.len()..];
    let label = match op {
        "type" => label.split_once(" into ")?.1,
        "select" => label.rsplit_once(" in ")?.1,
        _ => label,
    };
    let label = label.strip_suffix('.').unwrap_or(label).split(" [ref=").next().unwrap_or(label);
    Some(match label.split_once(" \"") {
        Some((_, name)) => format!("“{}”", name.split('"').next().unwrap_or(name)),
        None => label.trim_end_matches(['.', ' ']).to_string(),
    })
}

/// The page's title from a result's `t1 · Title — url` line.
fn page_title(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let (tab, rest) = line.split_once(" · ")?;
        let tab_like = tab.strip_prefix('t').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        let (title, _) = rest.rsplit_once(" — ")?;
        (tab_like && !title.trim().is_empty()).then(|| title.trim().to_string())
    })
}

/// A line the console showed; `error` for errors and what the page threw.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ConsoleLine {
    text: String,
    /// Where it came from: `settings.tsx:88`.
    at: Option<String>,
    error: bool,
}

/// The lines a `console` result lists, without their `[error]` marks.
fn console_lines(output: &str) -> Vec<ConsoleLine> {
    let mut lines = output.lines().skip_while(|line| !line.contains(" console since the last check:"));
    if lines.next().is_none() {
        return Vec::new();
    }
    lines
        .take_while(|line| !line.trim().is_empty())
        .filter(|line| line.starts_with('['))
        .map(|line| {
            let (mark, text) = line.split_once("] ").map_or(("", line), |(mark, text)| (mark.trim_start_matches('['), text));
            let error = mark == "error" || mark == "page error";
            let text = text.strip_prefix("Uncaught ").unwrap_or(text);
            let (text, at) = match text.rsplit_once(" (") {
                Some((text, at)) if at.ends_with(')') && at.contains(':') => (text, Some(at.trim_end_matches(')').to_string())),
                _ => (text, None),
            };
            ConsoleLine { text: text.to_string(), at, error }
        })
        .collect()
}

/// The requests a `network` result says failed.
fn network_failures(output: &str) -> Vec<String> {
    output
        .lines()
        .skip_while(|line| line.trim() != "Failed:")
        .skip(1)
        .map_while(|line| line.strip_prefix("- "))
        .map(str::to_string)
        .collect()
}

/// What each op of a `steps` call did: `[1/3] Opening localhost:3000`.
fn step_captions(output: &str) -> Vec<String> {
    output
        .lines()
        .filter(|line| {
            line.starts_with('[')
                && line
                    .split_once("] ")
                    .is_some_and(|(head, _)| head[1..].contains('/') && head[1..].split('/').all(|n| n.parse::<usize>().is_ok()))
        })
        .map(str::to_string)
        .collect()
}

/// Whether a call's result says it showed the user a screenshot.
fn takes_screenshots(call: &ToolCall) -> bool {
    call.status == ToolStatus::Done && call.output.contains("Screenshot of")
}

/// Other apps (`computer: click Reload in Dove Preview`): its words, what
/// it waits to do, its icon.
fn computer_words(op: &str) -> (&'static str, &'static str, &'static str, IconName) {
    match op {
        "windows" => ("Listing the windows", "Listed the windows", "list the windows", IconName::AppWindow),
        "screenshot" => ("Looking at", "Looked at", "look at", IconName::Monitor),
        "tree" => ("Reading", "Read", "read", IconName::ListTree),
        "focus" => ("Focusing", "Focused", "focus", IconName::AppWindow),
        "click" => ("Clicking", "Clicked", "click", IconName::MousePointerClick),
        "move" => ("Moving the pointer in", "Moved the pointer in", "move the pointer in", IconName::MousePointer2),
        "drag" => ("Dragging", "Dragged", "drag", IconName::Move),
        "scroll" => ("Scrolling", "Scrolled", "scroll", IconName::ArrowDownUp),
        "type" => ("Typing into", "Typed into", "type into", IconName::Keyboard),
        "key" => ("Pressing keys in", "Pressed keys in", "press keys in", IconName::Keyboard),
        "clipboard_get" => ("Reading the clipboard", "Read the clipboard", "read the clipboard", IconName::Clipboard),
        "clipboard_set" => ("Setting the clipboard", "Set the clipboard", "set the clipboard", IconName::Clipboard),
        _ => ("Using other apps", "Used other apps", "use other apps", IconName::Monitor),
    }
}

/// A `computer` call's op, the element it acts on and its window, from its
/// title: `computer: click Reload in Dove Preview`. A window alone is the
/// window (acting ops always name one).
fn computer_op(call: &ToolCall) -> (String, Option<String>, Option<String>) {
    let rest = rest(&call.title);
    let (op, subject) = rest.split_once(' ').map_or((rest, ""), |(op, subject)| (op, subject.trim()));
    let (element, window) = match subject.split_once(" in ") {
        Some((element, window)) => (Some(element.to_string()), Some(window.to_string())),
        None if subject.is_empty() => (None, None),
        None => (None, Some(subject.to_string())),
    };
    (op.to_string(), element, window)
}

/// An element as a step names it: “Reload”, or `e12` (an id) in mono.
fn element_object(element: &str) -> Object {
    let id = element.strip_prefix('e').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if id { Object::Code(element.to_string().into()) } else { Object::Name(format!("“{element}”").into()) }
}

/// A window as a step names it: its title, or its id in mono.
fn window_object(window: &str) -> Object {
    if window.bytes().all(|b| b.is_ascii_digit()) {
        Object::Code(window.to_string().into())
    } else {
        Object::Name(window.to_string().into())
    }
}

fn computer_step(call: &ToolCall, mut step: Step) -> Step {
    let (op, element, window) = computer_op(call);
    let (now, done, wants, icon) = computer_words(&op);
    step.icon = icon;
    step.verb = match step.end {
        End::Running => now.into(),
        End::NeedsYou => format!("Wants to {wants}").into(),
        _ => done.into(),
    };
    step.object = match (&element, &window) {
        (Some(element), _) => element_object(element),
        (None, Some(window)) if !matches!(op.as_str(), "windows" | "clipboard_get" | "clipboard_set") => window_object(window),
        (None, None) if op == "screenshot" => Object::Name("your screen".into()),
        _ => Object::Nothing,
    };
    step.shows_body = op == "screenshot" && takes_screenshots(call);
    step
}

/// The screenshots a call showed: the images after it in its transcript
/// that [`screenshot_of`] gives it.
fn shots(call: &ToolCall, body: &Body, cx: &mut Context<TaskView>) -> Vec<AnyElement> {
    let (from, item) = (body.at.from, body.at.item);
    let Some(source) = body.view.source(from, cx) else { return Vec::new() };
    let window_name = match tool(call) {
        Tool::Computer => Some(computer_op(call).2),
        _ => None,
    };
    let found: Vec<(usize, Item)> = {
        let items = source.read(cx).items();
        (item + 1..items.len())
            .take_while(|ix| joins(&items[*ix]))
            .filter(|ix| matches!(items[*ix], Item::Image { .. }) && screenshot_of(items, *ix) == Some(item))
            .map(|ix| (ix, items[ix].clone()))
            .collect()
    };
    found
        .into_iter()
        .filter_map(|(ix, image)| {
            let Item::Image { path, caption, width, height, .. } = image else { return None };
            // Other apps: its size and where it came from.
            let note = window_name.as_ref().map(|window| {
                let window = window
                    .clone()
                    .or_else(|| caption.as_deref().and_then(|caption| caption.strip_prefix("Screenshot of ")).map(str::to_string));
                let size = format!("{width} × {height}");
                match window {
                    Some(window) => format!("{size} · captured from {window}"),
                    None => size,
                }
            });
            Some(shot(from, ix, path, caption, (width, height), note, body.t, cx))
        })
        .collect()
}

/// A screenshot in a step, capped like the chat's images; a click (or
/// Enter) opens it in the image viewer.
#[allow(clippy::too_many_arguments)]
fn shot(
    from: From,
    ix: usize,
    path: std::path::PathBuf,
    caption: Option<String>,
    (width, height): (u32, u32),
    note: Option<String>,
    t: &Tokens,
    cx: &mut Context<TaskView>,
) -> AnyElement {
    let shown_width = (width as f32).min(SHOT_WIDTH);
    let full_height = if width > 0 { shown_width * height as f32 / width as f32 } else { 160. };
    let label = SharedString::from(
        caption.as_deref().map_or_else(|| "Open screenshot".to_string(), |caption| format!("Open screenshot: {caption}")),
    );
    let hover = vec![BoxShadow {
        color: t.surface_step(0.251),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(1.),
        inset: false,
    }];
    v_flex()
        .gap(px(5.))
        .child(
            div()
                .id(SharedString::from(format!("chat-shot-{}-{ix}", super::from_id(from))))
                .control(accesskit::Role::Button, label, t)
                .flex_none()
                .w(px(shown_width))
                .h(px(full_height.min(SHOT_HEIGHT)))
                .rounded(px(6.))
                .overflow_hidden()
                .border_1()
                .border_color(t.border_subtle)
                .cursor_pointer()
                .hover(move |this| this.shadow(hover))
                .child(img(path).flex_none().w(px(shown_width)).h(px(full_height)).object_fit(ObjectFit::Contain))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    let Some(source) = this.source(from, cx) else { return };
                    let (images, index) = crate::chrome::image_viewer::chat_images(source.read(cx).items(), ix);
                    crate::chrome::image_viewer::open(images, index, window, cx);
                })),
        )
        .when_some(note, |this, note| this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(note))))
        .into_any_element()
}

/// Items a step's screenshots may come after: tool calls (a call's image
/// comes when it ends, maybe after calls run with it), thinking, a blank
/// answer and other images.
fn joins(item: &Item) -> bool {
    match item {
        Item::Tool(_) | Item::Thinking { .. } | Item::Image { .. } => true,
        Item::Assistant { text, .. } => text.trim().is_empty(),
        _ => false,
    }
}

/// The call whose step shows screenshot `image`: the nearest browser or
/// other-apps call before it that took one, over the calls, thinking and
/// images between.
fn screenshot_of(items: &[Item], image: usize) -> Option<usize> {
    let Some(Item::Image { source: ImageSource::Screenshot, .. }) = items.get(image) else { return None };
    (0..image).rev().take_while(|ix| joins(&items[*ix])).find(|ix| match &items[*ix] {
        Item::Tool(call) => matches!(tool(call), Tool::Browser | Tool::Computer) && takes_screenshots(call) && is_work(call),
        _ => false,
    })
}

/// Whether image `image` shows in a step rather than as an image of its
/// own in the chat.
pub(in crate::panes::agents_panel) fn shows_image(items: &[Item], image: usize) -> bool {
    screenshot_of(items, image).is_some()
}

/// Why a search or fetch failed: its result's first lines, muted.
fn reason(output: &str, t: &Tokens) -> AnyElement {
    let text: String = output.trim().lines().take(3).collect::<Vec<_>>().join("\n");
    div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(SharedString::from(text)).into_any_element()
}

/// A console's lines in a box, red when it holds errors: each line, and
/// where it came from under it.
fn console_view(lines: &[ConsoleLine], t: &Tokens) -> AnyElement {
    let errors = lines.iter().any(|line| line.error);
    let shown = lines.iter().filter(|line| !errors || line.error).take(CONSOLE_LINES);
    v_flex()
        .w_full()
        .px(px(8.))
        .py(px(6.))
        .rounded(px(6.))
        .bg(if errors { with_alpha(t.red, 0x14) } else { t.shade(0x47) })
        .font_family(t.mono_font.clone())
        .text_size(px(11.))
        .line_height(px(16.))
        .children(shown.map(|line| {
            let color = if line.error { error_text(t) } else { t.text_secondary };
            v_flex().w_full().child(div().w_full().truncate().text_color(color).child(SharedString::from(line.text.clone()))).children(
                line.at
                    .as_ref()
                    .map(|at| div().w_full().truncate().text_color(t.text_muted).child(SharedString::from(format!("  at {at}")))),
            )
        }))
        .into_any_element()
}

/// The pale red an error's text is in, on its red box.
fn error_text(t: &Tokens) -> Hsla {
    let mut color = t.red;
    color.l = (color.l + 0.25).min(0.85);
    color
}

/// Plain lines, muted: the failed requests, the ops of a `steps` call.
fn lines_view(lines: &[String], t: &Tokens) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(2.))
        .text_size(px(11.5))
        .line_height(px(15.))
        .text_color(t.text_muted)
        .children(lines.iter().map(|line| div().w_full().truncate().child(SharedString::from(line.clone()))))
        .into_any_element()
}

/// Who searched, for a search card's foot: the agent ("Worker searched"),
/// or the task's own ("AI searched", as the chat names it; its model's id
/// would push the cost out of a narrow card).
fn who_searched(body: &Body, cx: &App) -> String {
    let view = body.view;
    let session = view.session.read(cx);
    let agent = match body.at.from {
        From::Agent(agent) => session.subagents().get(agent),
        From::Shown => view.agent.as_deref().and_then(|id| crate::tasks::find_agent(session.subagents(), id)),
    };
    let role = agent.map_or(crate::kit::Role::Ai, crate::tasks::agent_role);
    format!("{} searched", role.label())
}

/// "$0.01", "<$0.01"; nothing when it cost nothing.
fn cost_label(cost: f64) -> Option<String> {
    if cost <= 0. {
        None
    } else if cost < 0.005 {
        Some("<$0.01".to_string())
    } else {
        Some(crate::display_fmt::format_cost(cost))
    }
}

/// A source's site: `docs.rs` of `https://docs.rs/notify/7.0`.
fn domain(url: &str) -> String {
    let bare = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = bare.split(['/', '?', '#']).next().unwrap_or(bare);
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

/// The answer's first paragraph, its Markdown marks and its sources'
/// numbers ("[1][2]", the chips under it) left out.
fn answer_text(answer: &str) -> String {
    let paragraph = answer.trim().split("\n\n").next().unwrap_or_default();
    let text = paragraph
        .lines()
        .map(|line| line.trim().trim_start_matches(['#', '>', '-', '*']).trim())
        .collect::<Vec<_>>()
        .join(" ")
        .replace("**", "");
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && after[digits..].starts_with(']') {
            rest = &after[digits + 1..];
        } else {
            out.push('[');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Cell "Searching the web": the query, the answer, the sources as chips,
/// who searched and what it cost, Open sources.
fn search_card(query: &str, answer: &str, sources: &[WebSource], who: &str, cost: f64, body: &Body) -> AnyElement {
    let t = body.t;
    let pill_label = count(sources.len(), "source", "sources");
    let chips = sources.iter().enumerate().map(|(ix, source)| {
        let url = source.url.clone();
        let site = domain(&url);
        let tip = SharedString::from(if source.title.is_empty() { url.clone() } else { format!("{}\n{url}", source.title) });
        let hover = t.surface_hover;
        h_flex()
            .id(body.at.id(&format!("web-source-{ix}")))
            .control(
                accesskit::Role::Link,
                format!("Source {}: {}", ix + 1, if source.title.is_empty() { &site } else { &source.title }),
                t,
            )
            .flex_none()
            .h(px(16.))
            .px(px(7.))
            .rounded(px(5.))
            .bg(t.surface_subtle)
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .text_size(px(11.5))
            .text_color(t.text)
            .child(SharedString::from(format!("[{}] {site}", ix + 1)))
            .managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .on_click(move |_, _, cx| cx.open_url(&url))
    });
    let note = [Some(who.to_string()), cost_label(cost)].into_iter().flatten().collect::<Vec<_>>().join(" · ");
    let urls: Vec<String> = sources.iter().map(|source| source.url.clone()).collect();
    let open = (!urls.is_empty()).then(|| {
        card::link(body.at.id("web-sources"), "Open sources →", t)
            .on_click(move |_, _, cx| {
                for url in &urls {
                    cx.open_url(url);
                }
            })
            .into_any_element()
    });
    let answer = answer_text(answer);
    card::shell(t)
        .child(card::header(IconName::Globe, "Searched the web", None, Some(pill(pill_label.into(), Tone::Quiet, t)), t))
        .child(
            card::body()
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(SharedString::from(query.to_string())),
                )
                .when(!answer.is_empty(), |this| {
                    this.child(
                        div()
                            .w_full()
                            .line_clamp(3)
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(t.text_secondary)
                            .child(SharedString::from(answer)),
                    )
                })
                .when(!sources.is_empty(), |this| this.child(h_flex().w_full().flex_wrap().gap(px(6.)).children(chips))),
        )
        .child(card::footer(Some(note.into()), open.into_iter().collect(), t))
        .into_any_element()
}

/// What a fetch card shows of its page.
struct Page<'a> {
    url: &'a str,
    status: u16,
    kind: &'a str,
    size: u64,
    title: Option<&'a str>,
    quote: Option<&'a str>,
}

/// "18,204 chars" (an image: its size).
fn size_label(kind: &str, size: u64) -> String {
    if kind == "image" {
        return if size >= 1024 * 1024 { format!("{:.1} MB", size as f64 / 1_048_576.) } else { format!("{} KB", size.div_ceil(1024)) };
    }
    let grouped = crate::panes::sidebar::parts::thousands(size as usize);
    format!("{grouped} {}", if size == 1 { "char" } else { "chars" })
}

/// "HTML", "JSON", "Text", "Image": what the page was.
fn kind_label(kind: &str) -> &str {
    match kind {
        "readable text" => "HTML",
        "JSON" => "JSON",
        "text" => "Text",
        "image" => "Image",
        other => other,
    }
}

/// Why a page failed, in words.
fn status_reason(status: u16) -> String {
    match status {
        400 => "The site didn't understand the request.".into(),
        401 => "The page needs a sign-in.".into(),
        403 => "The site wouldn't show it.".into(),
        404 => "That page doesn't exist.".into(),
        410 => "That page is gone.".into(),
        429 => "The site says too many requests.".into(),
        500..=599 => "The site had an error.".into(),
        _ => format!("The site said no (HTTP {status})."),
    }
}

/// What the agent did after a call, in a sentence: its next step's line
/// ("Searching the web for “notify debouncer moved”."); `None` before it
/// does anything.
fn next_move(items: &[Item], item: usize, working: bool) -> Option<String> {
    let call = items[item + 1..].iter().find_map(|next| match next {
        Item::Tool(call) if is_work(call) => Some(call),
        _ => None,
    })?;
    let running = working && matches!(call.status, ToolStatus::Pending | ToolStatus::Running);
    let sentence = match tool(call) {
        Tool::Search => format!("{} for “{}”.", if running { "Searching the web" } else { "Searched the web" }, rest(&call.title)),
        Tool::Fetch => {
            let title = call.title.trim();
            let url = match &call.card {
                Some(ToolCard::Web(WebCard::Fetch { url, .. })) => url.as_str(),
                _ if is_url(title) => title,
                _ => rest(title),
            };
            format!("{} {} instead.", if running { "Fetching" } else { "Fetched" }, display_url(url))
        }
        _ => {
            let (verb, object) = line(call, running);
            match object {
                Object::Code(text) | Object::Note(text) | Object::Name(text) | Object::Place(text) => format!("{verb} {text}."),
                Object::Files(paths) => {
                    format!("{verb} {}.", paths.iter().map(|path| super::file_name(path)).collect::<Vec<_>>().join(", "))
                }
                _ => format!("{verb}."),
            }
        }
    };
    Some(sentence)
}

/// Cell "Reading a page": what came and how much; opened, its title and
/// first sentence. A page that failed says why and what came next.
fn fetch_card(page: &Page, body: &Body, cx: &mut Context<TaskView>) -> AnyElement {
    let t = body.t;
    let at = body.at;
    let failed = page.status >= 400;
    let shown = display_url(page.url);
    if failed {
        let next = body.view.source(at.from, cx).and_then(|source| {
            let working = crate::panes::agents_panel::task_view::turn_runs(source.read(cx));
            next_move(source.read(cx).items(), at.item, working)
        });
        let words = [Some(status_reason(page.status)), next].into_iter().flatten().collect::<Vec<_>>().join(" ");
        return card::shell(t)
            .child(card::header(
                IconName::Globe,
                "Fetched",
                Some(shown.into()),
                Some(pill(format!("HTTP {}", page.status).into(), Tone::Bad, t)),
                t,
            ))
            .child(card::body().child(
                div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_secondary).child(SharedString::from(words)),
            ))
            .into_any_element();
    }
    let open = body.view.open_steps.contains(&(at.from, at.item));
    let extract = page.title.is_some() || page.quote.is_some();
    let size = size_label(page.kind, page.size);
    let head = card::header(IconName::Globe, "Fetched", Some(shown.clone().into()), Some(pill(size.into(), Tone::Quiet, t)), t);
    let head = if extract {
        let hover = t.surface_hover;
        let (from, item) = (at.from, at.item);
        head.id(at.id("web-page"))
            .control(accesskit::Role::Button, format!("Fetched {shown}"), t)
            .aria_expanded(open)
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_card(from, item, cx)))
            .into_any_element()
    } else {
        head.into_any_element()
    };
    let url = page.url.to_string();
    let link = card::link(at.id("web-open-page"), "Open page →", t).on_click(move |_, _, cx| cx.open_url(&url)).into_any_element();
    card::shell(t)
        .child(head)
        .when(open && extract, |this| {
            this.child(
                card::body()
                    .when_some(page.title, |this, title| {
                        this.child(
                            div()
                                .w_full()
                                .truncate()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(SharedString::from(title.to_string())),
                        )
                    })
                    .when_some(page.quote, |this, quote| {
                        this.child(
                            div()
                                .w_full()
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(t.text_secondary)
                                .child(SharedString::from(quote.to_string())),
                        )
                    }),
            )
        })
        .child(card::footer(Some(format!("{} · HTTP {}", kind_label(page.kind), page.status).into()), vec![link], t))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_agents::{ItemId, ToolKind};

    use super::*;

    fn call(title: &str, status: ToolStatus, output: &str) -> ToolCall {
        ToolCall {
            id: ItemId::from(title),
            kind: if title.starts_with("computer") { ToolKind::Other } else { ToolKind::Fetch },
            title: title.into(),
            status,
            output: output.into(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        }
    }

    fn base(end: End) -> Step {
        Step {
            item: 0,
            kind: "web",
            icon: IconName::Wrench,
            verb: "".into(),
            object: Object::Nothing,
            detail: None,
            range: None,
            counts: None,
            badge: None,
            end,
            opens: false,
            shows_body: false,
            opened: None,
            time: None,
            guard_id: None,
        }
    }

    fn worded(call: &ToolCall, end: End) -> (String, Object) {
        let step = Web.step(call, base(end));
        (step.verb.to_string(), step.object)
    }

    #[test]
    fn browser_ops_read_as_what_they_did() {
        let done = End::Took(None);
        let opened = call(
            "browser: open http://localhost:4321/settings",
            ToolStatus::Done,
            "Opened tab t1.\nt1 · Settings — http://localhost:4321/settings",
        );
        assert_eq!(worded(&opened, done.clone()), ("Opened".into(), Object::Code("localhost:4321/settings".into())));
        // The result names what a ref pointed at.
        let clicked = call(
            "browser: click e12",
            ToolStatus::Done,
            "Clicked button \"Save changes\".\nt1 · Settings — http://localhost:4321/settings",
        );
        assert_eq!(worded(&clicked, done.clone()), ("Clicked".into(), Object::Name("“Save changes”".into())));
        // Before it has, the title's ref.
        let clicking = call("browser: click e12", ToolStatus::Running, "");
        assert_eq!(worded(&clicking, End::Running), ("Clicking".into(), Object::Code("e12".into())));
        assert_eq!(worded(&clicking, End::NeedsYou).0, "Wants to click");
        let typed = call("browser: type #delay", ToolStatus::Done, "Typed 6 characters into textbox \"Gutter delay\" [ref=e7].");
        assert_eq!(worded(&typed, done.clone()), ("Typed into".into(), Object::Name("“Gutter delay”".into())));
        assert_eq!(
            worded(&call("browser: press Enter", ToolStatus::Done, "Pressed Enter."), done.clone()),
            ("Pressed".into(), Object::Code("Enter".into()))
        );
        let steps = call(
            "browser: steps 3",
            ToolStatus::Done,
            "[1/3] Opening localhost:3000\nt1 · App — http://localhost:3000/\n\n[2/3] Clicking “Add”\n\n[3/3] Reading the console",
        );
        let step = Web.step(&steps, base(done.clone()));
        assert_eq!((&*step.verb, step.object.clone(), step.opens), ("Used the browser", Object::Note("3 steps".into()), true));
        assert_eq!(step_captions(&steps.output), ["[1/3] Opening localhost:3000", "[2/3] Clicking “Add”", "[3/3] Reading the console"]);
        // Saved before titles said the op: its url, opened.
        assert_eq!(
            worded(&call("browser: http://localhost:3000", ToolStatus::Done, ""), done),
            ("Opened".into(), Object::Code("localhost:3000".into()))
        );
    }

    #[test]
    fn a_console_with_errors_shows_them_with_a_count() {
        let output = "t1 console since the last check:\n[log] saving\n[page error] Uncaught TypeError: gutter is undefined (settings.tsx:88)\n[error] save failed (app.js:12)\nt1 · Settings — http://localhost:4321/settings";
        let read = call("browser: console", ToolStatus::Done, output);
        let step = Web.step(&read, base(End::Took(None)));
        assert_eq!(&*step.verb, "Read the console");
        assert_eq!(step.badge, Some(Badge::pill("2 errors", Tone::Bad)));
        assert!(step.shows_body && step.opens);
        let lines = console_lines(output);
        assert_eq!(
            lines[1],
            ConsoleLine { text: "TypeError: gutter is undefined".into(), at: Some("settings.tsx:88".into()), error: true }
        );
        assert_eq!(lines.len(), 3);
        // Nothing new: no body, and it says so.
        let quiet = Web.step(
            &call("browser: console", ToolStatus::Done, "t1: no console messages or page errors since the last check."),
            base(End::Took(None)),
        );
        assert_eq!((quiet.detail, quiet.opens, quiet.badge), (Some("nothing new".into()), false, None));
    }

    #[test]
    fn other_apps_name_the_element_and_the_window() {
        let looked = call(
            "computer: screenshot Dove Preview",
            ToolStatus::Done,
            "Screenshot of \"Dove Preview\" (dove.exe, 1280×720 px at 0,0): image 1280×720, scale 1.000.",
        );
        let step = Web.step(&looked, base(End::Took(None)));
        assert_eq!((&*step.verb, step.object.clone(), step.shows_body), ("Looked at", Object::Name("Dove Preview".into()), true));
        let click = call("computer: click Reload in Dove Preview", ToolStatus::Pending, "");
        assert_eq!(worded(&click, End::NeedsYou), ("Wants to click".into(), Object::Name("“Reload”".into())));
        assert_eq!(worded(&call("computer: click e4 in 6612", ToolStatus::Done, ""), End::Took(None)).1, Object::Code("e4".into()));
        // A point in a window: the window.
        assert_eq!(
            worded(&call("computer: type Notepad", ToolStatus::Done, ""), End::Took(None)),
            ("Typed into".into(), Object::Name("Notepad".into()))
        );
        assert_eq!(worded(&call("computer: screenshot", ToolStatus::Done, ""), End::Took(None)).1, Object::Name("your screen".into()));
    }

    #[test]
    fn a_screenshot_shows_in_the_step_that_took_it() {
        let image = |id: &str, source| Item::Image { id: id.into(), path: "a.png".into(), caption: None, width: 1280, height: 800, source };
        let shot = call("browser: screenshot", ToolStatus::Done, "Screenshot of the viewport, shown to the user in the chat.");
        let read = call("browser: console", ToolStatus::Done, "t1: no console messages.");
        let items = [
            Item::Tool(shot.clone()),
            Item::Tool(read),
            image("i1", ImageSource::Screenshot),
            Item::Assistant { id: "a".into(), text: "Here it is.".into() },
            image("i2", ImageSource::Screenshot),
            Item::Tool(shot),
            image("i3", ImageSource::File),
        ];
        // Its own call ran with another: still its.
        assert_eq!(screenshot_of(&items, 2), Some(0));
        // After an answer, an image of its own.
        assert!(!shows_image(&items, 4));
        // A file the agent showed is never a step's.
        assert!(!shows_image(&items, 6));
    }

    #[test]
    fn web_calls_split_into_searches_and_fetches() {
        assert_eq!(tool(&call("web: notify debouncer burst", ToolStatus::Running, "")), Tool::Search);
        assert_eq!(tool(&call("https://docs.rs/notify/7.0", ToolStatus::Running, "")), Tool::Fetch);
        let searching = Web.step(&call("web: notify debouncer", ToolStatus::Running, ""), base(End::Running));
        assert_eq!((&*searching.verb, searching.object), ("Searching the web", Object::Code("notify debouncer".into())));
        assert_eq!(domain("https://www.stackoverflow.com/q/1"), "stackoverflow.com");
        assert_eq!(size_label("readable text", 18_204), "18,204 chars");
        assert_eq!(size_label("readable text", 999), "999 chars");
        assert_eq!(size_label("image", 2_048), "2 KB");
        assert_eq!(cost_label(0.012), Some("$0.01".into()));
        assert_eq!(cost_label(0.001), Some("<$0.01".into()));
        assert_eq!(cost_label(0.), None);
        assert_eq!(answer_text("**notify**'s debouncer groups events.\n\nMore."), "notify's debouncer groups events.");
        assert_eq!(answer_text("It sends them once.[1][2] See [docs] and [x1]."), "It sends them once. See [docs] and [x1].");
    }

    #[test]
    fn a_failed_page_says_what_came_next() {
        let mut moved = call("web: notify debouncer moved", ToolStatus::Running, "");
        moved.kind = ToolKind::Fetch;
        let failed = call("https://docs.rs/debouncer", ToolStatus::Failed, "");
        let items = [Item::Tool(failed), Item::Thinking { id: "t".into(), text: "It moved.".into() }, Item::Tool(moved)];
        assert_eq!(next_move(&items, 0, true), Some("Searching the web for “notify debouncer moved”.".into()));
        assert_eq!(next_move(&items, 2, true), None);
        assert_eq!(status_reason(404), "That page doesn't exist.");
    }

    #[test]
    fn failed_browser_and_computer_calls_without_structured_body_return_none() {
        let click_err = call("browser: click #submit", ToolStatus::Failed, "Element #submit not found after 5000ms");
        assert_eq!(web_body(&click_err, false), None);

        let console_err = call("browser: console", ToolStatus::Failed, "Browser session is not open");
        assert_eq!(web_body(&console_err, false), None);

        let network_err = call("browser: network", ToolStatus::Failed, "Browser session is not open");
        assert_eq!(web_body(&network_err, false), None);

        let steps_err = call("browser: steps 2", ToolStatus::Failed, "Navigation timed out");
        assert_eq!(web_body(&steps_err, false), None);

        let computer_err = call("computer: click Save in Preview", ToolStatus::Failed, "Window not found");
        assert_eq!(web_body(&computer_err, false), None);

        // Structured browser output still renders its custom body.
        let console_ok = call("browser: console", ToolStatus::Done, "t1 console since the last check:\n[error] save failed (app.js:12)");
        assert!(matches!(web_body(&console_ok, false), Some(WebBody::Console(lines)) if lines.len() == 1));
        assert_eq!(web_body(&click_err, true), Some(WebBody::BrowserShots));
        assert_eq!(web_body(&computer_err, true), Some(WebBody::ComputerShots));
    }
}
