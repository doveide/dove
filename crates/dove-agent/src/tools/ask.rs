//! `ask`: the agent puts questions to the user and waits for the answers.
//!
//! Each question becomes one dialog in dove's Needs you list (and the
//! composer's dock): its options as buttons, ticks when it takes several,
//! "Other…" with a field when the user may write their own answer, and
//! Dismiss. The view answers with [`ask_reply`]; [`AskQuestion::answer`]
//! reads it back. The tool returns one line per question, `id: answer`.

use std::{collections::HashSet, sync::Arc};

#[cfg(doc)]
use dove_agent_model::ask_reply;
use dove_agent_model::{Approval, ApprovalKind, ApprovalOption, parse_ask_reply};
use dove_llm::{Json, ToolSpec};
use serde_json::json;

use super::{Concurrency, Tier, Tool, ToolCx, ToolOutput, ToolTier, util};

/// What the tool returns when nobody answered.
pub const DISMISSED: &str = "The user dismissed the questions.";
/// The answer of a question the user dismissed while answering others.
pub const UNANSWERED: &str = "(dismissed, no answer)";
/// The option id of a written answer ("Other…").
pub const TYPED_OPTION: &str = "other";
/// The option id of Dismiss.
pub const DISMISS_OPTION: &str = "dismiss";
/// Questions in one call: a short form, not a survey.
const MAX_QUESTIONS: usize = 8;

const DESCRIPTION: &str = "Ask the user one or more questions and wait for the answers. Use it when \
the work can't go on without a decision only the user can make: a choice between approaches, a \
requirement nobody wrote down, which of several matches they meant. Look up what your tools can \
find instead of asking it, and put everything you need into one call.\n\n\
Each question appears in dove's Needs you list:\n\
- `id`: a short key; its answer comes back under it.\n\
- `text`: the question itself.\n\
- `detail`: optionally, one or two sentences of what the user needs to know to answer (what is true now).\n\
- `options`: the choices, each a `label` and optionally a `detail` (one line on what it implies).\n\
- `multiple`: the user may take several options.\n\
- `other`: the user may write an answer of their own instead (default true). A question without \
options takes a written answer only.\n\
- `recommended`: the label of the option you suggest; it is listed first and marked.\n\n\
The reply has one line per question, `id: answer`: several options joined with `, `, written answers \
in quotes. The user may dismiss a question instead (its line reads `id: (dismissed, no answer)`) or all \
of them; then go on with your best judgment, or stop and say what you need.\n\n\
Example: {\"questions\": [{\"id\": \"target\", \"text\": \"Which platforms should the release build cover?\", \"options\": \
[{\"label\": \"Windows only\", \"detail\": \"what the CI already builds\"}, {\"label\": \"Windows and Linux\"}], \
\"multiple\": false, \"recommended\": \"Windows only\"}]}";

/// One choice of a question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskOption {
    pub label: String,
    /// What taking it implies, in a line.
    pub detail: Option<String>,
}

/// One question as the agent asked it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskQuestion {
    /// The key its answer comes back under.
    pub id: String,
    pub text: String,
    /// What the user needs to know to answer, under the question.
    pub detail: Option<String>,
    pub options: Vec<AskOption>,
    /// Several options may be taken together.
    pub multiple: bool,
    /// The user may write an answer of their own.
    pub other: bool,
    /// The index of the option the agent suggests.
    pub recommended: Option<usize>,
}

/// The user's answer to one question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskAnswer {
    /// The question's id.
    pub id: String,
    /// The labels of the options taken, in the question's order.
    pub picked: Vec<String>,
    /// What the user wrote, when they wrote something.
    pub typed: Option<String>,
}

