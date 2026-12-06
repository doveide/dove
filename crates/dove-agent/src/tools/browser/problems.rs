//! What went wrong on a page since the agent last heard of it, said with
//! the next result of an op on that page: uncaught exceptions, the page
//! itself or a script of it failing to load, a dev server's error overlay,
//! a page left blank by a failure; and the dialogs the tool answered so
//! the page could go on.
//!
//! The events come from the DevTools connection as they happen
//! ([`News`], kept per tab in [`super::cdp::TabEvents`]). What the page
//! shows is asked of it when the result is written: [`PROBE_JS`] returns
//! the facts ([`Facts`]), and a recogniser per dev server reads its
//! overlay out of them.

use dove_llm::Json;
use markup5ever_rcdom::Handle;

use super::cdp::clip;
use crate::tools::web::html;

/// Lines and characters of an overlay that a result quotes.
const OVERLAY_LINES: usize = 8;
const OVERLAY_CHARS: usize = 900;
const DIALOG_CHARS: usize = 300;

/// One thing to tell the agent about a tab with the next result, once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum News {
    /// An uncaught exception (or a crash), as its console line:
    /// `[page error] Uncaught TypeError: … (app.js:3)`.
    Threw(String),
    /// The page itself (`page`) or a script of it failed to load or
    /// answered an error status: `GET 500 http://localhost:5173/src/main.js`.
    Load { page: bool, line: String },
    /// A dialog the page opened and the tool answered.
    Dialog { kind: String, text: String, answer: String },
}

impl News {
    /// The dialog of `kind` (`alert`, `confirm`, `prompt`, `beforeunload`)
    /// that said `text`, accepted as every dialog is: a prompt with its
    /// `default` text.
    pub fn dialog(kind: &str, text: &str, default: &str) -> Self {
        let answer = match kind {
            "alert" => "dismissed".to_owned(),
            "confirm" => "answered OK".to_owned(),
            "prompt" if default.is_empty() => "answered with empty text (it suggested none)".to_owned(),
            "prompt" => format!("answered {:?} (the text it suggested)", clip(default, DIALOG_CHARS)),
            "beforeunload" => "allowed to leave the page".to_owned(),
            _ => "accepted".to_owned(),
        };
        News::Dialog { kind: kind.to_owned(), text: clip(text, DIALOG_CHARS), answer }
    }

    /// Something failed (a dialog didn't).
    pub fn failure(&self) -> bool {
        !matches!(self, News::Dialog { .. })
    }
}

/// Asked of the page when a result is written: the markup of every
/// element a dev server shows its errors in (the shadow tree or the
/// frame's document where it has one; without styles, scripts and
/// drawings), whether a dev server's client may run in the page, and how
/// much the body shows: the characters of its text, and the images,
/// drawings, frames and controls that take up room.
pub(super) const PROBE_JS: &str = r#"(() => {
  const markup = (html) => html.replace(/<(style|script|svg)\b[\s\S]*?<\/\1>/gi, '').replace(/\sstyle="[^"]*"/g, '').slice(0, 40000);
  const overlays = [];
  const add = (kind, html) => { if (html && html.trim()) overlays.push({ kind, html: markup(html) }); };
  for (const el of document.querySelectorAll('vite-error-overlay')) add('vite', (el.shadowRoot || el).innerHTML);
  for (const el of document.querySelectorAll('nextjs-portal')) add('next', (el.shadowRoot || el).innerHTML);
  for (const el of document.querySelectorAll('#webpack-dev-server-client-overlay')) {
    try { add('webpack', el.contentDocument ? el.contentDocument.body.innerHTML : el.innerHTML); } catch (error) {}
  }
  const dev = overlays.length > 0 || !!document.querySelector('script[src*="/@vite/client"]')
    || '__NEXT_DATA__' in window || '__next_f' in window;
  const body = document.body;
  const takesRoom = (el) => {
    if (el.id === 'webpack-dev-server-client-overlay') return false;
    const box = el.getBoundingClientRect();
    return box.width > 1 && box.height > 1 && getComputedStyle(el).visibility !== 'hidden';
  };
  const shows = body ? [...body.querySelectorAll('img,svg,canvas,video,iframe,object,embed,input,button,select,textarea')].filter(takesRoom).length : 0;
  return { overlays, dev, text: body ? body.innerText.trim().length : 0, shows };
})()"#;

/// What [`PROBE_JS`] found on a page.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Facts {
    /// `(kind, markup)` of each element a dev server shows errors in:
    /// `vite`, `next` or `webpack`.
    pub overlays: Vec<(String, String)>,
    /// A dev server's client may run in the page: an overlay may still
    /// come up.
    pub dev: bool,
    /// Characters of text the body shows.
    pub text: u64,
    /// Images, drawings, frames and controls in it that take up room.
    pub shows: u64,
}

