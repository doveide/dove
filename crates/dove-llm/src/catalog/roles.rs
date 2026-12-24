//! Flock's model roles: which model a kind of work runs on when the user
//! hasn't picked one in `config.json` `roles`.
//!
//! An unassigned role is derived from the models that have a credential, by
//! family and tier: within a family (Claude, GPT, Gemini, DeepSeek) every
//! model is strong, mid or light, and a role takes the newest model of its
//! tier. Claude: `lead`/`reviewer` → the newest Opus, `worker` → the newest
//! Sonnet, `runner` → the newest Haiku. GPT: base or `-sol` models are
//! strong, `-terra`/`-mini` mid, `-luna`/`-nano` light. Gemini: `pro`
//! strong, `flash` mid, `flash-lite` light. DeepSeek: `pro`/`reasoner`/`r1`
//! strong, `flash`/`chat`/versioned mid.

use crate::types::Model;

/// The chat roles dove knows, with what each is for, in display order.
pub const ROLES: &[(&str, &str)] = &[
    ("lead", "Orchestrates, plans and makes the hard calls; the session's own agent"),
    ("worker", "Implements and fixes what the lead hands out"),
    ("runner", "Fast lookups: search, reading, mechanical edits, titles"),
    ("reviewer", "Checks results and judges diffs"),
];

/// How capable (and expensive) a model is within its family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Strong,
    Mid,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Claude,
    Gpt,
    Gemini,
    DeepSeek,
}

/// Families in the order an unanchored derivation tries them.
const FAMILIES: [Family; 4] = [Family::Claude, Family::Gpt, Family::Gemini, Family::DeepSeek];

/// The tier a built-in role wants; `None` for an unknown role.
pub fn role_tier(role: &str) -> Option<Tier> {
    match role {
        "lead" | "reviewer" => Some(Tier::Strong),
        "worker" => Some(Tier::Mid),
        "runner" => Some(Tier::Light),
        _ => None,
    }
}

/// Where a model sits: its family, tier and version (`claude-opus-5-5` →
/// `[5, 5]`), plus whether it is a dated snapshot or a preview (an alias
/// beats both at the same version).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Class {
    pub family: Family,
    pub tier: Tier,
    pub version: Vec<u32>,
    pub pinned: bool,
}

