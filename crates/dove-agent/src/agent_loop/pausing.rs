//! When a request can't go on (sheet "When a run can't continue"): a key
//! stopped working, the provider is down, dove is offline, the input is too
//! much for the model, the model was retired. Instead of failing the turn
//! (and with it a flow's step and the run), the agent pauses where it is,
//! its work kept, and asks how to go on: the same model through another
//! provider that is connected, another model, keep waiting, or stop and
//! keep what's done. It goes on by itself when a new key for the provider
//! appears, when the provider answers again after an outage, or when the
//! provider it was offered to connect is connected.
//!
//! A provider that asks dove to slow down is waited out as before; a wait
//! that takes a while shows as "Waiting on Anthropic" ([`Agent::wait_out`]),
//! with the same model through another provider to use now.
//!
//! The approval's id contains [`PAUSE_ID`]; the UI draws its card. Its
//! detail is why on the first line ("Anthropic key not valid"), what the
//! provider said on the second, and the card's facts on the third
//! (`kind=down;who=Reverser;provider=OpenRouter;…`, [`facts`]). A flow's
//! run records the pause and how it went on.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agent_model::{Approval, ApprovalKind, ApprovalOption, Event, NodePath, NoticeLevel, Status, parse_ask_reply};
use dove_llm::{ErrorClass, FailureKind, Model, failure_kind};

use super::Agent;

/// What the id of a pause's approval contains.
pub(crate) const PAUSE_ID: &str = "pause-";
/// How often a pause looks for a new key.
const LOOK_EVERY: Duration = Duration::from_secs(20);
/// How often one request goes again by itself because the provider or the
/// network looks back: one that keeps failing after that waits for you
/// instead of being sent (and paid for) without end.
pub(super) const MAX_AUTO_RESUMES: u32 = 3;
/// A wait on a busy provider this long shows its card.
const SHOW_WAIT: Duration = Duration::from_secs(10);

/// Why a request can't go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trouble {
    Key,
    Down,
    Offline,
    TooBig,
    Retired,
}

impl Trouble {
    fn kind(self) -> &'static str {
        match self {
            Trouble::Key => "key",
            Trouble::Down => "down",
            Trouble::Offline => "offline",
            Trouble::TooBig => "toobig",
            Trouble::Retired => "retired",
        }
    }
}

/// How a pause ended.
pub(super) enum Paused {
    /// Send the request again (the model may have changed).
    Again,
    /// The provider or the network looks back: the request goes again by
    /// itself, once.
    Back,
    /// Fail the turn as before: what was done is kept.
    Stop,
    /// The step before sends less ("Have Analyst send less"): this turn
    /// ends, and the step runs again on what it sends next. Why it ended.
    SentBack(String),
}

/// The trouble an error is, if it is one a pause can wait out.
pub(crate) fn trouble(class: ErrorClass, error: &str) -> Option<Trouble> {
    let text = error.to_lowercase();
    match class {
        ErrorClass::Auth => Some(Trouble::Key),
        ErrorClass::Overflow => Some(Trouble::TooBig),
        ErrorClass::Retryable => {
            const OFFLINE: &[&str] = &[
                "dns",
                "failed to lookup",
                "no such host",
                "network is unreachable",
                "network unreachable",
                "name or service not known",
                "nodename nor servname",
            ];
            Some(if OFFLINE.iter().any(|word| text.contains(word)) { Trouble::Offline } else { Trouble::Down })
        }
        ErrorClass::Fatal => {
            let gone = ["not found", "does not exist", "no longer", "deprecated", "retired", "decommissioned", "no endpoints"]
                .iter()
                .any(|word| text.contains(word));
            (text.contains("model") && gone).then_some(Trouble::Retired)
        }
        // Still refused after its images were made smaller and removed:
        // waiting doesn't change the request.
        ErrorClass::ImageTooLarge { .. } => None,
    }
}

/// A provider asking dove to slow down (rather than one that is down).
pub(crate) fn rate_limited(error: &str) -> bool {
    let text = error.to_lowercase();
    ["429", "rate limit", "rate_limit", "too many requests", "overloaded", "slow down", "retry after"]
        .iter()
        .any(|word| text.contains(word))
}