impl AskQuestion {
    /// The question as a dialog with id `id`: one option per choice (the
    /// recommended one first, ids are the choices' indices), then "Other…"
    /// when the user may write, then Dismiss. The dialog's detail is the
    /// question's, then the choices' details, a line each.
    pub fn approval(&self, id: Arc<str>) -> Approval {
        let kind = if self.multiple { ApprovalKind::Pick } else { ApprovalKind::Choice };
        let mut order: Vec<usize> = (0..self.options.len()).collect();
        if let Some(first) = self.recommended {
            order.retain(|&at| at != first);
            order.insert(0, first);
        }
        let mut options: Vec<ApprovalOption> = order
            .iter()
            .map(|&at| {
                let label = &self.options[at].label;
                let label = if self.recommended == Some(at) { format!("{label} (recommended)") } else { label.clone() };
                ApprovalOption { id: at.to_string().into(), label, kind }
            })
            .collect();
        if self.other {
            let label = if self.options.is_empty() { "Answer…" } else { "Other…" };
            options.push(ApprovalOption { id: TYPED_OPTION.into(), label: label.into(), kind: ApprovalKind::Typed });
        }
        options.push(ApprovalOption { id: DISMISS_OPTION.into(), label: "Dismiss".into(), kind: ApprovalKind::RejectOnce });
        let details: Vec<String> = self
            .detail
            .iter()
            .cloned()
            .chain(order.iter().filter_map(|&at| {
                let option = &self.options[at];
                option.detail.as_ref().map(|detail| format!("{}: {detail}", option.label))
            }))
            .collect();
        Approval {
            id,
            title: self.text.clone(),
            detail: (!details.is_empty()).then(|| details.join("\n")),
            tool: None,
            request: None,
            expires_at: None,
            options,
        }
    }

    /// What the view's `reply` answers; `None` when it is no answer (Dismiss,
    /// an unknown option, several where one is asked for, nothing at all).
    pub fn answer(&self, reply: &str) -> Option<AskAnswer> {
        let (ids, typed) = parse_ask_reply(reply);
        let mut picked =
            ids.iter().map(|id| id.parse::<usize>().ok().filter(|&at| at < self.options.len())).collect::<Option<Vec<usize>>>()?;
        picked.sort_unstable();
        picked.dedup();
        let given = picked.len() + usize::from(typed.is_some());
        if given == 0 || (typed.is_some() && !self.other) || (!self.multiple && given > 1) {
            return None;
        }
        Some(AskAnswer {
            id: self.id.clone(),
            picked: picked.into_iter().map(|at| self.options[at].label.clone()).collect(),
            typed: typed.map(str::to_owned),
        })
    }
}

impl AskAnswer {
    /// `id: SQLite`, `id: auth, billing`, `id: "in memory"`.
    fn line(&self) -> String {
        let mut parts = self.picked.clone();
        parts.extend(self.typed.as_deref().map(util::json_quote));
        format!("{}: {}", self.id, parts.join(", "))
    }
}

/// The answers as the agent reads them, one line per question of `ids`
/// (a question with none was dismissed); [`DISMISSED`] when none came.
pub fn render_answers(ids: &[String], answers: Option<&[AskAnswer]>) -> String {
    match answers {
        Some(answers) if !answers.is_empty() => ids
            .iter()
            .map(|id| answers.iter().find(|answer| answer.id == *id).map_or_else(|| format!("{id}: {UNANSWERED}"), AskAnswer::line))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => DISMISSED.to_owned(),
    }
}

fn parse_option(at: usize, option: &Json) -> Result<AskOption, String> {
    let (label, detail) = match option {
        Json::String(label) => (Some(label.as_str()), None),
        _ => (util::str_arg(option, "label"), util::str_arg(option, "detail")),
    };
    let label = label.map(str::trim).filter(|label| !label.is_empty()).ok_or(format!("options[{at}] needs a `label`."))?;
    let detail = detail.map(str::trim).filter(|detail| !detail.is_empty()).map(str::to_owned);
    Ok(AskOption { label: label.to_owned(), detail })
}

