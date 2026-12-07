//! Model selectors, Flock's roles and routing.
//!
//! A selector is `provider/id`, a unique `id`, or `@role` (`@lead`,
//! `@worker`, `@runner`, `@reviewer`), each optionally with a
//! `:<effort>` / `:off` suffix; comma-separated candidates are tried in
//! order and the first one with a credential wins.
//!
//! A role resolves through `roles.<role>` in `agent_dir/config.json` when
//! the user assigned it. An unassigned role depends on `routing`: with
//! `inherit` (the default) it resolves to nothing, so a spawned agent runs
//! on its parent's model; with `mixed` it is derived by
//! [`dove_llm::catalog::roles::derive_role`] from the models that have a
//! credential (newest Opus / Sonnet / Haiku and the GPT and Gemini
//! equivalents), anchored on the conversation's model (or a configured
//! `lead`) so a whole flock stays on one family and subscription.

use std::{collections::HashMap, fs, path::Path};

use anyhow::Context as _;
use dove_llm::{
    Catalog, CredentialSource, Effort, Model,
    catalog::roles::{ROLES, derive_role},
};
use serde_json::{Map, Value};

use crate::{
    approval::ApprovalMode,
    runtime::{Settings, Thinking, parse_effort},
};

/// How deep `@role` references may nest.
const MAX_DEPTH: usize = 4;

/// A model and the effort its selector asked for (`Some(None)` is `:off`).
pub(crate) type Resolved = (Model, Option<Option<Effort>>);

/// How unassigned roles pick their model (`routing` in `config.json`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Routing {
    /// Every spawned agent runs on its parent's model.
    #[default]
    Inherit,
    /// Unassigned roles use the derived tiers, and the lead picks roles by
    /// difficulty.
    Mixed,
}

impl Routing {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "inherit" => Some(Self::Inherit),
            "mixed" => Some(Self::Mixed),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Mixed => "mixed",
        }
    }
}

/// Where a role's model comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleSource {
    /// `roles.<role>` names an available model.
    Configured,
    /// Derived from the available models (`routing: mixed`).
    Derived,
    /// The parent's model (`routing: inherit`); `model` is the lead's.
    Inherited,
    /// No model: nothing available fits.
    Unavailable,
}

/// One role as the settings UI shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct RoleInfo {
    pub role: &'static str,
    pub description: &'static str,
    /// The raw `roles.<role>` selector, when set.
    pub configured: Option<String>,
    pub model: Option<Model>,
    pub source: RoleSource,
}

/// Resolves selectors against a catalog, the credentials and `roles`.
pub(crate) struct Resolver<'a> {
    pub catalog: &'a Catalog,
    pub creds: &'a dyn CredentialSource,
    pub roles: &'a HashMap<String, String>,
    /// Derive unassigned roles (`routing: mixed`).
    pub derive: bool,
}

impl Resolver<'_> {
    /// `selector` → a model with a credential. `anchor` (the conversation's
    /// model) steers derived roles to its family and provider.
    pub fn resolve(&self, selector: &str, anchor: Option<&Model>) -> Option<Resolved> {
        self.resolve_depth(selector, anchor, 0)
    }

    fn resolve_depth(&self, selector: &str, anchor: Option<&Model>, depth: usize) -> Option<Resolved> {
        for candidate in selector.split(',').map(str::trim).filter(|c| !c.is_empty()) {
            if let Some(role) = candidate.strip_prefix('@') {
                let (role, suffix) = split_effort(role);
                if let Some((model, effort)) = self.role(role, anchor, depth) {
                    return Some((model, suffix.or(effort)));
                }
                continue;
            }
            let (base, effort) = split_effort(candidate);
            if let Some(model) = self.catalog.find(base)
                && self.creds.has_credential(&model.provider)
            {
                return Some((model, effort));
            }
        }
        None
    }

    /// The configured assignment, else [`Self::inherited`].
    fn role(&self, role: &str, anchor: Option<&Model>, depth: usize) -> Option<Resolved> {
        self.configured(role, anchor, depth).or_else(|| self.inherited(role, anchor, depth))
    }

    fn configured(&self, role: &str, anchor: Option<&Model>, depth: usize) -> Option<Resolved> {
        if depth >= MAX_DEPTH {
            return None;
        }
        self.resolve_depth(self.roles.get(role)?, anchor, depth + 1)
    }

    /// An unassigned role: derived when routing is mixed, else nothing.
    fn inherited(&self, role: &str, anchor: Option<&Model>, depth: usize) -> Option<Resolved> {
        if !self.derive {
            return None;
        }
        self.derived(role, anchor, depth)
    }

    /// `role`'s tier from the available models, whatever the routing.
    pub fn derived(&self, role: &str, anchor: Option<&Model>, depth: usize) -> Option<Resolved> {
        let configured_lead = if anchor.is_none() && role != "lead" { self.configured("lead", None, depth) } else { None };
        let anchor = anchor.or(configured_lead.as_ref().map(|(model, _)| model));
        let available = self.catalog.available(self.creds);
        derive_role(role, &available, anchor).map(|model| (model, None))
    }
}