/// "Anthropic", "OpenRouter", "DeepSeek".
pub(crate) fn provider_name(provider: &str) -> String {
    match provider {
        "openrouter" => "OpenRouter".into(),
        "openai" => "OpenAI".into(),
        "deepseek" => "DeepSeek".into(),
        "xai" => "xAI".into(),
        "github-copilot" | "copilot" => "GitHub Copilot".into(),
        "google" | "gemini" => "Google".into(),
        other => {
            let mut chars = other.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    }
}

/// A provider's status page ("status.openrouter.ai").
pub(crate) fn status_page(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "anthropic" => "status.anthropic.com",
        "openai" => "status.openai.com",
        "openrouter" => "status.openrouter.ai",
        "deepseek" => "status.deepseek.com",
        "xai" => "status.x.ai",
        "mistral" => "status.mistral.ai",
        "groq" => "groqstatus.com",
        "github-copilot" | "copilot" => "www.githubstatus.com",
        "google" | "gemini" => "aistudio.google.com/status",
        _ => return None,
    })
}

/// "401 · invalid x-api-key" from "HTTP 401: {"error":{"message":"invalid x-api-key"}}".
pub(crate) fn short_error(error: &str) -> String {
    let error = error.trim();
    let (status, rest) = match error.strip_prefix("HTTP ") {
        Some(rest) => {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            (Some(digits.clone()), rest[digits.len()..].trim_start_matches([':', ' ']))
        }
        None => (None, error),
    };
    let message = serde_json::from_str::<serde_json::Value>(rest)
        .ok()
        .and_then(|json| json.pointer("/error/message").or_else(|| json.get("message")).and_then(|m| m.as_str().map(str::to_owned)))
        .unwrap_or_else(|| rest.lines().next().unwrap_or("").to_owned());
    let message: String = message.chars().take(120).collect();
    match status {
        Some(status) if !status.is_empty() => format!("{status} · {message}"),
        _ => message,
    }
}

/// The card's facts line: `key=value` pairs joined by `;` (values without
/// `;`, `=` or line breaks).
pub(crate) fn facts(pairs: &[(&str, String)]) -> String {
    pairs
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| format!("{key}={}", value.replace([';', '=', '\n', '\r'], " ")))
        .collect::<Vec<_>>()
        .join(";")
}

/// "240K", "1M", "1.5M".
pub(crate) fn tokens_short(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let millions = tokens as f64 / 1e6;
        if (millions - millions.round()).abs() < 0.05 { format!("{}M", millions.round() as u64) } else { format!("{millions:.1}M") }
    } else {
        format!("{}K", (tokens as f64 / 1e3).round() as u64)
    }
}

/// The largest token count an overflow error names ("prompt is too long:
/// 240000 tokens > 200000 maximum").
pub(crate) fn said_tokens(error: &str) -> Option<u64> {
    error.split(|c: char| !c.is_ascii_digit()).filter_map(|digits| digits.parse::<u64>().ok()).filter(|n| *n >= 1000).max()
}

/// Unix milliseconds now.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64)
}

/// The letters and digits of a model's name ("Claude Opus 5.5" = "claude-opus-5-5").
fn name_key(model: &Model) -> String {
    let name = if model.name.is_empty() { model.id.rsplit('/').next().unwrap_or(&model.id).to_owned() } else { model.name.to_string() };
    name.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect()
}

/// Two models are the same one under different providers: their names, or
/// their ids without the vendor ("anthropic/claude-opus-5.5" =
/// "claude-opus-5-5"), match with only letters and digits.
fn same_model(a: &Model, b: &Model) -> bool {
    let id_key = |model: &Model| {
        model.id.rsplit('/').next().unwrap_or(&model.id).to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect::<String>()
    };
    a.provider != b.provider && (name_key(a) == name_key(b) || id_key(a) == id_key(b))
}

/// The model that replaced a retired one: the same provider's newest of the
/// same family ("DeepSeek V4.1" for "DeepSeek V4").
pub(crate) fn successor<'a>(retired: &Model, models: &'a [Model]) -> Option<&'a Model> {
    let key = name_key(retired);
    let family = key.trim_end_matches(|c: char| c.is_ascii_digit());
    models
        .iter()
        .filter(|model| model.provider == retired.provider && model.id != retired.id)
        .filter(|model| {
            let other = name_key(model);
            other.starts_with(family) && other > key
        })
        .max_by(|a, b| name_key(a).cmp(&name_key(b)))
}