fn parse_question(at: usize, question: &Json) -> Result<AskQuestion, String> {
    let field = |key: &str| util::str_arg(question, key).map(str::trim).filter(|value| !value.is_empty());
    let id = field("id").ok_or(format!("questions[{at}] needs an `id`."))?;
    let text = field("text").ok_or(format!("questions[{at}] (`{id}`) needs its `text`."))?;
    let options = match question.get("options") {
        None | Some(Json::Null) => Vec::new(),
        Some(Json::Array(options)) => options
            .iter()
            .enumerate()
            .map(|(n, option)| parse_option(n, option))
            .collect::<Result<_, _>>()
            .map_err(|error| format!("questions[{at}] (`{id}`): {error}"))?,
        Some(_) => return Err(format!("questions[{at}] (`{id}`): `options` must be a list.")),
    };
    let mut labels = HashSet::new();
    if let Some(twice) = options.iter().find(|option| !labels.insert(option.label.as_str())) {
        return Err(format!("questions[{at}] (`{id}`) lists `{}` twice.", twice.label));
    }
    let multiple = util::bool_arg(question, "multiple").unwrap_or(false);
    let other = util::bool_arg(question, "other").unwrap_or(true);
    if options.is_empty() && !other {
        return Err(format!(
            "questions[{at}] (`{id}`) has no options and no room for a written answer: add `options` or leave `other` on."
        ));
    }
    if options.is_empty() && multiple {
        return Err(format!("questions[{at}] (`{id}`): `multiple` needs `options`."));
    }
    let recommended = match field("recommended") {
        None => None,
        Some(label) => Some(
            options
                .iter()
                .position(|option| option.label == label)
                .ok_or(format!("questions[{at}] (`{id}`): `recommended` must be one of the option labels, not `{label}`."))?,
        ),
    };
    let detail = field("detail").map(str::to_owned);
    Ok(AskQuestion { id: id.to_owned(), text: text.to_owned(), detail, options, multiple, other, recommended })
}

fn parse_questions(args: &Json) -> Result<Vec<AskQuestion>, String> {
    let questions = args
        .get("questions")
        .and_then(Json::as_array)
        .filter(|questions| !questions.is_empty())
        .ok_or("`questions` must be a list with at least one question.")?;
    if questions.len() > MAX_QUESTIONS {
        return Err(format!("At most {MAX_QUESTIONS} questions at once; ask the most important first."));
    }
    let questions = questions.iter().enumerate().map(|(at, question)| parse_question(at, question)).collect::<Result<Vec<_>, _>>()?;
    let mut ids = HashSet::new();
    if let Some(twice) = questions.iter().find(|question| !ids.insert(question.id.as_str())) {
        return Err(format!("Two questions have the id `{}`; each needs its own.", twice.id));
    }
    Ok(questions)
}

pub struct AskTool;