impl Facts {
    pub fn parse(value: &Json) -> Option<Self> {
        let overlays = value["overlays"]
            .as_array()?
            .iter()
            .filter_map(|overlay| Some((overlay["kind"].as_str()?.to_owned(), overlay["html"].as_str()?.to_owned())))
            .collect();
        Some(Self {
            overlays,
            dev: value["dev"].as_bool().unwrap_or_default(),
            text: value["text"].as_u64().unwrap_or_default(),
            shows: value["shows"].as_u64().unwrap_or_default(),
        })
    }

    /// The error overlay that is up, in a few lines: whose it is, and
    /// what it says.
    pub fn overlay(&self) -> Option<String> {
        self.overlays.iter().find_map(|(kind, markup)| {
            let (whose, lines) = match kind.as_str() {
                "vite" => ("Vite's", vite(markup)?),
                "next" => ("Next.js's", next(markup)?),
                "webpack" => ("webpack-dev-server's", webpack(markup)?),
                _ => return None,
            };
            let mut text = lines.iter().take(OVERLAY_LINES).cloned().collect::<Vec<_>>().join("\n");
            if lines.len() > OVERLAY_LINES {
                text.push_str("\n[…]");
            }
            Some(format!("{whose} error overlay is up: {}", clip(&text, OVERLAY_CHARS)))
        })
    }

    /// Nothing shows in the body: no text, and nothing that takes up room.
    pub fn blank(&self) -> bool {
        self.text == 0 && self.shows == 0
    }
}

fn has(node: &Handle, attribute: &str) -> bool {
    html::attr(node, attribute).is_some()
}

/// The text of the first element under `root` that `matches`, on one line.
fn text_of(root: &Handle, matches: &dyn Fn(&Handle) -> bool) -> Option<String> {
    let text = html::lines(&html::find(root, matches)?).join(" ");
    (!text.is_empty()).then_some(text)
}

/// Vite's overlay (`<vite-error-overlay>`, its shadow tree): the message
/// with its plugin, the file, and the lines of the code frame.
fn vite(markup: &str) -> Option<Vec<String>> {
    let root = html::parse(markup);
    let part = |class: &str| {
        let classed = |node: &Handle| html::attr(node, "class").is_some_and(|classes| classes.split_whitespace().any(|name| name == class));
        html::find(&root, &|node| html::tag(node) == Some("pre") && classed(node)).map(|pre| html::lines(&pre)).unwrap_or_default()
    };
    let mut lines = vec![part("message").join(" ")];
    if lines[0].is_empty() {
        return None;
    }
    lines.extend(part("file"));
    // The frame's lines of code, without the one that only points.
    lines.extend(part("frame").into_iter().filter(|line| line.chars().any(char::is_alphabetic)));
    Some(lines)
}

/// Next.js's overlay (`<nextjs-portal>`, its shadow tree) when it shows an
/// error: what kind and where it ran, the message, the file and the line
/// it points at. The portal is in every development page (it holds the
/// dev tools' badge); only with an error up does it hold a dialog.
fn next(markup: &str) -> Option<Vec<String>> {
    let root = html::parse(markup);
    let dialog = html::find(&root, &|node| has(node, "data-nextjs-dialog"))?;
    let by_id = |id: &'static str| text_of(&dialog, &move |node| html::attr(node, "id").as_deref() == Some(id));
    let (kind, message) = (by_id("nextjs__container_errors_label"), by_id("nextjs__container_errors_desc"));
    if kind.is_none() && message.is_none() {
        // A dialog of a shape this doesn't know: its text.
        let lines = html::lines(&dialog);
        return (!lines.is_empty()).then_some(lines);
    }
    let ran = text_of(&dialog, &|node| has(node, "data-nextjs-environment-name-label")).map(|ran| format!(" ({ran})")).unwrap_or_default();
    let mut lines = vec![format!("{}{ran}: {}", kind.unwrap_or_else(|| "Error".into()), message.unwrap_or_default())];
    let frame = html::find(&dialog, &|node| has(node, "data-nextjs-codeframe"));
    if let Some(frame) = frame {
        lines.extend(text_of(&frame, &|node| has(node, "data-text")));
        let marked = text_of(&frame, &|node| has(node, "data-nextjs-codeframe-line--errored"));
        // A build error's frame is plain text; its `>` marks the line.
        let pointed = || html::find(&frame, &|node| html::tag(node) == Some("pre")).and_then(|pre| html::lines(&pre).into_iter().find(|line| line.starts_with('>')));
        lines.extend(marked.or_else(pointed));
    }
    Some(lines)
}