/// Whether the server at `url` answers again: any reply but a server
/// error, within 5 s, asked through the client the requests go through (so
/// through the proxy they use).
fn reachable(url: &str) -> bool {
    let asked = dove_llm::http::agent().get(url).config().timeout_global(Some(Duration::from_secs(5))).build().call();
    asked.is_ok_and(|response| !response.status().is_server_error())
}

impl Agent {
    /// Whether someone can answer a pause of this agent.
    pub(super) fn can_pause(&self) -> bool {
        self.shared.hooks.pause_on_trouble && !self.closed && !self.abort.is_aborted() && !(self.headless && self.desk.is_none())
    }

    /// The id of this agent's next pause of `kind` ("Reverser-pause-wait-3").
    pub(super) fn pause_id(&mut self, kind: &str) -> Arc<str> {
        self.approvals_requested += 1;
        let n = self.approvals_requested;
        match &self.agent_name {
            Some(name) => format!("{name}-{PAUSE_ID}{kind}{n}").into(),
            None => format!("{PAUSE_ID}{kind}{n}").into(),
        }
    }

    /// Who the pause is about: the flow step, else the agent's name.
    pub(super) fn step_name(&self) -> Option<String> {
        self.node
            .as_ref()
            .and_then(|node| self.flow_run.as_ref().map(|run| run.title(node)))
            .or_else(|| self.agent_name.as_deref().map(str::to_owned))
    }

    /// Show `approval` (relayed through the desk for a worker); whether it was relayed.
    pub(super) fn raise(&mut self, approval: Approval) -> bool {
        match (&self.desk, self.headless) {
            (Some(desk), true) => {
                (self.emit)(Event::ApprovalRequested(approval.clone()));
                desk.request(approval, self.tx.clone());
                true
            }
            _ => {
                (self.emit)(Event::ApprovalRequested(approval));
                false
            }
        }
    }

    /// Take `id` down again.
    pub(super) fn lower(&mut self, id: &Arc<str>, relayed: bool) {
        if relayed && let Some(desk) = &self.desk {
            desk.withdraw(id);
        }
        (self.emit)(Event::ApprovalResolved { id: id.clone() });
    }

    /// The answer to `id`, if it came.
    fn answer_to(&mut self, id: &Arc<str>) -> Option<Arc<str>> {
        let at = self.answers.iter().position(|(approval, _)| approval == id)?;
        self.answers.remove(at).map(|(_, reply)| reply)
    }

    /// Ask `approval` and wait for the answer, the agent needing you
    /// meanwhile; `None` when it was stopped instead.
    pub(super) fn hold(&mut self, approval: Approval) -> Option<Arc<str>> {
        let id = approval.id.clone();
        let relayed = self.raise(approval);
        self.set_status(Status::NeedsYou);
        let reply = loop {
            if self.abort.is_aborted() || self.closed {
                break None;
            }
            if let Some(reply) = self.answer_to(&id) {
                break Some(reply);
            }
            if let Some(message) = self.next(Some(Instant::now() + Duration::from_secs(1))) {
                self.background(message);
            }
        };
        self.lower(&id, relayed);
        if !self.abort.is_aborted() {
            self.set_status(Status::Working);
        }
        reply
    }

    /// Models the same as `model` under another provider: connected ones
    /// first, then ones that need a key.
    fn elsewhere(&self, model: &Model) -> (Vec<Model>, Vec<Model>) {
        let connected: Vec<Model> =
            self.shared.catalog.available(&*self.shared.creds).into_iter().filter(|other| same_model(model, other)).collect();
        let mut unconnected: Vec<Model> = self
            .shared
            .catalog
            .all()
            .iter()
            .filter(|other| same_model(model, other) && !connected.iter().any(|known| known.provider == other.provider))
            .cloned()
            .collect();
        unconnected.dedup_by(|a, b| a.provider == b.provider);
        (connected, unconnected)
    }

