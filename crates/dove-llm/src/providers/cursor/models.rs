//! Cursor's model list (`agent.v1.AgentService/GetUsableModels`) and the
//! wire identity of a requested model.
//!
//! Every account-usable slug is its own model, carrying its effort in the
//! id, which is the request Cursor's run endpoint accepts verbatim.

use std::{
    collections::HashMap,
    io::Read as _,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use anyhow::{Context as _, bail};

use super::{
    DEFAULT_BASE_URL, PROVIDER, client_headers,
    connect::unary_body,
    proto::{Enc, Msg},
    request::WireModel,
};
use crate::{
    http,
    providers::uuid_v4,
    types::{Api, Compat, Model, Pricing},
};

pub(crate) const GET_USABLE_MODELS_PATH: &str = "/agent.v1.AgentService/GetUsableModels";
const DEFAULT_CONTEXT_WINDOW: u32 = 200_000;
const DEFAULT_MAX_TOKENS: u32 = 64_000;
const ONE_MILLION: u32 = 1_000_000;
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
const EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// `max_mode` per wire id, as the last discovery reported it.
static MAX_MODE: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(Default::default);

/// The models the account behind `token` can run, sorted by id.
pub fn discover(token: &str, base_url: Option<&str>) -> anyhow::Result<Vec<Model>> {
    let base_url = base_url.filter(|url| !url.is_empty()).unwrap_or(DEFAULT_BASE_URL).trim_end_matches('/');
    let mut request =
        http::agent().post(format!("{base_url}{GET_USABLE_MODELS_PATH}")).config().timeout_global(Some(DISCOVERY_TIMEOUT)).build();
    for (name, value) in client_headers(token, "application/proto")
        .into_iter()
        .chain([("connect-protocol-version".into(), "1".into()), ("x-request-id".into(), uuid_v4())])
    {
        request = request.header(name, value);
    }
    let response = request.send(&Enc::new().finish()).context("Cursor model list")?;
    let status = response.status().as_u16();
    let mut body = Vec::new();
    response.into_body().into_reader().take(16 * 1024 * 1024).read_to_end(&mut body)?;
    if !(200..300).contains(&status) {
        bail!("Cursor model list: HTTP {status}: {}", http::error_body_detail(&String::from_utf8_lossy(&body)));
    }
    let response = Msg::decode(unary_body(&body)).context("Cursor model list: undecodable response")?;
    let mut models: Vec<Model> = Vec::new();
    let mut max_mode = HashMap::new();
    for details in response.all_msgs(1) {
        let Some(model) = normalize(&details, base_url) else { continue };
        max_mode.insert(model.id.to_string(), details.bool(7));
        models.retain(|existing| existing.id != model.id);
        models.push(model);
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    lock().extend(max_mode);
    Ok(models)
}

fn lock() -> std::sync::MutexGuard<'static, HashMap<String, bool>> {
    MAX_MODE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One `ModelDetails` row as a dove model.
fn normalize(details: &Msg<'_>, base_url: &str) -> Option<Model> {
    let id = details.string(1).trim().to_owned();
    if id.is_empty() {
        return None;
    }
    let aliases: Vec<String> = details.all_bytes(6).into_iter().map(|alias| String::from_utf8_lossy(alias).into_owned()).collect();
    let labels: Vec<String> = [details.string(4), details.string(5), details.string(3)].into_iter().chain(aliases).collect();
    let name = labels.iter().map(|label| label.trim()).find(|label| !label.is_empty()).unwrap_or(&id).to_owned();
    let class = classify(&id);
    let labeled_1m = [id.as_str()].into_iter().chain(labels.iter().map(String::as_str)).any(names_1m);
    let max_mode_1m = details.bool(7) && matches!(class, Class::Anthropic | Class::Gemini);
    let context_window = if labeled_1m || max_mode_1m || native_1m(&id) { ONE_MILLION } else { DEFAULT_CONTEXT_WINDOW };
    Some(Model {
        provider: PROVIDER.into(),
        id: id.as_str().into(),
        name: name.into(),
        api: Api::CursorAgent,
        base_url: base_url.into(),
        context_window,
        max_tokens: DEFAULT_MAX_TOKENS,
        images: accepts_images(&id, class),
        // The effort rides in the wire id (`-low`, `-high`, ...).
        thinking: None,
        pricing: Pricing::default(),
        compat: Compat::default(),
        headers: Vec::new(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Anthropic,
    Gemini,
    OpenAi,
    Other,
}

fn classify(id: &str) -> Class {
    let id = id.to_ascii_lowercase();
    if ["claude", "opus", "sonnet", "haiku", "fable"].iter().any(|family| id.contains(family)) {
        Class::Anthropic
    } else if id.contains("gemini") {
        Class::Gemini
    } else if id.starts_with("gpt-") || (id.starts_with('o') && id[1..].starts_with(|ch: char| ch.is_ascii_digit())) {
        Class::OpenAi
    } else {
        Class::Other
    }
}

/// A `1M` label anywhere in a name or id.
fn names_1m(label: &str) -> bool {
    label.to_ascii_lowercase().split(|ch: char| !ch.is_ascii_alphanumeric()).any(|word| word == "1m")
}

/// Families Cursor serves at 1M without a label: Kimi K3 (`providers/cursor.kdl`
/// floor) and GLM 5.2+ coding SKUs.
fn native_1m(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    let k3 = id.contains("kimi-k3") || id == "k3" || id.ends_with("/k3");
    let glm = id.strip_prefix("glm-").is_some_and(|rest| {
        let version: String = rest.chars().take_while(|ch| ch.is_ascii_digit() || *ch == '.').collect();
        let vision = rest[version.len()..].starts_with('v') || rest.contains("vision");
        let mut parts = version.split('.').map(|part| part.parse::<u32>().unwrap_or(0));
        let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        !vision && (major > 5 || (major == 5 && minor >= 2))
    });
    k3 || glm
}

/// Image input: the multimodal native families, plus the Cursor-only ones
/// `providers/cursor.kdl` verified (Grok 4, Composer 2.5, Kimi K3).
fn accepts_images(id: &str, class: Class) -> bool {
    let id = id.to_ascii_lowercase();
    matches!(class, Class::Anthropic | Class::Gemini | Class::OpenAi)
        || ["cursor-grok-4", "grok-4", "composer-2.5"].iter().any(|prefix| id.starts_with(prefix))
        || id.contains("kimi-k3")
        || id == "k3"
}

/// `(logical id, effort)` of an effort sibling slug: `gpt-5.2-high` →
/// `(gpt-5.2, high)`, `gpt-5.2-high-fast` → `(gpt-5.2-fast, high)`.
fn split_effort(id: &str) -> Option<(String, &str)> {
    let (stem, lane) = match id.strip_suffix("-fast") {
        Some(stem) => (stem, "-fast"),
        None => (id, ""),
    };
    let (base, effort) = stem.rsplit_once('-')?;
    EFFORTS.contains(&effort).then(|| (format!("{base}{lane}"), effort))
}

/// Cursor serves the `xhigh` and `max` tiers in max mode: the fallback for
/// a slug neither discovery nor [`BUNDLED_MAX_MODE`] knows.
fn max_mode_wire_id(id: &str) -> bool {
    split_effort(id).is_some_and(|(_, effort)| effort == "xhigh" || effort == "max")
}

/// `cursorMaxMode` of the catalog's bundled Cursor rows and their per-slug
/// `cursorMaxModeRoutes` (`packages/catalog/src/models.json` at be96cff),
/// sorted by id. The suffix guess misses both ways: Cursor runs the Opus
/// `-fast` lane in max mode and leaves tiers such as `claude-4.6-opus-max`
/// and `claude-opus-4-7-xhigh` out of it.
const BUNDLED_MAX_MODE: &[(&str, bool)] = &[
    ("claude-4-sonnet", false),
    ("claude-4-sonnet-thinking", false),
    ("claude-4.5-opus-high", false),
    ("claude-4.5-opus-high-thinking", false),
    ("claude-4.5-sonnet", false),
    ("claude-4.5-sonnet-thinking", false),
    ("claude-4.6-opus-high", false),
    ("claude-4.6-opus-high-thinking", false),
    ("claude-4.6-opus-max", false),
    ("claude-4.6-opus-max-thinking", false),
    ("claude-4.6-sonnet-medium", false),
    ("claude-4.6-sonnet-medium-thinking", false),
    ("claude-fable-5-1-high", false),
    ("claude-fable-5-1-low", false),
    ("claude-fable-5-1-max", false),
    ("claude-fable-5-1-medium", false),
    ("claude-fable-5-1-thinking-high", false),
    ("claude-fable-5-1-thinking-low", false),
    ("claude-fable-5-1-thinking-max", false),
    ("claude-fable-5-1-thinking-medium", false),
    ("claude-fable-5-1-thinking-xhigh", false),
    ("claude-fable-5-1-xhigh", false),
    ("claude-fable-5-high", false),
    ("claude-fable-5-low", false),
    ("claude-fable-5-max", false),
    ("claude-fable-5-medium", false),
    ("claude-fable-5-thinking-high", false),
    ("claude-fable-5-thinking-low", false),
    ("claude-fable-5-thinking-max", false),
    ("claude-fable-5-thinking-medium", false),
    ("claude-fable-5-thinking-xhigh", false),
    ("claude-fable-5-xhigh", false),
    ("claude-opus-4-7-high", false),
    ("claude-opus-4-7-high-fast", true),
    ("claude-opus-4-7-low", false),
    ("claude-opus-4-7-low-fast", true),
    ("claude-opus-4-7-max", false),
    ("claude-opus-4-7-max-fast", true),
    ("claude-opus-4-7-medium", false),
    ("claude-opus-4-7-medium-fast", true),
    ("claude-opus-4-7-thinking-high", false),
    ("claude-opus-4-7-thinking-high-fast", true),
    ("claude-opus-4-7-thinking-low", false),
    ("claude-opus-4-7-thinking-low-fast", true),
    ("claude-opus-4-7-thinking-max", false),
    ("claude-opus-4-7-thinking-max-fast", true),
    ("claude-opus-4-7-thinking-medium", false),
    ("claude-opus-4-7-thinking-medium-fast", true),
    ("claude-opus-4-7-thinking-xhigh", false),
    ("claude-opus-4-7-thinking-xhigh-fast", true),
    ("claude-opus-4-7-xhigh", false),
    ("claude-opus-4-7-xhigh-fast", true),
    ("claude-opus-4-8-high", false),
    ("claude-opus-4-8-high-fast", true),
    ("claude-opus-4-8-low", false),
    ("claude-opus-4-8-low-fast", true),
    ("claude-opus-4-8-max", false),
    ("claude-opus-4-8-max-fast", true),
    ("claude-opus-4-8-medium", false),
    ("claude-opus-4-8-medium-fast", true),
    ("claude-opus-4-8-thinking-high", false),
    ("claude-opus-4-8-thinking-high-fast", true),
    ("claude-opus-4-8-thinking-low", false),
    ("claude-opus-4-8-thinking-low-fast", true),
    ("claude-opus-4-8-thinking-max", false),
    ("claude-opus-4-8-thinking-max-fast", true),
    ("claude-opus-4-8-thinking-medium", false),
    ("claude-opus-4-8-thinking-medium-fast", true),
    ("claude-opus-4-8-thinking-xhigh", false),
    ("claude-opus-4-8-thinking-xhigh-fast", true),
    ("claude-opus-4-8-xhigh", false),
    ("claude-opus-4-8-xhigh-fast", true),
    ("claude-opus-5-5", false),
    ("claude-opus-5-5-fast", true),
    ("claude-opus-5-5-high", false),
    ("claude-opus-5-5-high-fast", true),
    ("claude-opus-5-5-low", false),
    ("claude-opus-5-5-low-fast", true),
    ("claude-opus-5-5-max", false),
    ("claude-opus-5-5-max-fast", true),
    ("claude-opus-5-5-medium", false),
    ("claude-opus-5-5-medium-fast", true),
    ("claude-opus-5-5-xhigh", false),
    ("claude-opus-5-5-xhigh-fast", true),
    ("claude-opus-5-high", false),
    ("claude-opus-5-high-fast", true),
    ("claude-opus-5-low", false),
    ("claude-opus-5-low-fast", true),
    ("claude-opus-5-medium", false),
    ("claude-opus-5-medium-fast", true),
    ("claude-opus-5-thinking-high", false),
    ("claude-opus-5-thinking-high-fast", true),
    ("claude-opus-5-thinking-low", false),
    ("claude-opus-5-thinking-low-fast", true),
    ("claude-opus-5-thinking-max", false),
    ("claude-opus-5-thinking-max-fast", true),
    ("claude-opus-5-thinking-medium", false),
    ("claude-opus-5-thinking-medium-fast", true),
    ("claude-opus-5-thinking-xhigh", false),
    ("claude-opus-5-thinking-xhigh-fast", true),
    ("claude-sonnet-5-high", false),
    ("claude-sonnet-5-low", false),
    ("claude-sonnet-5-max", false),
    ("claude-sonnet-5-medium", false),
    ("claude-sonnet-5-thinking-high", false),
    ("claude-sonnet-5-thinking-low", false),
    ("claude-sonnet-5-thinking-max", false),
    ("claude-sonnet-5-thinking-medium", false),
    ("claude-sonnet-5-thinking-xhigh", false),
    ("claude-sonnet-5-xhigh", false),
    ("composer-2.5", false),
    ("composer-2.5-fast", false),
    ("cursor-grok-4.5", false),
    ("cursor-grok-4.5-fast", false),
    ("cursor-grok-4.5-high", false),
    ("cursor-grok-4.5-high-fast", false),
    ("cursor-grok-4.5-low", false),
    ("cursor-grok-4.5-low-fast", false),
    ("cursor-grok-4.5-medium", false),
    ("cursor-grok-4.5-medium-fast", false),
    ("cursor-grok-4.6", true),
    ("cursor-grok-4.6-fast", true),
    ("cursor-grok-4.6-high", false),
    ("cursor-grok-4.6-high-fast", false),
    ("cursor-grok-4.6-low", false),
    ("cursor-grok-4.6-low-fast", false),
    ("cursor-grok-4.6-medium", false),
    ("cursor-grok-4.6-medium-fast", false),
    ("cursor-grok-4.6-xhigh", false),
    ("cursor-grok-4.6-xhigh-fast", false),
    ("default", false),
    ("gemini-3-flash", false),
    ("gemini-3.1-pro", false),
    ("gemini-3.5-flash", false),
    ("gemini-3.6-flash", false),
    ("gemini-3.6-flash-high", false),
    ("gemini-3.6-flash-low", false),
    ("gemini-3.6-flash-medium", false),
    ("gemini-3.6-flash-minimal", false),
    ("gemini-3.7-flash", false),
    ("gemini-3.7-flash-high", false),
    ("gemini-3.7-flash-low", false),
    ("gemini-3.7-flash-medium", false),
    ("gemini-3.8-flash", false),
    ("gemini-3.8-flash-high", false),
    ("gemini-3.8-flash-low", false),
    ("gemini-3.8-flash-medium", false),
    ("glm-5.2", false),
    ("glm-5.2-high", false),
    ("glm-5.2-max", false),
    ("gpt-5-mini", false),
    ("gpt-5.1", false),
    ("gpt-5.1-high", false),
    ("gpt-5.1-low", false),
    ("gpt-5.2", false),
    ("gpt-5.2-fast", false),
    ("gpt-5.2-high", false),
    ("gpt-5.2-high-fast", false),
    ("gpt-5.2-low", false),
    ("gpt-5.2-low-fast", false),
    ("gpt-5.2-xhigh", false),
    ("gpt-5.2-xhigh-fast", false),
    ("gpt-5.3-codex", false),
    ("gpt-5.3-codex-fast", false),
    ("gpt-5.3-codex-high", false),
    ("gpt-5.3-codex-high-fast", false),
    ("gpt-5.3-codex-low", false),
    ("gpt-5.3-codex-low-fast", false),
    ("gpt-5.3-codex-xhigh", false),
    ("gpt-5.3-codex-xhigh-fast", false),
    ("gpt-5.4", false),
    ("gpt-5.4-fast", false),
    ("gpt-5.4-high", false),
    ("gpt-5.4-high-fast", false),
    ("gpt-5.4-low", false),
    ("gpt-5.4-medium", false),
    ("gpt-5.4-medium-fast", false),
    ("gpt-5.4-mini", false),
    ("gpt-5.4-mini-high", false),
    ("gpt-5.4-mini-low", false),
    ("gpt-5.4-mini-medium", false),
    ("gpt-5.4-mini-none", false),
    ("gpt-5.4-mini-xhigh", false),
    ("gpt-5.4-nano", false),
    ("gpt-5.4-nano-high", false),
    ("gpt-5.4-nano-low", false),
    ("gpt-5.4-nano-medium", false),
    ("gpt-5.4-nano-none", false),
    ("gpt-5.4-nano-xhigh", false),
    ("gpt-5.4-xhigh", false),
    ("gpt-5.4-xhigh-fast", false),
    ("gpt-5.5", false),
    ("gpt-5.5-extra-high", false),
    ("gpt-5.5-extra-high-fast", false),
    ("gpt-5.5-fast", false),
    ("gpt-5.5-high", false),
    ("gpt-5.5-high-fast", false),
    ("gpt-5.5-low", false),
    ("gpt-5.5-low-fast", false),
    ("gpt-5.5-medium", false),
    ("gpt-5.5-medium-fast", false),
    ("gpt-5.5-none", false),
    ("gpt-5.5-none-fast", false),
    ("gpt-5.6-luna", true),
    ("gpt-5.6-luna-fast", true),
    ("gpt-5.6-luna-high", false),
    ("gpt-5.6-luna-high-fast", false),
    ("gpt-5.6-luna-low", false),
    ("gpt-5.6-luna-low-fast", false),
    ("gpt-5.6-luna-max", false),
    ("gpt-5.6-luna-max-fast", false),
    ("gpt-5.6-luna-medium", false),
    ("gpt-5.6-luna-medium-fast", false),
    ("gpt-5.6-luna-none", false),
    ("gpt-5.6-luna-none-fast", false),
    ("gpt-5.6-luna-xhigh", false),
    ("gpt-5.6-luna-xhigh-fast", false),
    ("gpt-5.6-sol", true),
    ("gpt-5.6-sol-fast", true),
    ("gpt-5.6-sol-high", false),
    ("gpt-5.6-sol-high-fast", false),
    ("gpt-5.6-sol-low", false),
    ("gpt-5.6-sol-low-fast", false),
    ("gpt-5.6-sol-max", false),
    ("gpt-5.6-sol-max-fast", false),
    ("gpt-5.6-sol-medium", false),
    ("gpt-5.6-sol-medium-fast", false),
    ("gpt-5.6-sol-none", false),
    ("gpt-5.6-sol-none-fast", false),
    ("gpt-5.6-sol-xhigh", false),
    ("gpt-5.6-sol-xhigh-fast", false),
    ("gpt-5.6-terra", true),
    ("gpt-5.6-terra-fast", true),
    ("gpt-5.6-terra-high", false),
    ("gpt-5.6-terra-high-fast", false),
    ("gpt-5.6-terra-low", false),
    ("gpt-5.6-terra-low-fast", false),
    ("gpt-5.6-terra-max", false),
    ("gpt-5.6-terra-max-fast", false),
    ("gpt-5.6-terra-medium", false),
    ("gpt-5.6-terra-medium-fast", false),
    ("gpt-5.6-terra-none", false),
    ("gpt-5.6-terra-none-fast", false),
    ("gpt-5.6-terra-xhigh", false),
    ("gpt-5.6-terra-xhigh-fast", false),
    ("grok-4.7", true),
    ("grok-4.7-fast", true),
    ("grok-4.7-high", false),
    ("grok-4.7-high-fast", false),
    ("grok-4.7-low", false),
    ("grok-4.7-low-fast", false),
    ("grok-4.7-medium", false),
    ("grok-4.7-medium-fast", false),
    ("grok-4.7-xhigh", false),
    ("grok-4.7-xhigh-fast", false),
    ("kimi-k2.7-code", false),
    ("kimi-k3-high", false),
    ("kimi-k3-low", false),
    ("kimi-k3-max", false),
    ("muse-spark-1.3", false),
    ("muse-spark-1.3-high", false),
    ("muse-spark-1.3-low", false),
    ("muse-spark-1.3-max", false),
    ("muse-spark-1.3-medium", false),
    ("muse-spark-1.3-minimal", false),
    ("muse-spark-1.3-xhigh", false),
];

/// Max mode for `id`: the last discovery's marker, else the bundled one,
/// else the suffix guess.
fn max_mode(id: &str) -> bool {
    lock().get(id).copied().unwrap_or_else(|| {
        BUNDLED_MAX_MODE
            .binary_search_by(|(known, _)| (*known).cmp(id))
            .map_or_else(|_| max_mode_wire_id(id), |index| BUNDLED_MAX_MODE[index].1)
    })
}

/// The requested model's wire identity. `discovered` sends the slug
/// verbatim, the retry after a normalized pair is refused as an unknown
/// model.
pub(crate) fn wire_model(model: &Model, discovered: bool) -> WireModel {
    let id = model.id.to_string();
    let max_mode = max_mode(&id);
    let verbatim = |parameters: Vec<(String, String)>| WireModel { model_id: id.clone(), details_id: id.clone(), parameters, max_mode };
    if discovered {
        return verbatim(Vec::new());
    }
    // OpenAI-family siblings carry the effort as a `reasoning` parameter on
    // the base id; the slug stays in `modelDetails`.
    if let Some((base, effort)) = split_effort(&id)
        && classify(&base) == Class::OpenAi
    {
        let parameters = if effort == "none" { Vec::new() } else { vec![("reasoning".to_owned(), effort.to_owned())] };
        return WireModel { model_id: base, details_id: id.clone(), parameters, max_mode };
    }
    // A bare `composer-2.5` resolves to the Fast lane server-side
    // (`cursor-model-parameter` in the catalog's `runtime/behavior.kdl`).
    if id == "composer-2.5" {
        return verbatim(vec![("fast".to_owned(), "false".to_owned())]);
    }
    verbatim(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{
        cursor::connect::frame,
        test_support::{model, serve},
    };

    #[test]
    fn openai_effort_siblings_send_a_reasoning_parameter() {
        let gpt = model(Api::CursorAgent, PROVIDER, "gpt-5.2-high-fast", "");
        let wire = wire_model(&gpt, false);
        assert_eq!(wire.model_id, "gpt-5.2-fast");
        assert_eq!(wire.details_id, "gpt-5.2-high-fast");
        assert_eq!(wire.parameters, vec![("reasoning".to_owned(), "high".to_owned())]);
        assert!(!wire.max_mode);
        let verbatim = wire_model(&gpt, true);
        assert_eq!((verbatim.model_id.as_str(), verbatim.parameters.len()), ("gpt-5.2-high-fast", 0));

        let off = wire_model(&model(Api::CursorAgent, PROVIDER, "gpt-5.2-none", ""), false);
        assert_eq!((off.model_id.as_str(), off.parameters.len()), ("gpt-5.2", 0));

        let claude = wire_model(&model(Api::CursorAgent, PROVIDER, "claude-opus-4-7-xhigh", ""), false);
        assert_eq!(claude.model_id, "claude-opus-4-7-xhigh");
        assert!(!claude.max_mode, "the catalog keeps this xhigh tier out of max mode");

        let composer = wire_model(&model(Api::CursorAgent, PROVIDER, "composer-2.5", ""), false);
        assert_eq!(composer.parameters, vec![("fast".to_owned(), "false".to_owned())]);
    }

    #[test]
    fn bundled_slugs_take_omps_max_mode_flag() {
        let max = |id: &str| wire_model(&model(Api::CursorAgent, PROVIDER, id, ""), false).max_mode;
        assert!(!max("claude-4.6-opus-max"), "a -max reasoning tier, not max mode");
        assert!(max("claude-opus-4-8-high-fast"), "the Opus -fast lane runs in max mode");
        assert!(!max("gpt-5.6-sol-max"));
        // Unknown to discovery and the bundled data: the suffix guess.
        assert!(max("some-future-model-xhigh"));
        assert!(!max("some-future-model-high"));
        assert!(BUNDLED_MAX_MODE.windows(2).all(|pair| pair[0].0 < pair[1].0), "sorted for binary search");
    }

    fn details(build: impl FnOnce(&mut Enc)) -> Vec<u8> {
        let mut details = Enc::new();
        build(&mut details);
        details.finish()
    }

    #[test]
    fn usable_models_become_cursor_models() {
        let mut response = Enc::new();
        response.bytes_always(
            1,
            &details(|row| {
                row.string(1, "claude-opus-5-high").string(4, "Opus 5 High").bool_always(7, true);
            }),
        );
        response.bytes_always(
            1,
            &details(|row| {
                row.string(1, "composer-2.5").string(4, "Composer 2.5");
            }),
        );
        response.bytes_always(
            1,
            &details(|row| {
                row.string(1, "gpt-5.5-1m").string(5, "GPT-5.5 1M");
            }),
        );
        response.bytes_always(
            1,
            &details(|row| {
                row.string(1, "  ");
            }),
        );
        let body = frame(&response.finish(), 0);
        let (base, requests) = serve(vec![(200, "application/proto", body)]);
        let models = discover("test-token", Some(&base)).unwrap();
        let ids: Vec<&str> = models.iter().map(|model| &*model.id).collect();
        assert_eq!(ids, ["claude-opus-5-high", "composer-2.5", "gpt-5.5-1m"]);
        assert_eq!(&*models[0].name, "Opus 5 High");
        assert_eq!(models[0].context_window, ONE_MILLION, "max mode Claude is 1M");
        assert!(models[0].images);
        assert_eq!(models[1].context_window, DEFAULT_CONTEXT_WINDOW);
        assert!(models[1].images, "Composer 2.5 takes images");
        assert_eq!(models[2].context_window, ONE_MILLION, "1M label");
        assert_eq!(models[0].api, Api::CursorAgent);
        assert!(wire_model(&models[0], false).max_mode, "discovered max mode sticks");

        let request = requests.recv().unwrap();
        assert_eq!(request.path, GET_USABLE_MODELS_PATH);
        assert_eq!(request.header("authorization"), Some("Bearer test-token"));
        assert_eq!(request.header("x-cursor-client-type"), Some("cli"));
        assert_eq!(request.header("content-type"), Some("application/proto"));
    }

    #[test]
    fn a_refused_model_list_is_an_error() {
        let (base, _requests) = serve(vec![(401, "application/json", br#"{"code":"unauthenticated"}"#.to_vec())]);
        let error = discover("bad", Some(&base)).unwrap_err().to_string();
        assert!(error.contains("HTTP 401"), "{error}");
    }

    #[test]
    fn one_m_detection() {
        assert!(names_1m("Opus 5 1M"));
        assert!(!names_1m("gpt-51m"));
        assert!(native_1m("glm-5.2"));
        assert!(native_1m("kimi-k3-high"));
        assert!(!native_1m("glm-5.1"));
    }
}