/// webpack-dev-server's overlay (the document of its
/// `#webpack-dev-server-client-overlay` frame): the problem it shows (its
/// kind and file, then its message), and which of how many that is.
fn webpack(markup: &str) -> Option<Vec<String>> {
    let all = html::pre_lines(&html::parse(markup));
    // `‹1 / 2›`: the overlay shows one problem at a time.
    let count = all.iter().find_map(|line| {
        let (shown, of) = line.trim_matches(['‹', '›', ' ']).split_once(" / ")?;
        Some((shown.parse::<u32>().ok()?, of.parse::<u32>().ok()?))
    });
    // Its buttons and its hint say nothing of the problem.
    let mut lines: Vec<String> = all.into_iter().filter(|line| line.chars().any(char::is_alphabetic) && !line.ends_with("to dismiss.")).collect();
    if let (Some((shown, of)), Some(first)) = (count.filter(|(_, of)| *of > 1), lines.first_mut()) {
        first.push_str(&format!(" (problem {shown} of {of})"));
    }
    (!lines.is_empty()).then_some(lines)
}

/// The lines a result ends with for `news` of its tab (in the order it
/// happened; `dropped` older ones were lost), the `overlay` that came up
/// and whether the page is `blank` after a failure. Empty when there is
/// nothing to say.
pub(super) fn report(news: &[News], dropped: usize, overlay: Option<&str>, blank: bool) -> String {
    let item = |text: &str| format!("- {}", text.replace('\n', "\n  "));
    let mut wrong: Vec<String> = news
        .iter()
        .filter_map(|news| match news {
            News::Threw(line) => Some(item(line)),
            News::Load { page: true, line } => Some(item(&format!("The page itself failed to load: {line}"))),
            News::Load { page: false, line } => Some(item(&format!("A script failed to load: {line}"))),
            News::Dialog { .. } => None,
        })
        .collect();
    wrong.extend(overlay.map(item));
    if blank {
        wrong.push(item("The page is blank: nothing shows in its body."));
    }
    let dialogs: Vec<String> = news
        .iter()
        .filter_map(|news| match news {
            News::Dialog { kind, text, answer } if text.is_empty() => Some(item(&format!("{kind}: {answer}"))),
            News::Dialog { kind, text, answer } => Some(item(&format!("{kind} {text:?}: {answer}"))),
            _ => None,
        })
        .collect();
    let mut out = Vec::new();
    if dropped > 0 {
        out.push(format!("[{dropped} earlier things on this page were dropped]"));
    }
    if !wrong.is_empty() {
        out.push("Went wrong on this page since the last result:".to_owned());
        out.append(&mut wrong);
        out.push("Read it, fix the cause, then reload and look again.".to_owned());
    }
    if !dialogs.is_empty() {
        out.push("Dialogs the page opened since the last result, answered for it:".to_owned());
        out.extend(dialogs);
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn facts(kind: &str, markup: &str) -> Facts {
        Facts { overlays: vec![(kind.to_owned(), markup.to_owned())], dev: true, text: 0, shows: 0 }
    }

    /// The overlays as [`PROBE_JS`] returned them from pages of real dev
    /// servers (the versions named; the project's folder written as
    /// `/app`, Vite's stack cut to four frames).
    #[test]
    fn each_dev_servers_overlay_is_read_for_what_it_says() {
        // Vite 8.4: a module imports a file that isn't there.
        assert_eq!(
            facts("vite", include_str!("recorded/vite-overlay.html")).overlay().as_deref(),
            Some(
                "Vite's error overlay is up: [plugin:vite:import-analysis] Failed to resolve import \"./missing.js\" from \
                 \"src/main.js\". Does the file exist?\n\
                 /app/src/main.js:1:24\n\
                 1 | import { render } from './missing.js'\n\
                 3 | render(document.getElementById('app'))"
            )
        );
        // Next.js 16.5: a server component threw while it rendered.
        assert_eq!(
            facts("next", include_str!("recorded/next-runtime-overlay.html")).overlay().as_deref(),
            Some(
                "Next.js's error overlay is up: Runtime TypeError (Server): Cannot read properties of undefined (reading \
                 'map')\n\
                 app\\page.js (3:21) @ Page\n\
                 > 3 | return <ul>{items.map((item) => <li key={item}>{item}</li>)}</ul>;"
            )
        );
        // Next.js 16.5: the page doesn't compile.
        assert_eq!(
            facts("next", include_str!("recorded/next-build-overlay.html")).overlay().as_deref(),
            Some("Next.js's error overlay is up: Build Error: Expected '>', got '}'\n./app/page.js (4:1)\n> 4 | }")
        );
        // Next.js 16.5, a page that works: the portal holds only the dev
        // tools' badge.
        assert_eq!(facts("next", include_str!("recorded/next-idle-portal.html")).overlay(), None);
        // webpack-dev-server 6.1: the entry imports a module that isn't
        // there; the first of its two problems is the one shown.
        assert_eq!(
            facts("webpack", include_str!("recorded/webpack-overlay.html")).overlay().as_deref(),
            Some(
                "webpack-dev-server's error overlay is up: ERROR in Uncaught runtime error: Cannot find module './missing' \
                 (problem 1 of 2)\n\
                 Error: Cannot find module './missing'\n\
                 at webpackMissingModule (webpack://wds/./src/index.js?:2:52)\n\
                 at eval (webpack://wds/./src/index.js?:2:136)\n\
                 at ./src/index.js (http://127.0.0.1:5312/main.js:19:1)\n\
                 at __webpack_require__ (http://127.0.0.1:5312/main.js:262:32)\n\
                 at http://127.0.0.1:5312/main.js:1391:37\n\
                 at http://127.0.0.1:5312/main.js:1393:12"
            )
        );
        // An overlay element with nothing in it this knows, and a kind it
        // doesn't: no overlay.
        assert_eq!(facts("vite", "<div class=\"backdrop\"></div>").overlay(), None);
        assert_eq!(facts("parcel", "<pre class=\"message\">boom</pre>").overlay(), None);
    }

    #[test]
    fn the_probes_answer_is_read_and_a_blank_page_is_one_that_shows_nothing() {
        let answer = json!({ "overlays": [{ "kind": "vite", "html": "<pre class=\"message\">boom</pre>" }], "dev": true, "text": 0, "shows": 0 });
        let read = Facts::parse(&answer).unwrap();
        assert_eq!(read, Facts { overlays: vec![("vite".into(), "<pre class=\"message\">boom</pre>".into())], dev: true, text: 0, shows: 0 });
        assert_eq!(read.overlay().as_deref(), Some("Vite's error overlay is up: boom"));
        assert!(read.blank(), "an overlay is not the page's content");
        let shows = |text: u64, shows: u64| Facts { text, shows, ..Facts::default() }.blank();
        assert!(shows(0, 0));
        assert!(!shows(12, 0), "text");
        assert!(!shows(0, 1), "a canvas, an image, a field: no text, and not blank");
        // The page was between two documents: no answer.
        assert_eq!(Facts::parse(&json!(null)), None);
    }

    #[test]
    fn a_result_says_what_went_wrong_and_which_dialogs_were_answered_in_order() {
        assert_eq!(report(&[], 0, None, false), "");
        let news = [
            News::dialog("confirm", "Delete everything?", ""),
            News::Load { page: false, line: "GET 404 http://localhost:5173/app.js".into() },
            News::Threw("[page error] Uncaught ReferenceError: render is not defined (index.html:9)".into()),
            News::dialog("prompt", "Your name?", "Ann"),
            News::dialog("prompt", "Coupon?", ""),
            News::dialog("alert", "Saved", ""),
            News::dialog("beforeunload", "", ""),
        ];
        assert!(news[1].failure() && news[2].failure() && !news[0].failure());
        assert_eq!(
            report(&news, 0, Some("Vite's error overlay is up: boom\nsrc/main.js:1:1"), true),
            "Went wrong on this page since the last result:\n\
             - A script failed to load: GET 404 http://localhost:5173/app.js\n\
             - [page error] Uncaught ReferenceError: render is not defined (index.html:9)\n\
             - Vite's error overlay is up: boom\n  src/main.js:1:1\n\
             - The page is blank: nothing shows in its body.\n\
             Read it, fix the cause, then reload and look again.\n\
             Dialogs the page opened since the last result, answered for it:\n\
             - confirm \"Delete everything?\": answered OK\n\
             - prompt \"Your name?\": answered \"Ann\" (the text it suggested)\n\
             - prompt \"Coupon?\": answered with empty text (it suggested none)\n\
             - alert \"Saved\": dismissed\n\
             - beforeunload: allowed to leave the page"
        );
        // Dialogs alone are no failure; the page's own document failing is.
        assert_eq!(
            report(&news[..1], 0, None, false),
            "Dialogs the page opened since the last result, answered for it:\n- confirm \"Delete everything?\": answered OK"
        );
        assert_eq!(
            report(&[News::Load { page: true, line: "GET 500 http://localhost:3000/".into() }], 2, None, false),
            "[2 earlier things on this page were dropped]\n\
             Went wrong on this page since the last result:\n\
             - The page itself failed to load: GET 500 http://localhost:3000/\n\
             Read it, fix the cause, then reload and look again."
        );
    }
}
