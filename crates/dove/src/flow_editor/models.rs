//! The models a flow's nodes run on, as the editor shows them: their short
//! names ("Opus 5.5", "DeepSeek V4"), provider logos, whether they are
//! connected, and what a run of the flow costs about (the header's "about
//! $0.40 a run", "This flow"'s models list).
//!
//! The catalogue and the roles are read once and kept; [`refresh`] reads
//! them again (after a provider is connected).

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
};

use dove_agents::native;
use dove_flow::model::{Condition, Flow, Graph, NodeKind};

/// Tokens an agent node reads and writes on a typical run, and a check's.
const AGENT_TOKENS: (f64, f64) = (14_000., 2_500.);
const CHECK_TOKENS: (f64, f64) = (3_000., 60.);

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// `provider/id`.
    pub selector: String,
    pub id: String,
    pub name: String,
    pub provider: String,
    /// USD per million tokens.
    pub input: f64,
    pub output: f64,
    pub connected: bool,
}

#[derive(Default)]
pub struct Catalog {
    pub models: Vec<Model>,
    /// `worker` → the selector the role runs on now.
    pub roles: BTreeMap<String, String>,
}

static SLOT: Mutex<Option<Arc<Catalog>>> = Mutex::new(None);

fn slot() -> &'static Mutex<Option<Arc<Catalog>>> {
    &SLOT
}

fn load() -> Catalog {
    let Ok(catalog) = native::catalog() else { return Catalog::default() };
    let auth = native::auth().ok();
    let mut connected: BTreeMap<String, bool> = BTreeMap::new();
    let models = catalog
        .all()
        .iter()
        .map(|model| {
            let provider = model.provider.to_string();
            let on = *connected
                .entry(provider.clone())
                .or_insert_with(|| auth.as_ref().is_some_and(|auth| dove_llm::CredentialSource::has_credential(&**auth, &provider)));
            Model {
                selector: format!("{}/{}", model.provider, model.id),
                id: model.id.to_string(),
                name: model.name.to_string(),
                provider,
                input: model.pricing.input,
                output: model.pricing.output,
                connected: on,
            }
        })
        .collect();
    let roles = native::roles()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|role| role.model.map(|model| (role.role.to_owned(), format!("{}/{}", model.provider, model.id))))
        .collect();
    Catalog { models, roles }
}

/// The catalogue, read on first use.
pub fn catalog() -> Arc<Catalog> {
    let mut slot = slot().lock().unwrap_or_else(PoisonError::into_inner);
    slot.get_or_insert_with(|| Arc::new(load())).clone()
}

/// Read the catalogue and the roles again.
pub fn refresh() {
    *slot().lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(load()));
}

impl Catalog {
    /// The model `selector` names: `provider/id[:effort]`, a bare id, or a
    /// role (`@worker`); blank is the task's own (the worker's).
    pub fn find(&self, selector: &str) -> Option<&Model> {
        let selector = super::geometry::strip_effort(selector.split(',').next().unwrap_or("").trim());
        let selector = if selector.is_empty() { "@worker" } else { selector };
        if let Some(role) = selector.strip_prefix('@') {
            let resolved = self.roles.get(role)?;
            return self.models.iter().find(|model| &model.selector == resolved);
        }
        self.models.iter().find(|model| model.selector == selector).or_else(|| self.models.iter().find(|model| model.id == selector))
    }

    /// Another provider with the same model, connected ("The same model is
    /// on OpenRouter").
    pub fn same_elsewhere(&self, model: &Model) -> Option<&Model> {
        let wanted = family(&model.id);
        self.models.iter().find(|other| other.connected && other.provider != model.provider && family(&other.id) == wanted)
    }

    /// Every connected model, by provider then name.
    pub fn connected(&self) -> Vec<&Model> {
        let mut models: Vec<&Model> = self.models.iter().filter(|model| model.connected).collect();
        models.sort_by(|a, b| (&a.provider, &a.name).cmp(&(&b.provider, &b.name)));
        models
    }

    /// What a node says when its model's provider isn't connected (C02):
    /// "DeepSeek isn't connected. The same model is on OpenRouter." (139811).
    pub fn not_connected(&self, selector: &str) -> Option<String> {
        let model = self.find(selector).filter(|model| !model.connected)?;
        let mut text = format!("{} isn't connected.", provider_name(&model.provider));
        if let Some(other) = self.same_elsewhere(model) {
            text.push_str(&format!(" The same model is on {}.", provider_name(&other.provider)));
        }
        Some(text)
    }
}

/// An id without its provider path and version noise, for matching one
/// model across providers (`deepseek/deepseek-v4` ~ `deepseek-v4`).
fn family(id: &str) -> String {
    id.rsplit('/').next().unwrap_or(id).to_lowercase().replace(['.', '_'], "-")
}

/// A model's name the way nodes write it: "Claude Opus 5.5" → "Opus 5.5".
pub fn short_name(name: &str) -> String {
    let name = name.trim();
    for prefix in ["Claude ", "Anthropic "] {
        if let Some(rest) = name.strip_prefix(prefix) {
            return rest.to_owned();
        }
    }
    name.to_owned()
}

/// What a node's model select shows: the short name and the provider's
/// logo (`None`: the globe).
pub fn label(selector: &str) -> (String, Option<&'static str>) {
    let catalog = catalog();
    match catalog.find(selector) {
        Some(model) => (short_name(&model.name), logo(&model.id, &model.provider)),
        None => {
            let selector = selector.trim();
            let provider = selector.split_once('/').map_or("", |(provider, _)| provider);
            (
                super::geometry::model_label(selector),
                if provider == "openrouter" { None } else { crate::chrome::provider_logo::logo(selector, None) },
            )
        }
    }
}