    /// Wait `delay` for a provider that asked dove to slow down (attempt
    /// `attempt` of `max`); false when stopped meanwhile. A wait that
    /// takes a while shows "Waiting on Anthropic", which offers the same
    /// model through another connected provider at once.
    pub(super) fn wait_out(&mut self, model: &Model, error: &str, delay: Duration, attempt: u32, max: u32) -> bool {
        if delay < SHOW_WAIT || !rate_limited(error) || !self.can_pause() {
            return self.backoff(delay);
        }
        let provider = provider_name(&model.provider);
        let (connected, _) = self.elsewhere(model);
        let options: Vec<ApprovalOption> = connected
            .first()
            .map(|other| ApprovalOption {
                id: format!("via:{}/{}", other.provider, other.id).into(),
                label: format!("Use {} now", provider_name(&other.provider)),
                kind: ApprovalKind::AllowOnce,
            })
            .into_iter()
            .collect();
        let id = self.pause_id("wait-");
        let card = facts(&[
            ("kind", "wait".into()),
            ("who", self.step_name().unwrap_or_default()),
            ("provider", provider.clone()),
            ("until", (now_ms() + delay.as_millis() as i64).to_string()),
            ("wait", delay.as_millis().to_string()),
            ("try", attempt.to_string()),
            ("of", max.to_string()),
        ]);
        let approval = Approval {
            id: id.clone(),
            title: format!("{provider} is busy and asked Dove to slow down."),
            detail: Some(format!("waiting on {provider}\n{}\n{card}", short_error(error))),
            tool: None,
            options,
            request: None,
            expires_at: None,
        };
        let relayed = self.raise(approval);
        let deadline = Instant::now() + delay;
        self.retry_now = false;
        let mut switched = None;
        while Instant::now() < deadline && !self.abort.is_aborted() {
            if let Some(reply) = self.answer_to(&id) {
                let (picked, _) = parse_ask_reply(&reply);
                if let Some(selector) = picked.first().and_then(|picked| picked.strip_prefix("via:")) {
                    switched = Some(selector.to_owned());
                    break;
                }
            }
            if let Some(message) = self.next(Some(deadline)) {
                self.background(message);
            }
            if std::mem::take(&mut self.retry_now) {
                break;
            }
        }
        self.lower(&id, relayed);
        if let Some(selector) = switched {
            let name = connected
                .iter()
                .find(|other| format!("{}/{}", other.provider, other.id) == selector)
                .map(|other| format!("{} via {}", other.name, provider_name(&other.provider)));
            self.set_model(&selector);
            let who = self.step_name().unwrap_or_else(|| "the task".to_owned());
            self.notice(NoticeLevel::Info, format!("You switched {who} to {}", name.unwrap_or(selector)));
        }
        !self.abort.is_aborted()
    }