impl Tool for AskTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ask".into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "questions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "text": { "type": "string" },
                                "detail": { "type": "string" },
                                "options": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "label": { "type": "string" },
                                            "detail": { "type": "string" }
                                        },
                                        "required": ["label"]
                                    }
                                },
                                "multiple": { "type": "boolean" },
                                "other": { "type": "boolean" },
                                "recommended": { "type": "string" }
                            },
                            "required": ["id", "text"]
                        }
                    }
                },
                "required": ["questions"],
                "additionalProperties": false
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        // Asking changes nothing; the questions are the approval.
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn concurrency(&self, _args: &Json) -> Concurrency {
        // One set of questions at a time: the user answers them together.
        Concurrency::Exclusive
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        match parse_questions(&args) {
            Ok(questions) => {
                let ids: Vec<String> = questions.iter().map(|question| question.id.clone()).collect();
                util::ok(render_answers(&ids, cx.ui.ask(questions).as_deref()))
            }
            Err(message) => util::err(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_agent_model::ask_reply;

    use super::*;
    use crate::tools::testing::Harness;

    fn question(args: Json) -> AskQuestion {
        parse_questions(&json!({ "questions": [args] })).unwrap().remove(0)
    }

    fn refused(args: Json) -> String {
        parse_questions(&args).unwrap_err()
    }

    #[test]
    fn questions_parse_with_their_defaults() {
        let q = question(json!({ "id": "db", "text": "Which?", "options": [{ "label": "SQLite", "detail": "one file" }, "Redis"] }));
        assert_eq!(
            q.options,
            [AskOption { label: "SQLite".into(), detail: Some("one file".into()) }, AskOption { label: "Redis".into(), detail: None },]
        );
        assert!(!q.multiple && q.other && q.recommended.is_none(), "{q:?}");
        let q =
            question(json!({ "id": "db", "text": "Which?", "options": ["a", "b"], "recommended": "b", "multiple": true, "other": false }));
        assert!(q.multiple && !q.other && q.recommended == Some(1), "{q:?}");
        let free = question(json!({ "id": "name", "text": "What should it be called?" }));
        assert!(free.options.is_empty() && free.other);
    }

    #[test]
    fn malformed_questions_are_refused_with_the_reason() {
        assert!(refused(json!({})).contains("`questions`"));
        assert!(refused(json!({ "questions": [] })).contains("at least one"));
        assert!(refused(json!({ "questions": [{ "text": "?" }] })).contains("needs an `id`"));
        assert!(refused(json!({ "questions": [{ "id": "a" }] })).contains("needs its `text`"));
        assert!(refused(json!({ "questions": [{ "id": "a", "text": "?", "options": [{}] }] })).contains("options[0] needs a `label`"));
        assert!(refused(json!({ "questions": [{ "id": "a", "text": "?", "options": ["x", "x"] }] })).contains("`x` twice"));
        assert!(refused(json!({ "questions": [{ "id": "a", "text": "?", "other": false }] })).contains("no options"));
        assert!(refused(json!({ "questions": [{ "id": "a", "text": "?", "multiple": true }] })).contains("`multiple` needs"));
        assert!(refused(json!({ "questions": [{ "id": "a", "text": "?", "options": ["x"], "recommended": "y" }] })).contains("not `y`"));
        assert!(refused(json!({ "questions": [{ "id": "a", "text": "?" }, { "id": "a", "text": "!" }] })).contains("id `a`"));
        let many: Vec<Json> = (0..9).map(|n| json!({ "id": n.to_string(), "text": "?" })).collect();
        assert!(refused(json!({ "questions": many })).contains("At most 8"));
    }

    #[test]
    fn a_question_becomes_a_dialog_with_the_recommended_choice_first() {
        let q = question(json!({ "id": "db", "text": "Which store?", "detail": "Nothing is stored yet.", "recommended": "Redis",
            "options": [{ "label": "SQLite", "detail": "one file" }, { "label": "Redis", "detail": "a server" }] }));
        let dialog = q.approval("ask-1-0".into());
        assert_eq!(dialog.title, "Which store?");
        assert_eq!(dialog.detail.as_deref(), Some("Nothing is stored yet.\nRedis: a server\nSQLite: one file"));
        let options: Vec<(&str, &str, ApprovalKind)> = dialog.options.iter().map(|o| (&*o.id, o.label.as_str(), o.kind)).collect();
        assert_eq!(
            options,
            [
                ("1", "Redis (recommended)", ApprovalKind::Choice),
                ("0", "SQLite", ApprovalKind::Choice),
                (TYPED_OPTION, "Other…", ApprovalKind::Typed),
                (DISMISS_OPTION, "Dismiss", ApprovalKind::RejectOnce),
            ]
        );
        let several = question(json!({ "id": "f", "text": "Which?", "options": ["a", "b"], "multiple": true, "other": false }));
        let kinds: Vec<ApprovalKind> = several.approval("x".into()).options.iter().map(|o| o.kind).collect();
        assert_eq!(kinds, [ApprovalKind::Pick, ApprovalKind::Pick, ApprovalKind::RejectOnce]);
        let free = question(json!({ "id": "name", "text": "Name?" })).approval("x".into());
        assert_eq!(free.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), ["Answer…", "Dismiss"]);
        assert_eq!(free.detail, None);
    }

    #[test]
    fn replies_are_read_back_against_the_question() {
        let one = question(json!({ "id": "db", "text": "?", "options": ["SQLite", "Redis"] }));
        let answer = |q: &AskQuestion, reply: &str| q.answer(reply).map(|a| (a.picked, a.typed));
        assert_eq!(answer(&one, "1"), Some((vec!["Redis".to_owned()], None)));
        assert_eq!(answer(&one, &ask_reply(&[], Some("  in memory "))), Some((vec![], Some("in memory".to_owned()))));
        assert_eq!(answer(&one, "0,1"), None, "one choice asked for");
        assert_eq!(answer(&one, &ask_reply(&["0"], Some("too"))), None, "a choice or a written answer");
        for no in ["", "2", DISMISS_OPTION, TYPED_OPTION, "deny", "\n  "] {
            assert_eq!(answer(&one, no), None, "{no:?}");
        }
        let several = question(json!({ "id": "f", "text": "?", "options": ["auth", "billing", "docs"], "multiple": true }));
        assert_eq!(
            answer(&several, &ask_reply(&["2", "0", "2"], Some("search"))),
            Some((vec!["auth".to_owned(), "docs".to_owned()], Some("search".to_owned())))
        );
        let closed = question(json!({ "id": "f", "text": "?", "options": ["a"], "other": false }));
        assert_eq!(answer(&closed, &ask_reply(&[], Some("mine"))), None);
    }

    #[test]
    fn answers_come_back_a_line_per_question() {
        let mut h = Harness::new();
        h.answers = Some(vec![
            AskAnswer { id: "db".into(), picked: vec!["SQLite".into()], typed: None },
            AskAnswer { id: "features".into(), picked: vec!["auth".into(), "billing".into()], typed: Some("say \"hi\"".into()) },
            AskAnswer { id: "name".into(), picked: vec![], typed: Some("Swallow".into()) },
        ]);
        let args = json!({ "questions": [
            { "id": "db", "text": "Which store?", "options": ["SQLite", "Redis"] },
            { "id": "features", "text": "Which features?", "options": ["auth", "billing"], "multiple": true },
            { "id": "name", "text": "Its name?" }
        ] });
        let out = AskTool.run(args, &h.cx());
        assert!(!out.is_error);
        assert_eq!(h.text(&out), "db: SQLite\nfeatures: auth, billing, \"say \\\"hi\\\"\"\nname: \"Swallow\"");
        assert_eq!(h.asked.lock().unwrap().len(), 3);
    }

    #[test]
    fn a_dismissed_question_reads_as_unanswered_beside_the_answers() {
        let mut h = Harness::new();
        h.answers = Some(vec![AskAnswer { id: "store".into(), picked: vec!["SQLite".into()], typed: None }]);
        let args = json!({ "questions": [
            { "id": "name", "text": "What should the binary be called?" },
            { "id": "store", "text": "Which store?", "options": ["JSON", "SQLite"] }
        ] });
        let out = AskTool.run(args, &h.cx());
        assert_eq!(h.text(&out), format!("name: {UNANSWERED}\nstore: SQLite"));
    }

    #[test]
    fn a_dismissal_says_so_and_bad_input_never_reaches_the_user() {
        let h = Harness::new();
        let out = AskTool.run(json!({ "questions": [{ "id": "q", "text": "?" }] }), &h.cx());
        assert!(!out.is_error);
        assert_eq!(h.text(&out), DISMISSED);
        let out = AskTool.run(json!({ "questions": [{ "id": "q" }] }), &h.cx());
        assert!(out.is_error);
        assert_eq!(h.asked.lock().unwrap().len(), 1, "the malformed call asked nothing");
    }

    #[test]
    fn the_description_shows_one_example_that_parses() {
        let example = DESCRIPTION.split("Example: ").nth(1).unwrap();
        assert!(!example.contains("Example"));
        let questions = parse_questions(&serde_json::from_str(example).unwrap()).unwrap();
        assert_eq!(questions[0].recommended, Some(0));
    }
}