/// `openai/gpt-5:high` → (`openai/gpt-5`, `Some(Some(High))`).
pub(crate) fn split_effort(selector: &str) -> (&str, Option<Option<Effort>>) {
    if let Some((base, suffix)) = selector.rsplit_once(':') {
        if suffix == "off" {
            return (base, Some(None));
        }
        if let Some(effort) = parse_effort(suffix) {
            return (base, Some(Some(effort)));
        }
    }
    (selector, None)
}

/// Every role (`ROLES` order) with the model it resolves to now,
/// from `agent_dir/config.json` and the credentials in `creds`.
pub fn resolve_roles(catalog: &Catalog, creds: &dyn CredentialSource, agent_dir: &Path) -> Vec<RoleInfo> {
    let (settings, _) = Settings::load(agent_dir);
    roles_info(&Resolver { catalog, creds, roles: &settings.roles, derive: settings.routing == Routing::Mixed })
}

/// The model `role` is assigned in `roles.<role>` (any name: `suggestions`
/// and `titles` too, Settings › AI and models › Which model does what),
/// when it has a credential; `None` when unassigned.
pub fn assigned_model(catalog: &Catalog, creds: &dyn CredentialSource, agent_dir: &Path, role: &str) -> Option<Model> {
    let (settings, _) = Settings::load(agent_dir);
    let resolver = Resolver { catalog, creds, roles: &settings.roles, derive: false };
    resolver.configured(role, None, 0).map(|(model, _)| model)
}

/// The lead's model when the user picked none: `roles.lead`, else the
/// newest strong model of the logged-in family (whatever the routing).
pub(crate) fn lead_model(resolver: &Resolver) -> Option<Resolved> {
    resolver.configured("lead", None, 0).or_else(|| resolver.derived("lead", None, 0))
}

fn roles_info(resolver: &Resolver) -> Vec<RoleInfo> {
    ROLES
        .iter()
        .map(|&(role, description)| {
            let configured = resolver.roles.get(role).cloned();
            let (model, source) = match resolver.configured(role, None, 0) {
                Some((model, _)) => (Some(model), RoleSource::Configured),
                None if resolver.derive || role == "lead" => match resolver.derived(role, None, 0) {
                    Some((model, _)) => (Some(model), RoleSource::Derived),
                    None => (None, RoleSource::Unavailable),
                },
                None => match lead_model(resolver) {
                    Some((model, _)) => (Some(model), RoleSource::Inherited),
                    None => (None, RoleSource::Unavailable),
                },
            };
            RoleInfo { role, description, configured, model, source }
        })
        .collect()
}

/// Set `roles.<role>` in `agent_dir/config.json` to `selector`, or
/// remove it (`None`: back to the routing default). Other keys are kept.
pub fn save_role(agent_dir: &Path, role: &str, selector: Option<&str>) -> anyhow::Result<()> {
    update_config(agent_dir, |object| {
        let roles = object.entry("roles").or_insert_with(|| Value::Object(Map::new()));
        if !roles.is_object() {
            *roles = Value::Object(Map::new());
        }
        let roles = roles.as_object_mut().expect("roles is an object");
        match selector.map(str::trim).filter(|selector| !selector.is_empty()) {
            Some(selector) => {
                roles.insert(role.to_owned(), Value::String(selector.to_owned()));
            },
            None => {
                roles.remove(role);
            },
        }
    })
}

/// `routing` in `agent_dir/config.json`.
pub fn load_routing(agent_dir: &Path) -> Routing {
    Settings::load(agent_dir).0.routing
}