/// `None` for models outside the known families, or ones that aren't
/// general chat models (realtime, image, `-pro` reasoning tiers, ...).
pub fn classify(model: &Model) -> Option<Class> {
    // Skip OpenRouter tilde aliases (`~deepseek/...`).
    if model.id.starts_with('~') {
        return None;
    }
    // OpenRouter ids carry the vendor: `anthropic/claude-opus-4.5`.
    let id = model.id.rsplit('/').next().unwrap_or(&model.id).to_ascii_lowercase();
    let tokens: Vec<&str> = id.split(['-', '.', '_', ':', '@']).filter(|token| !token.is_empty()).collect();
    let has = |word: &str| tokens.contains(&word);
    let dated = tokens.iter().any(|token| token.len() >= 6 && token.bytes().all(|b| b.is_ascii_digit()));
    let mut version: Vec<u32> = tokens
        .iter()
        .filter(|token| token.len() <= 3)
        .filter_map(|token| {
            let digits: String = token.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
        .collect();
    let (family, tier, pinned) = match tokens.first().copied()? {
        "claude" => {
            let tier = if has("opus") {
                Tier::Strong
            } else if has("sonnet") {
                Tier::Mid
            } else if has("haiku") {
                Tier::Light
            } else {
                return None;
            };
            (Family::Claude, tier, dated)
        }
        "gpt" => {
            const EXCLUDED: [&str; 12] =
                ["pro", "realtime", "audio", "image", "search", "transcribe", "tts", "latest", "oss", "spark", "astra", "chat"];
            if EXCLUDED.iter().any(|word| has(word)) || version.is_empty() {
                return None;
            }
            let tier = if has("luna") || has("nano") {
                Tier::Light
            } else if has("terra") || has("mini") {
                Tier::Mid
            } else {
                Tier::Strong
            };
            (Family::Gpt, tier, dated || has("preview"))
        }
        "gemini" => {
            const EXCLUDED: [&str; 9] = ["image", "live", "computer", "customtools", "latest", "tts", "embedding", "audio", "robotics"];
            if EXCLUDED.iter().any(|word| has(word)) || version.is_empty() {
                return None;
            }
            let tier = if has("pro") {
                Tier::Strong
            } else if has("flash") && has("lite") {
                Tier::Light
            } else if has("flash") {
                Tier::Mid
            } else {
                return None;
            };
            (Family::Gemini, tier, dated || has("preview") || has("exp"))
        }
        "deepseek" => {
            const EXCLUDED: [&str; 17] = [
                "distill",
                "abliterated",
                "uncensored",
                "unrestricted",
                "heretic",
                "chimera",
                "prover",
                "math",
                "vision",
                "coder",
                "latest",
                "free",
                "cheaper",
                "tee",
                "community",
                "fast",
                "ultrafast",
            ];
            if EXCLUDED.iter().any(|word| has(word)) {
                return None;
            }
            // Parse DeepSeek `v4`, `v4.1`, `v3.2`, `r1`, `v4p1` tokens properly.
            version = tokens
                .iter()
                .skip(1)
                .flat_map(|token| {
                    let body = token.strip_prefix('v').or_else(|| token.strip_prefix('r')).unwrap_or(token);
                    body.split('p').collect::<Vec<_>>()
                })
                .filter(|part| !part.is_empty() && part.len() <= 3 && part.bytes().all(|b| b.is_ascii_digit()))
                .filter_map(|part| part.parse::<u32>().ok())
                .collect();
            let mmdd = tokens.iter().any(|token| token.len() == 4 && token.bytes().all(|b| b.is_ascii_digit()));
            let tier = if has("pro") || has("reasoner") || has("r1") {
                Tier::Strong
            } else if has("flash") || has("chat") || !version.is_empty() {
                Tier::Mid
            } else {
                return None;
            };
            (Family::DeepSeek, tier, dated || mmdd || has("exp") || has("preview"))
        }
        _ => return None,
    };
    Some(Class { family, tier, version, pinned })
}

/// Native and subscription providers before metered APIs, then mirrors and
/// gateways.
fn provider_rank(provider: &str) -> usize {
    match provider {
        "anthropic" | "openai-codex" | "google" => 0,
        "openai" | "anthropic-api" | "deepseek" => 1,
        "openrouter" => 3,
        _ => 2,
    }
}

/// The model an unassigned `role` runs on, from `available` (the models
/// with a credential). `anchor` (the conversation's model) picks the family
/// and provider first, so subagents stay on the parent's subscription. A
/// family without the wanted tier lends its nearest tier before another
/// family is tried. `None` for unknown roles or when nothing classifies.
pub fn derive_role(role: &str, available: &[Model], anchor: Option<&Model>) -> Option<Model> {
    let wanted = role_tier(role)?;
    let tiers: [Tier; 3] = match wanted {
        Tier::Strong => [Tier::Strong, Tier::Mid, Tier::Light],
        Tier::Mid => [Tier::Mid, Tier::Strong, Tier::Light],
        Tier::Light => [Tier::Light, Tier::Mid, Tier::Strong],
    };
    let classes: Vec<(&Model, Class)> = available.iter().filter_map(|model| classify(model).map(|class| (model, class))).collect();
    let anchor_family = anchor.and_then(classify).map(|class| class.family);
    let families = anchor_family.into_iter().chain(FAMILIES.into_iter().filter(|family| Some(*family) != anchor_family));
    for family in families {
        for tier in tiers {
            let best = classes.iter().filter(|(_, class)| class.family == family && class.tier == tier).max_by(|(a, ac), (b, bc)| {
                let anchored = |model: &Model| anchor.is_some_and(|anchor| anchor.provider == model.provider);
                ac.version
                    .cmp(&bc.version)
                    .then(anchored(a).cmp(&anchored(b)))
                    .then(provider_rank(&b.provider).cmp(&provider_rank(&a.provider)))
                    .then(bc.pinned.cmp(&ac.pinned))
                    .then(b.id.len().cmp(&a.id.len()))
                    .then(b.id.cmp(&a.id))
            });
            if let Some((model, _)) = best {
                return Some((*model).clone());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Api, Compat, Pricing};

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

    fn catalog() -> Vec<Model> {
        [
            ("anthropic", "claude-fable-5-2"),
            ("anthropic", "claude-haiku-4-5"),
            ("anthropic", "claude-haiku-4-5-20251001"),
            ("anthropic", "claude-haiku-5-5"),
            ("anthropic", "claude-opus-4-5-20251101"),
            ("anthropic", "claude-opus-4-8"),
            ("anthropic", "claude-opus-5"),
            ("anthropic", "claude-opus-5-5"),
            ("anthropic", "claude-sonnet-4-5"),
            ("anthropic", "claude-sonnet-5-5"),
            ("anthropic", "claude-sonnet-5"),
            ("openai", "gpt-5"),
            ("openai", "gpt-5-mini"),
            ("openai", "gpt-5-nano"),
            ("openai", "gpt-5.5-pro"),
            ("openai", "gpt-5.6-sol"),
            ("openai", "gpt-6-astra"),
            ("openai", "gpt-6-luna"),
            ("openai", "gpt-6.1-sol"),
            ("openai", "gpt-6.1-terra"),
            ("openai", "gpt-realtime-2.1"),
            ("openai", "gpt-daybreak-blue-latest"),
            ("google", "gemini-2.5-flash-lite"),
            ("google", "gemini-3.1-pro-preview"),
            ("google", "gemini-3.1-pro-preview-customtools"),
            ("google", "gemini-3.5-flash-lite"),
            ("google", "gemini-3.8-flash"),
            ("google", "gemini-flash-latest"),
            ("openrouter", "anthropic/claude-opus-5.5"),
        ]
        .into_iter()
        .map(|(provider, id)| model(provider, id))
        .collect()
    }

    fn derived(role: &str, available: &[Model], anchor: Option<&Model>) -> String {
        derive_role(role, available, anchor).map(|m| format!("{}/{}", m.provider, m.id)).unwrap_or_default()
    }

    #[test]
    fn claude_roles_take_the_newest_model_of_each_tier() {
        let all = catalog();
        for role in ["lead", "reviewer"] {
            assert_eq!(derived(role, &all, None), "anthropic/claude-opus-5-5", "{role}");
        }
        assert_eq!(derived("worker", &all, None), "anthropic/claude-sonnet-5-5");
        assert_eq!(derived("runner", &all, None), "anthropic/claude-haiku-5-5");
        assert_eq!(derive_role("critic", &all, None), None, "unknown roles aren't derived");
    }

    #[test]
    fn gpt_and_gemini_tiers() {
        let gpt: Vec<Model> = catalog().into_iter().filter(|m| m.provider.as_ref() == "openai").collect();
        assert_eq!(derived("lead", &gpt, None), "openai/gpt-6.1-sol");
        assert_eq!(derived("worker", &gpt, None), "openai/gpt-6.1-terra");
        assert_eq!(derived("runner", &gpt, None), "openai/gpt-6-luna");
        let gemini: Vec<Model> = catalog().into_iter().filter(|m| m.provider.as_ref() == "google").collect();
        assert_eq!(derived("lead", &gemini, None), "google/gemini-3.1-pro-preview");
        assert_eq!(derived("worker", &gemini, None), "google/gemini-3.8-flash");
        assert_eq!(derived("runner", &gemini, None), "google/gemini-3.5-flash-lite");
    }

    #[test]
    fn the_anchor_picks_family_and_provider() {
        let all = catalog();
        let sol = model("openai", "gpt-6.1-sol");
        assert_eq!(derived("runner", &all, Some(&sol)), "openai/gpt-6-luna");
        let routed = model("openrouter", "anthropic/claude-opus-5.5");
        assert_eq!(derived("lead", &all, Some(&routed)), "openrouter/anthropic/claude-opus-5.5");
        // Same version on two providers: the native one, unanchored.
        assert_eq!(derived("lead", &all, None), "anthropic/claude-opus-5-5");
    }

    #[test]
    fn the_subscription_beats_the_api_key_unless_anchored() {
        let both = vec![model("anthropic-api", "claude-opus-5-5"), model("anthropic", "claude-opus-5-5")];
        assert_eq!(derived("lead", &both, None), "anthropic/claude-opus-5-5");
        let keyed = model("anthropic-api", "claude-opus-5-5");
        assert_eq!(derived("worker", &both, Some(&keyed)), "anthropic-api/claude-opus-5-5");
        assert_eq!(derived("lead", &both[..1], None), "anthropic-api/claude-opus-5-5");
    }

    #[test]
    fn a_missing_tier_borrows_the_nearest_one_in_the_family() {
        let only_opus = vec![model("anthropic", "claude-opus-5-5"), model("openai", "gpt-6-luna")];
        assert_eq!(derived("runner", &only_opus, None), "anthropic/claude-opus-5-5");
        let none = vec![model("ollama", "qwen3:8b")];
        assert_eq!(derive_role("lead", &none, None), None);
    }

    #[test]
    fn aliases_beat_dated_snapshots() {
        let haikus = vec![model("anthropic", "claude-haiku-4-5-20251001"), model("anthropic", "claude-haiku-4-5")];
        assert_eq!(derived("runner", &haikus, None), "anthropic/claude-haiku-4-5");
        let class = classify(&model("anthropic", "claude-opus-4-5-20251101")).unwrap();
        assert_eq!((class.tier, class.version, class.pinned), (Tier::Strong, vec![4, 5], true));
    }

    #[test]
    fn deepseek_family_derives_tiers_and_parses_v_versions() {
        let ds = vec![
            model("venice", "deepseek-v3.2"),
            model("venice", "deepseek-v4-pro"),
            model("venice", "deepseek-v4-1-flash-1017"),
            model("venice", "deepseek-v4-1-flash-1214"),
            model("venice", "deepseek-v4-1-flash"),
            model("venice", "deepseek-v4-1-flash-1017-ultrafast"),
            model("openrouter", "~deepseek/deepseek-pro-latest"),
        ];
        assert_eq!(derived("lead", &ds, None), "venice/deepseek-v4-pro");
        assert_eq!(derived("reviewer", &ds, None), "venice/deepseek-v4-pro");
        assert_eq!(derived("worker", &ds, None), "venice/deepseek-v4-1-flash");
        assert_eq!(derived("runner", &ds, None), "venice/deepseek-v4-1-flash");
        let c1214 = classify(&model("venice", "deepseek-v4-1-flash-1214")).unwrap();
        assert_eq!((c1214.family, c1214.tier, c1214.version, c1214.pinned), (Family::DeepSeek, Tier::Mid, vec![4, 1], true));
        assert!(classify(&model("openrouter", "~deepseek/deepseek-pro-latest")).is_none());
        assert!(classify(&model("venice", "deepseek-v4-1-flash-1017-ultrafast")).is_none());
    }
}