/// A model's logo as the flow editor draws it: through OpenRouter, the
/// globe (and "OpenRouter" by its name), as the design shows DeepSeek V4.
fn logo(id: &str, provider: &str) -> Option<&'static str> {
    if provider == "openrouter" { None } else { crate::chrome::provider_logo::logo(id, Some(provider)) }
}

/// The model a node runs on, if it has one: agents and leads their own,
/// a check its judge's (blank: the light one).
pub fn node_model(kind: &NodeKind) -> Option<String> {
    match kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => Some(agent.model.clone()),
        NodeKind::Branch { condition: Condition::Judge { model, .. } }
        | NodeKind::LoopUntil { condition: Condition::Judge { model, .. }, .. } => {
            Some(if model.trim().is_empty() { "@runner".to_owned() } else { model.clone() })
        }
        _ => None,
    }
}

/// One line of "This flow"'s models: a model, how many nodes run on it,
/// and what they cost about a run.
#[derive(Clone, Debug, PartialEq)]
pub struct Use {
    pub name: String,
    pub provider: String,
    pub logo: Option<&'static str>,
    pub nodes: usize,
    pub cost: f64,
}

/// What a run of `flow` costs about, per model (most expensive first).
pub fn uses(flow: &Flow, catalog: &Catalog) -> Vec<Use> {
    let mut by: BTreeMap<String, Use> = BTreeMap::new();
    let mut add = |graph: &Graph| {
        for node in graph.nodes.iter().filter(|node| !node.off) {
            let Some(selector) = node_model(&node.kind) else { continue };
            let (tokens_in, tokens_out) = if node.kind.agent().is_some() { AGENT_TOKENS } else { CHECK_TOKENS };
            let found = catalog.find(&selector);
            let key = found.map_or_else(|| selector.clone(), |model| model.selector.clone());
            let entry = by.entry(key).or_insert_with(|| Use {
                name: found.map_or_else(|| super::geometry::model_label(&selector), |model| short_name(&model.name)),
                provider: found.map_or_else(String::new, |model| provider_name(&model.provider)),
                logo: found.and_then(|model| logo(&model.id, &model.provider)),
                nodes: 0,
                cost: 0.,
            });
            entry.nodes += 1;
            entry.cost += found.map_or(0., |model| (tokens_in * model.input + tokens_out * model.output) / 1_000_000.);
        }
    };
    add(&flow.graph);
    for swarm in flow.swarms.values() {
        add(&swarm.graph);
    }
    let mut uses: Vec<Use> = by.into_values().collect();
    uses.sort_by(|a, b| b.cost.total_cmp(&a.cost));
    uses
}

/// About what a run of `flow` costs.
pub fn run_cost(flow: &Flow) -> f64 {
    uses(flow, &catalog()).iter().map(|model| model.cost).sum()
}

/// "$0.40", "$0.08", "$1.20".
pub fn money(usd: f64) -> String {
    let usd = if !usd.is_finite() || usd < 0.005 { 0.0 } else { usd };
    crate::display_fmt::format_cost(usd)
}

/// A provider's name as people say it.
pub fn provider_name(provider: &str) -> String {
    match provider {
        "anthropic" | "anthropic-api" => "Anthropic".to_owned(),
        "openai" | "openai-codex" | "openai-codex-device" => "OpenAI".to_owned(),
        "openrouter" => "OpenRouter".to_owned(),
        "deepseek" => "DeepSeek".to_owned(),
        "google" | "google-gemini-cli" | "google-vertex" | "google-antigravity" => "Google".to_owned(),
        "ollama" | "ollama-cloud" => "Ollama".to_owned(),
        other => super::geometry::title_case(other),
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn model(provider: &str, id: &str, name: &str, connected: bool) -> Model {
        Model {
            selector: format!("{provider}/{id}"),
            id: id.into(),
            name: name.into(),
            provider: provider.into(),
            input: 1.,
            output: 4.,
            connected,
        }
    }

    #[test]
    fn selectors_find_models_by_id_role_and_effort() {
        let catalog = Catalog {
            models: vec![
                model("anthropic", "claude-opus-5-5", "Claude Opus 5.5", true),
                model("deepseek", "deepseek-v4", "DeepSeek V4", false),
            ],
            roles: BTreeMap::from([("worker".to_owned(), "deepseek/deepseek-v4".to_owned())]),
        };
        assert_eq!(catalog.find("anthropic/claude-opus-5-5:high").map(|m| m.name.as_str()), Some("Claude Opus 5.5"));
        assert_eq!(catalog.find("deepseek-v4").map(|m| m.provider.as_str()), Some("deepseek"));
        assert_eq!(catalog.find("@worker").map(|m| m.id.as_str()), Some("deepseek-v4"));
        assert_eq!(catalog.find("").map(|m| m.id.as_str()), Some("deepseek-v4"), "blank is the task's own model");
        assert_eq!(short_name("Claude Opus 5.5"), "Opus 5.5");
    }

    #[test]
    fn the_same_model_is_found_on_another_connected_provider() {
        let catalog = Catalog {
            models: vec![
                model("deepseek", "deepseek-v4", "DeepSeek V4", false),
                model("openrouter", "deepseek/deepseek-v4", "DeepSeek V4", true),
            ],
            roles: BTreeMap::new(),
        };
        let direct = catalog.find("deepseek/deepseek-v4").unwrap();
        assert_eq!(catalog.same_elsewhere(direct).map(|m| m.provider.as_str()), Some("openrouter"));
    }

    #[test]
    fn money_never_formats_negative_zero() {
        assert_eq!(money(-0.0), "$0.00");
        assert_eq!(money(-0.001), "$0.00");
        assert_eq!(money(0.0), "$0.00");
        assert_eq!(money(0.4), "$0.40");
    }
}