/// Set `routing` in `agent_dir/config.json`. Other keys are kept.
pub fn save_routing(agent_dir: &Path, routing: Routing) -> anyhow::Result<()> {
    update_config(agent_dir, |object| {
        object.insert("routing".to_owned(), Value::String(routing.as_str().to_owned()));
    })
}

/// The session defaults the settings UI edits.
#[derive(Clone, Debug, PartialEq)]
pub struct Defaults {
    pub thinking: Thinking,
    /// What a lead that hands work out thinks with; `None`: its session's
    /// level.
    pub flock_thinking: Option<Effort>,
    pub approval: ApprovalMode,
    /// Automatic compaction.
    pub compaction: bool,
    /// A heads-up before the computer tool first acts on a window.
    pub computer_heads_up: bool,
}

/// `thinking`, `flockThinking`, `approvals.mode`, `compaction.enabled` and
/// `computer.headsUp` from `agent_dir/config.json` (the defaults where unset).
pub fn load_defaults(agent_dir: &Path) -> Defaults {
    let (settings, _) = Settings::load(agent_dir);
    Defaults {
        thinking: settings.default_thinking,
        flock_thinking: settings.flock_thinking,
        approval: settings.approval.mode,
        compaction: settings.compaction.enabled,
        computer_heads_up: settings.computer_heads_up,
    }
}

/// Set `thinking` (`off`, `auto` or an effort). Other keys are kept.
pub fn save_thinking(agent_dir: &Path, thinking: Thinking) -> anyhow::Result<()> {
    update_config(agent_dir, |object| {
        object.insert("thinking".to_owned(), Value::String(thinking.name()));
    })
}

/// Set `flockThinking` (`None` writes `off`: a lead keeps its session's
/// level while it leads). Other keys are kept.
pub fn save_flock_thinking(agent_dir: &Path, level: Option<Effort>) -> anyhow::Result<()> {
    save_effort(agent_dir, "flockThinking", level)
}

fn save_effort(agent_dir: &Path, key: &str, effort: Option<Effort>) -> anyhow::Result<()> {
    let value = match effort {
        Some(effort) => serde_json::to_value(effort)?,
        None => Value::String("off".into()),
    };
    update_config(agent_dir, |object| {
        object.insert(key.to_owned(), value);
    })
}

/// Set `approvals.mode` (`yolo`, `write`, `ask`), keeping `approvals.tools`.
pub fn save_approval_mode(agent_dir: &Path, mode: ApprovalMode) -> anyhow::Result<()> {
    let name = match mode {
        ApprovalMode::Yolo => "yolo",
        ApprovalMode::Write => "write",
        ApprovalMode::AlwaysAsk => "ask",
    };
    update_config(agent_dir, |object| {
        let approvals = object.entry("approvals").or_insert_with(|| Value::Object(Map::new()));
        if !approvals.is_object() {
            *approvals = Value::Object(Map::new());
        }
        approvals.as_object_mut().expect("approvals is an object").insert("mode".to_owned(), name.into());
    })
}

/// Set `compaction.enabled`, keeping the other compaction settings.
pub fn save_compaction(agent_dir: &Path, enabled: bool) -> anyhow::Result<()> {
    update_config(agent_dir, |object| {
        let compaction = object.entry("compaction").or_insert_with(|| Value::Object(Map::new()));
        if !compaction.is_object() {
            *compaction = Value::Object(Map::new());
        }
        compaction.as_object_mut().expect("compaction is an object").insert("enabled".to_owned(), enabled.into());
    })
}

/// Set `computer.headsUp`, keeping the other computer settings.
pub fn save_computer_heads_up(agent_dir: &Path, on: bool) -> anyhow::Result<()> {
    update_config(agent_dir, |object| {
        let computer = object.entry("computer").or_insert_with(|| Value::Object(Map::new()));
        if !computer.is_object() {
            *computer = Value::Object(Map::new());
        }
        computer.as_object_mut().expect("computer is an object").insert("headsUp".to_owned(), on.into());
    })
}