    /// Pause on `error` when it is a trouble a pause can wait out and
    /// someone can answer; `None`: fail as before. With `look` off the
    /// pause no longer looks for the provider or the network coming back:
    /// the request went again by itself often enough.
    pub(super) fn pause(&mut self, model: &Model, class: ErrorClass, error: &str, credential: Option<i64>, look: bool) -> Option<Paused> {
        if !self.can_pause() {
            return None;
        }
        let trouble = trouble(class, error)?;
        let provider = provider_name(&model.provider);
        let step = self.step_name();
        let for_whom = step.clone().unwrap_or_else(|| "this task".to_owned());
        let (connected, unconnected) = self.elsewhere(model);
        let option = |id: String, label: String, kind| ApprovalOption { id: id.into(), label, kind };
        let mut options = Vec::new();
        let mut card = vec![
            ("kind", trouble.kind().to_owned()),
            ("who", step.clone().unwrap_or_default()),
            ("provider", provider.clone()),
            ("since", now_ms().to_string()),
            ("model", format!("{}/{}", model.provider, model.id)),
            ("name", model.name.to_string()),
        ];
        // What "Have Analyst send less" tells Analyst.
        let mut less_note = String::new();
        let (title, reason) = match trouble {
            Trouble::Key => (format!("{provider} says the key is no longer valid."), format!("{provider} key not valid")),
            Trouble::Down => {
                let whose =
                    step.as_ref().map_or_else(|| format!("{} goes", model.name), |step| format!("{step}'s model, {}, goes", model.name));
                // What every try ran into: "can't reach" only when no
                // connection opened, else "the answer from Venice broke off".
                let failed = failure_kind(error);
                card.push(("status", status_page(&model.provider).unwrap_or_default().to_owned()));
                card.push(("what", failed.gave_up(&provider, self.shared.hooks.max_retries.max(1))));
                card.push(("cause", failed.to_string()));
                let how = if failed == FailureKind::Connect { "which isn't answering" } else { "which keeps failing" };
                (format!("{whose} through {provider}, {how}."), failed.phrase(&provider))
            }
            Trouble::Offline if look => ("You're offline. It goes on by itself when you're back.".to_owned(), "offline".to_owned()),
            Trouble::Offline => ("You're offline.".to_owned(), "offline".to_owned()),
            Trouble::TooBig => {
                // What the provider counted, when it says ("240000 tokens > 200000 maximum"), else the estimate.
                let counted = said_tokens(error).filter(|counted| *counted > u64::from(model.context_window));
                let tokens = counted.unwrap_or_else(|| self.log.context().map_or(0, |context| self.context_tokens(&context.messages)));
                let window = u64::from(model.context_window);
                card.push(("tokens", tokens.to_string()));
                card.push(("window", window.to_string()));
                // The cheapest connected model it fits in.
                let bigger = self
                    .shared
                    .catalog
                    .available(&*self.shared.creds)
                    .into_iter()
                    .filter(|other| u64::from(other.context_window) > tokens.max(window) + tokens / 10)
                    .min_by(|a, b| a.pricing.input.total_cmp(&b.pricing.input));
                if let Some(bigger) = bigger {
                    let cost = tokens as f64 / 1e6 * bigger.pricing.input;
                    card.push(("bigger_window", bigger.context_window.to_string()));
                    card.push(("bigger_cost", format!("{cost:.2}")));
                    options.push(option(
                        format!("bigger:{}/{}", bigger.provider, bigger.id),
                        format!("Use {} for this step", bigger.name),
                        ApprovalKind::AllowOnce,
                    ));
                }
                // The step whose result it mostly is can send less.
                if let (Some(run), Some(node)) = (&self.flow_run, &self.node)
                    && let Some((from, title, input)) = run.largest_from_agent(node)
                {
                    less_note = format!(
                        "{for_whom} can't take your {input}: with it, its input is {} tokens and its model, {}, takes {}. Send only what {for_whom} needs for this task, well under that.",
                        tokens_short(tokens),
                        model.name,
                        tokens_short(window)
                    );
                    card.push(("input", input));
                    card.push(("from", title.clone()));
                    options.push(option(format!("less:{from}"), format!("Have {title} send less"), ApprovalKind::Choice));
                }
                let whose = step.as_ref().map_or_else(|| "The input".to_owned(), |step| format!("{step}'s input"));
                (
                    format!("{whose} is {} tokens. {} can take {}.", tokens_short(tokens), model.name, tokens_short(window)),
                    format!("too much for {}", model.name),
                )
            }
            Trouble::Retired => {
                let all = self.shared.catalog.all();
                let next = successor(model, &all);
                let replaced = next.map_or_else(String::new, |next| {
                    let price = if next.pricing.input == model.pricing.input && next.pricing.output == model.pricing.output {
                        " at the same price"
                    } else {
                        ""
                    };
                    format!(" {} replaced it{price}.", next.name)
                });
                if let Some(next) = next {
                    card.push(("next", format!("{}/{}", next.provider, next.id)));
                    card.push(("next_name", next.name.to_string()));
                    options.push(option(
                        format!("this-run:{}/{}", next.provider, next.id),
                        "This run only".into(),
                        ApprovalKind::AllowOnce,
                    ));
                }
                (format!("{provider} no longer offers {}.{replaced}", model.name), "model retired".to_owned())
            }
        };
        if matches!(trouble, Trouble::Key | Trouble::Down)
            && let Some(other) = connected.first()
        {
            options.push(option(
                format!("via:{}/{}", other.provider, other.id),
                format!("Use {} through {}", other.name, provider_name(&other.provider)),
                ApprovalKind::AllowOnce,
            ));
        }
        match trouble {
            Trouble::Key => options.push(option("key".into(), format!("Update the {provider} key"), ApprovalKind::Choice)),
            Trouble::Down => {
                if let Some(other) = unconnected.first() {
                    options.push(option(
                        format!("connect:{}", other.provider),
                        format!("Use {} directly", provider_name(&other.provider)),
                        ApprovalKind::Choice,
                    ));
                }
                options.push(option("wait".into(), "Keep waiting".into(), ApprovalKind::Choice));
            }
            Trouble::Offline => options.push(option("wait".into(), "Keep waiting".into(), ApprovalKind::Choice)),
            Trouble::TooBig | Trouble::Retired => {}
        }
        options.push(option("model".into(), format!("Use another model for {for_whom}"), ApprovalKind::Typed));
        options.push(option("stop".into(), "Stop and keep what's done".into(), ApprovalKind::RejectOnce));
        let id = self.pause_id("");
        let said = short_error(error);
        let approval = Approval {
            id: id.clone(),
            title,
            detail: Some(format!("{reason}\n{said}\n{}", facts(&card))),
            tool: None,
            options,
            request: None,
            expires_at: None,
        };
        if let (Some(run), Some(node)) = (&self.flow_run, &self.node) {
            run.paused(node, &reason, &said);
        }
        self.notice(NoticeLevel::Warning, format!("Paused: {reason}. Its work so far is kept."));
        if !look && matches!(trouble, Trouble::Down | Trouble::Offline) {
            self.notice(
                NoticeLevel::Warning,
                format!("Tried again {MAX_AUTO_RESUMES} times and it failed the same way. Waiting for you: Try again sends it once more."),
            );
        }
        let relayed = self.raise(approval);
        self.set_status(Status::NeedsYou);
        let every = if trouble == Trouble::Key { LOOK_EVERY } else { self.shared.hooks.try_every };
        let mut looked = Instant::now();
        self.retry_now = false;
        let outcome = loop {
            if self.abort.is_aborted() || self.closed {
                break (Paused::Stop, None);
            }
            if let Some(reply) = self.answer_to(&id) {
                let (picked, typed) = parse_ask_reply(&reply);
                let picked = picked.first().copied().unwrap_or("stop");
                let switch = ["via:", "bigger:", "this-run:", "in-flow:"].iter().find_map(|prefix| picked.strip_prefix(prefix));
                if let Some(selector) = switch {
                    self.set_model(selector);
                    let name = if picked.starts_with("via:") {
                        connected
                            .iter()
                            .find(|other| format!("{}/{}", other.provider, other.id) == selector)
                            .map(|other| format!("{} via {}", other.name, provider_name(&other.provider)))
                    } else {
                        self.model.as_ref().map(|model| model.name.to_string())
                    };
                    break (Paused::Again, Some(format!("You switched {for_whom} to {}", name.unwrap_or_else(|| selector.to_owned()))));
                }
                match (picked, typed) {
                    ("model", Some(selector)) => {
                        self.set_model(selector);
                        let name = self.model.as_ref().map_or_else(|| selector.to_owned(), |model| model.name.to_string());
                        break (Paused::Again, Some(format!("You switched {for_whom} to {name}")));
                    }
                    ("stop", _) => break (Paused::Stop, None),
                    (less, typed) if less.starts_with("less:") => {
                        if let (Some(run), Some(node)) = (&self.flow_run, &self.node) {
                            let to: NodePath = less.trim_start_matches("less:").into();
                            let title = run.title(&to);
                            run.send_back(
                                node,
                                to,
                                &format!("You asked {title} to send {for_whom} less"),
                                typed.unwrap_or(less_note.as_str()),
                            );
                            break (
                                Paused::SentBack(format!("Sent back to {title}: {for_whom}'s input was too much for {}", model.name)),
                                None,
                            );
                        }
                    }
                    _ => {}
                }
            }
            // Try again on the chat's card: the request goes again now.
            if std::mem::take(&mut self.retry_now) {
                break (Paused::Again, None);
            }
            // Another model picked in the chat's menu: the request goes on it.
            if let Some(now) = self.model.as_ref().filter(|now| now.provider != model.provider || now.id != model.id) {
                break (Paused::Again, Some(format!("You switched {for_whom} to {}", now.name)));
            }
            if looked.elapsed() >= every {
                looked = Instant::now();
                let back = match trouble {
                    Trouble::Key => match self.shared.creds.resolve(&model.provider) {
                        Ok(Some(auth)) => auth.credential_id != credential,
                        _ => false,
                    },
                    Trouble::Down | Trouble::Offline => look && reachable(&model.base_url),
                    Trouble::TooBig | Trouble::Retired => false,
                };
                if back {
                    let how = match trouble {
                        Trouble::Key => format!("Resumed with the new {provider} key"),
                        Trouble::Offline => "Resumed: back online".to_owned(),
                        _ => format!("Resumed: {provider} answers again"),
                    };
                    break (if trouble == Trouble::Key { Paused::Again } else { Paused::Back }, Some(how));
                }
                // "Use DeepSeek directly": its key was added meanwhile.
                if trouble == Trouble::Down
                    && let Some(other) = unconnected.iter().find(|other| self.shared.creds.has_credential(&other.provider))
                {
                    let selector = format!("{}/{}", other.provider, other.id);
                    self.set_model(&selector);
                    break (Paused::Again, Some(format!("Resumed with {} from {}", other.name, provider_name(&other.provider))));
                }
            }
            if let Some(message) = self.next(Some(Instant::now() + Duration::from_secs(1))) {
                self.background(message);
            }
        };
        self.lower(&id, relayed);
        if let (Paused::Again | Paused::Back, Some(how), Some(run), Some(node)) = (&outcome.0, &outcome.1, &self.flow_run, &self.node) {
            run.resumed(node, how);
        }
        if !self.abort.is_aborted() {
            self.set_status(Status::Working);
        }
        Some(outcome.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_read_as_the_trouble_they_are() {
        assert_eq!(trouble(ErrorClass::Auth, "HTTP 401"), Some(Trouble::Key));
        assert_eq!(trouble(ErrorClass::Retryable, "error sending request: dns error: failed to lookup address"), Some(Trouble::Offline));
        assert_eq!(trouble(ErrorClass::Retryable, "HTTP 503 overloaded"), Some(Trouble::Down));
        assert_eq!(trouble(ErrorClass::Fatal, "HTTP 404: model deepseek-v4 does not exist"), Some(Trouble::Retired));
        assert_eq!(trouble(ErrorClass::Fatal, "HTTP 400: tools.0.name is invalid"), None, "a bad request isn't waited out");
        assert!(rate_limited("HTTP 429: rate_limit_error: slow down (retry after 38s)"));
        assert!(!rate_limited("HTTP 503: service unavailable"));
    }

    #[test]
    fn a_short_error_is_status_and_message() {
        assert_eq!(
            short_error(r#"HTTP 401: {"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#),
            "401 · invalid x-api-key"
        );
        assert_eq!(short_error("connection reset\nmore"), "connection reset");
        assert_eq!(provider_name("openrouter"), "OpenRouter");
        assert_eq!(provider_name("anthropic"), "Anthropic");
    }

    #[test]
    fn facts_and_sizes_read_as_the_card_says_them() {
        assert_eq!(facts(&[("kind", "down".into()), ("who", "Rev;erser".into()), ("empty", String::new())]), "kind=down;who=Rev erser");
        assert_eq!(tokens_short(240_000), "240K");
        assert_eq!(tokens_short(1_000_000), "1M");
        assert_eq!(tokens_short(1_500_000), "1.5M");
        assert_eq!(said_tokens("HTTP 400: prompt is too long: 240000 tokens > 200000 maximum"), Some(240_000));
        assert_eq!(said_tokens("HTTP 400: bad request"), None);
    }

    #[test]
    fn a_retired_model_is_replaced_by_its_family_s_next() {
        let model = |id: &str, name: &str| Model {
            provider: "openrouter".into(),
            id: id.into(),
            name: name.into(),
            api: dove_llm::Api::AnthropicMessages,
            base_url: "".into(),
            context_window: 100_000,
            max_tokens: 4096,
            images: false,
            thinking: None,
            pricing: dove_llm::Pricing { input: 1.0, output: 1.0, cache_read: 0.1, cache_write: 1.0 },
            compat: Default::default(),
            headers: Vec::new(),
        };
        let models = vec![
            model("deepseek/deepseek-v4", "DeepSeek V4"),
            model("deepseek/deepseek-v4.1", "DeepSeek V4.1"),
            model("openai/gpt-6", "GPT 6"),
        ];
        assert_eq!(successor(&models[0], &models).map(|next| &*next.name), Some("DeepSeek V4.1"));
        assert_eq!(successor(&models[2], &models), None);
    }
}