/// Set the value at `path` (`["privacy", "neverSend"]`) in
/// `agent_dir/config.json`, making the objects on the way, or remove it
/// (`None`). Other keys are kept.
pub fn save_config_value(agent_dir: &Path, path: &[&str], value: Option<Value>) -> anyhow::Result<()> {
    let Some((last, parents)) = path.split_last() else { anyhow::bail!("no key to set") };
    update_config(agent_dir, |object| {
        let mut at = object;
        for key in parents {
            let next = at.entry((*key).to_owned()).or_insert_with(|| Value::Object(Map::new()));
            if !next.is_object() {
                *next = Value::Object(Map::new());
            }
            at = next.as_object_mut().expect("an object");
        }
        match value {
            Some(value) => {
                at.insert((*last).to_owned(), value);
            },
            None => {
                at.remove(*last);
            },
        }
    })
}

/// Read `config.json` (an object, or nothing yet), change it, write it.
pub(crate) fn update_config(agent_dir: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> anyhow::Result<()> {
    // Settings writes several values at once from background threads: each
    // read-change-write holds this lock, and the file is replaced whole
    // (written beside it, then renamed), so no write lands over another's.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _writing = WRITING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = agent_dir.join("config.json");
    let mut root = match fs::read_to_string(&path) {
        Ok(text) if !text.trim().is_empty() => {
            serde_json::from_str::<Value>(&text).with_context(|| format!("{} isn't valid JSON", path.display()))?
        },
        Ok(_) => Value::Object(Map::new()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Object(Map::new()),
        Err(error) => return Err(error).with_context(|| format!("can't read {}", path.display())),
    };
    let object = root.as_object_mut().with_context(|| format!("{} isn't a JSON object", path.display()))?;
    change(object);
    fs::create_dir_all(agent_dir).with_context(|| format!("can't create {}", agent_dir.display()))?;
    let text = serde_json::to_string_pretty(&root)?;
    let next = agent_dir.join("config.json.writing");
    fs::write(&next, text + "\n").with_context(|| format!("can't write {}", next.display()))?;
    fs::rename(&next, &path).with_context(|| format!("can't replace {}", path.display()))
}

#[cfg(test)]
mod tests {
    use dove_llm::{Api, Compat, ErrorClass, Pricing, ResolvedAuth};

    use super::*;

    fn model(provider: &str, id: &str) -> Model {
        Model {
            provider: provider.into(),
            id: id.into(),
            name: id.into(),
            api: Api::AnthropicMessages,
            base_url: "https://example.invalid".into(),
            context_window: 200_000,
            max_tokens: 32_000,
            images: true,
            thinking: None,
            pricing: Pricing::default(),
            compat: Compat::default(),
            headers: Vec::new(),
        }
    }

    /// Credentials for `providers` only.
    struct Creds(Vec<&'static str>);

    impl CredentialSource for Creds {
        fn resolve(&self, _provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
            Ok(None)
        }

        fn report_failure(&self, _credential_id: i64, _class: ErrorClass) {}

        fn has_credential(&self, provider: &str) -> bool {
            self.0.contains(&provider)
        }
    }

    fn catalog() -> Catalog {
        Catalog::from_models(
            [
                ("anthropic", "claude-opus-5-5"),
                ("anthropic", "claude-opus-4-8"),
                ("anthropic", "claude-sonnet-5-5"),
                ("anthropic", "claude-haiku-5-5"),
                ("openai", "gpt-6.1-sol"),
                ("openai", "gpt-6.1-terra"),
                ("openai", "gpt-6-luna"),
            ]
            .into_iter()
            .map(|(provider, id)| model(provider, id))
            .collect(),
        )
    }

    fn id(found: Option<Resolved>) -> String {
        found.map(|(model, _)| format!("{}/{}", model.provider, model.id)).unwrap_or_default()
    }

    fn resolver<'a>(catalog: &'a Catalog, creds: &'a Creds, roles: &'a HashMap<String, String>, derive: bool) -> Resolver<'a> {
        Resolver { catalog, creds, roles, derive }
    }

    #[test]
    fn inherit_leaves_unassigned_roles_to_the_parent() {
        let (catalog, creds, roles) = (catalog(), Creds(vec!["anthropic"]), HashMap::new());
        let resolver = resolver(&catalog, &creds, &roles, false);
        for role in ["@lead", "@worker", "@runner", "@reviewer"] {
            assert_eq!(id(resolver.resolve(role, None)), "", "{role} is unassigned");
        }
        // The session's own agent still starts on the newest Opus.
        assert_eq!(id(lead_model(&resolver)), "anthropic/claude-opus-5-5");
        assert_eq!(id(resolver.resolve("@critic, claude-opus-4-8", None)), "anthropic/claude-opus-4-8");
    }

    #[test]
    fn mixed_derives_tiers_from_the_logged_in_family() {
        let (catalog, creds, roles) = (catalog(), Creds(vec!["anthropic"]), HashMap::new());
        let resolver = resolver(&catalog, &creds, &roles, true);
        assert_eq!(id(resolver.resolve("@lead", None)), "anthropic/claude-opus-5-5");
        assert_eq!(id(resolver.resolve("@reviewer", None)), "anthropic/claude-opus-5-5");
        assert_eq!(id(resolver.resolve("@worker", None)), "anthropic/claude-sonnet-5-5");
        assert_eq!(id(resolver.resolve("@runner", None)), "anthropic/claude-haiku-5-5");
        assert_eq!(id(resolver.resolve("openai/gpt-6.1-sol", None)), "", "no OpenAI credential");
        let (_, effort) = resolver.resolve("@runner:low", None).unwrap();
        assert_eq!(effort, Some(Some(Effort::Low)));
    }

    #[test]
    fn configured_roles_win_in_both_routings() {
        let (catalog, creds) = (catalog(), Creds(vec!["anthropic", "openai"]));
        let roles: HashMap<String, String> = [
            ("runner".to_owned(), "anthropic/claude-sonnet-5-5:minimal".to_owned()),
            ("reviewer".to_owned(), "@nowhere, anthropic/claude-opus-4-8".to_owned()),
            ("lead".to_owned(), "openai/gpt-6.1-sol".to_owned()),
        ]
        .into();
        for derive in [false, true] {
            let resolver = resolver(&catalog, &creds, &roles, derive);
            let (model, effort) = resolver.resolve("@runner", None).unwrap();
            assert_eq!((&*model.id, effort), ("claude-sonnet-5-5", Some(Some(Effort::Minimal))));
            assert_eq!(id(resolver.resolve("@reviewer", None)), "anthropic/claude-opus-4-8");
            assert_eq!(id(lead_model(&resolver)), "openai/gpt-6.1-sol");
        }
        let mixed = resolver(&catalog, &creds, &roles, true);
        // An unassigned worker derives in the configured lead's family...
        assert_eq!(id(mixed.resolve("@worker", None)), "openai/gpt-6.1-terra");
        // ...or in the conversation's.
        let opus = model("anthropic", "claude-opus-5-5");
        assert_eq!(id(mixed.resolve("@worker", Some(&opus))), "anthropic/claude-sonnet-5-5");
        assert_eq!(id(resolver(&catalog, &creds, &roles, false).resolve("@worker", Some(&opus))), "");
    }

    #[test]
    fn a_lead_on_the_claude_subscription_and_workers_on_the_anthropic_api() {
        let catalog = Catalog::from_models(
            ["anthropic", "anthropic-api"]
                .into_iter()
                .flat_map(|provider| ["claude-opus-5-5", "claude-sonnet-5-5"].map(|id| model(provider, id)))
                .collect(),
        );
        let creds = Creds(vec!["anthropic", "anthropic-api"]);
        let roles: HashMap<String, String> = [
            ("lead".to_owned(), "anthropic/claude-opus-5-5".to_owned()),
            ("worker".to_owned(), "anthropic-api/claude-sonnet-5-5".to_owned()),
        ]
        .into();
        let both = resolver(&catalog, &creds, &roles, true);
        assert_eq!(id(lead_model(&both)), "anthropic/claude-opus-5-5");
        assert_eq!(id(both.resolve("@worker", None)), "anthropic-api/claude-sonnet-5-5");
        // Unassigned, the reviewer derives on the subscription.
        assert_eq!(id(both.resolve("@reviewer", None)), "anthropic/claude-opus-5-5");
        // A key alone serves its own provider's models only.
        let key_only = Creds(vec!["anthropic-api"]);
        let keyed = resolver(&catalog, &key_only, &roles, true);
        assert_eq!(id(keyed.resolve("@worker", None)), "anthropic-api/claude-sonnet-5-5");
        assert_eq!(id(keyed.resolve("anthropic/claude-opus-5-5", None)), "", "no subscription sign-in");
    }

    #[test]
    fn role_info_routing_and_saving() {
        let dir = std::env::temp_dir().join(format!("dove-roles-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.json"), r#"{"thinking":"low","roles":{"runner":"gone/model"}}"#).unwrap();
        save_role(&dir, "worker", Some("anthropic/claude-opus-4-8")).unwrap();
        let (catalog, creds) = (catalog(), Creds(vec!["anthropic"]));
        assert_eq!(load_routing(&dir), Routing::Inherit, "inherit is the default");
        let info = resolve_roles(&catalog, &creds, &dir);
        let names: Vec<&str> = info.iter().map(|role| role.role).collect();
        assert_eq!(names, ["lead", "worker", "runner", "reviewer"]);
        let worker = &info[1];
        assert_eq!((worker.source, worker.model.as_ref().map(|m| &*m.id)), (RoleSource::Configured, Some("claude-opus-4-8")));
        let runner = &info[2];
        assert_eq!(runner.configured.as_deref(), Some("gone/model"));
        assert_eq!((runner.source, runner.model.as_ref().map(|m| &*m.id)), (RoleSource::Inherited, Some("claude-opus-5-5")));

        save_routing(&dir, Routing::Mixed).unwrap();
        assert_eq!(load_routing(&dir), Routing::Mixed);
        let runner = &resolve_roles(&catalog, &creds, &dir)[2];
        assert_eq!((runner.source, runner.model.as_ref().map(|m| &*m.id)), (RoleSource::Derived, Some("claude-haiku-5-5")));

        save_role(&dir, "worker", None).unwrap();
        let saved: Value = serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["thinking"], "low");
        assert_eq!(saved["routing"], "mixed");
        assert_eq!(saved["roles"], serde_json::json!({"runner": "gone/model"}));
        let none = Creds(vec![]);
        assert!(resolve_roles(&catalog, &none, &dir).iter().all(|role| role.source == RoleSource::Unavailable));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn defaults_round_trip_and_keep_other_keys() {
        let dir = std::env::temp_dir().join(format!("dove-defaults-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.json"), r#"{"roles":{"lead":"x/y"},"approvals":{"tools":{"bash":"ask"}},"compaction":{"reserveTokens":9},"computer":{"other":1}}"#).unwrap();
        assert_eq!(
            load_defaults(&dir),
            Defaults {
                thinking: Thinking::Level(Effort::High),
                flock_thinking: Some(Effort::Medium),
                approval: ApprovalMode::Yolo,
                compaction: true,
                computer_heads_up: true,
            }
        );
        save_thinking(&dir, Thinking::Off).unwrap();
        save_flock_thinking(&dir, None).unwrap();
        save_approval_mode(&dir, ApprovalMode::AlwaysAsk).unwrap();
        save_compaction(&dir, false).unwrap();
        save_computer_heads_up(&dir, false).unwrap();
        assert_eq!(
            load_defaults(&dir),
            Defaults {
                thinking: Thinking::Off,
                flock_thinking: None,
                approval: ApprovalMode::AlwaysAsk,
                compaction: false,
                computer_heads_up: false
            }
        );
        save_thinking(&dir, Thinking::Level(Effort::XHigh)).unwrap();
        save_flock_thinking(&dir, Some(Effort::Low)).unwrap();
        let saved: Value = serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        assert_eq!((&saved["thinking"], &saved["flockThinking"]), (&Value::from("xhigh"), &Value::from("low")));
        assert_eq!(load_defaults(&dir).flock_thinking, Some(Effort::Low));
        save_thinking(&dir, Thinking::Auto).unwrap();
        assert_eq!(load_defaults(&dir).thinking, Thinking::Auto);
        let saved: Value = serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        assert_eq!(saved["thinking"], "auto");
        assert_eq!(saved["approvals"], serde_json::json!({"tools": {"bash": "ask"}, "mode": "ask"}));
        assert_eq!(saved["compaction"], serde_json::json!({"reserveTokens": 9, "enabled": false}));
        assert_eq!(saved["computer"], serde_json::json!({"other": 1, "headsUp": false}));
        assert_eq!(saved["roles"]["lead"], "x/y");
        fs::remove_dir_all(&dir).unwrap();
    }
}
