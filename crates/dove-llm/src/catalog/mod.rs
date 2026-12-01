//! The model catalog: the bundled snapshot ([`bundled`]), the providers'
//! own rows ([`spec`]), models discovered from local servers and signed-in
//! providers (cached in `models.db`), and `models.yml`.
//!
//! Assembly: bundled rows, every catalog provider's rows, discovered
//! models in place of their provider's rows, then `models.yml` provider
//! overrides, custom models and `modelOverrides`.

pub mod bundled;
mod cache;
pub mod codex;
pub mod cost;
pub mod discovery;
pub mod models_yml;
pub mod roles;
pub mod spec;

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub use cost::price;

use self::{cache::ModelCache, models_yml::ModelsConfig};
use crate::{
    auth::{CredentialSource, env::DotEnv},
    types::{Api, Compat, MaxTokensField, Model, ReasoningFormat},
};

/// Every known model. Cheap to share; a background refresh swaps the list
/// in place, so readers get snapshots.
pub struct Catalog {
    models: RwLock<Arc<[Model]>>,
    /// `None` for [`Catalog::from_models`]: nothing on disk, no refresh.
    store: Option<Store>,
}

struct Store {
    agent_dir: PathBuf,
    /// `models.yml`, re-read by [`Catalog::rescan`].
    config: RwLock<ModelsConfig>,
    config_error: RwLock<Option<String>>,
    dotenv: DotEnv,
    sources: Mutex<Sources>,
    refreshing: AtomicBool,
    /// Signs catalog providers' model lists ([`Catalog::set_credentials`]).
    creds: RwLock<Option<Arc<dyn CredentialSource>>>,
}

/// What the model list is assembled from.
struct Sources {
    /// [`bundled::models`], mapped once.
    bundled: Vec<Model>,
    discovered: BTreeMap<String, Vec<Model>>,
}

impl Catalog {
    pub fn load(agent_dir: &Path) -> anyhow::Result<Self> {
        let (config, config_error) = ModelsConfig::load(agent_dir);
        if let Some(err) = &config_error {
            log::warn!("models.yml ignored: {err}");
        }
        let mut discovered = BTreeMap::new();
        match ModelCache::open(&agent_dir.join("models.db")) {
            Ok(cache) => match cache.discovered() {
                Ok(models) => discovered = models,
                Err(err) => log::warn!("reading cached local models: {err:#}"),
            },
            Err(err) => log::warn!("models.db unavailable, using the bundled catalog: {err:#}"),
        }
        let sources = Sources { bundled: bundled::models(), discovered };
        let models = assemble(&sources, &config);
        Ok(Self {
            models: RwLock::new(models.into()),
            store: Some(Store {
                agent_dir: agent_dir.to_owned(),
                config: RwLock::new(config),
                config_error: RwLock::new(config_error),
                dotenv: DotEnv::load(agent_dir),
                sources: Mutex::new(sources),
                refreshing: AtomicBool::new(false),
                creds: RwLock::new(None),
            }),
        })
    }

    /// A fixed catalog of `models`: no files, no refresh (tests, embedders).
    pub fn from_models(models: Vec<Model>) -> Self {
        Self { models: RwLock::new(models.into()), store: None }
    }

    /// The credentials refreshes list catalog providers' models with (a
    /// signed-in provider's own model list); set before the first refresh.
    pub fn set_credentials(&self, creds: Arc<dyn CredentialSource>) {
        if let Some(store) = &self.store {
            *store.creds.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(creds);
        }
    }

    /// A snapshot of every model.
    pub fn all(&self) -> Arc<[Model]> {
        self.models.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// The models `creds` has a credential for (keyless local servers
    /// included). Presence only: no refresh, no network.
    pub fn available(&self, creds: &dyn CredentialSource) -> Vec<Model> {
        let mut known: HashMap<&str, bool> = HashMap::new();
        let models = self.all();
        models
            .iter()
            .filter(|model| *known.entry(model.provider.as_ref()).or_insert_with(|| creds.has_credential(&model.provider)))
            .cloned()
            .collect()
    }

    /// `"provider/id"`, or an `"id"` that only one provider has. OpenRouter
    /// ids contain `/`, so `"openrouter/anthropic/claude-sonnet-4.5"` and the
    /// bare `"anthropic/claude-sonnet-4.5"` both work.
    pub fn find(&self, selector: &str) -> Option<Model> {
        let selector = selector.trim();
        let models = self.all();
        if let Some((provider, id)) = selector.split_once('/')
            && let Some(model) = models.iter().find(|model| model.provider.as_ref() == provider && model.id.as_ref() == id)
        {
            return Some(model.clone());
        }
        let mut matches = models.iter().filter(|model| model.id.as_ref() == selector);
        match (matches.next(), matches.next()) {
            (Some(model), None) => Some(model.clone()),
            _ => None,
        }
    }

    /// Why `models.yml` was ignored, if it was.
    pub fn config_error(&self) -> Option<String> {
        self.store.as_ref()?.config_error.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// Read `models.yml` again and refresh now, on the calling thread: local
    /// servers are probed and providers added to the file appear. Blocking
    /// (network); for settings actions such as Rescan or Add endpoint.
    pub fn rescan(&self) {
        let Some(store) = &self.store else { return };
        let (config, config_error) = ModelsConfig::load(&store.agent_dir);
        if let Some(err) = &config_error {
            log::warn!("models.yml ignored: {err}");
        }
        *store.config.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = config;
        *store.config_error.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = config_error;
        self.refresh_now();
    }

    /// Probe local servers and signed-in providers' model lists on a
    /// background thread; the model list is swapped when it finishes. A
    /// refresh already running is not doubled.
    pub fn refresh_in_background(self: &Arc<Self>) {
        let Some(store) = &self.store else { return };
        if store.refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        let catalog = Arc::clone(self);
        let spawned = std::thread::Builder::new().name("dove-catalog-refresh".into()).spawn(move || {
            catalog.refresh_now();
            if let Some(store) = &catalog.store {
                store.refreshing.store(false, Ordering::Release);
            }
        });
        if let Err(err) = spawned {
            log::warn!("starting the model catalog refresh: {err}");
            store.refreshing.store(false, Ordering::Release);
        }
    }

    /// One refresh pass, on the calling thread.
    fn refresh_now(&self) {
        let Some(store) = &self.store else { return };
        let cache = ModelCache::open(&store.agent_dir.join("models.db"))
            .map_err(|err| log::warn!("models.db unavailable: {err:#}"))
            .ok();
        let now = now_ms();
        let env = |name: &str| store.dotenv.var(name);
        let config = store.config.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        let mut servers = discovery::servers(&config, &env);
        let creds = store.creds.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        if let Some(creds) = creds {
            servers.extend(discovery::catalog_servers(&config, &env, &*creds));
        }
        let probes = std::thread::scope(|scope| {
            let probes: Vec<_> = servers
                .iter()
                .map(|server| (server, scope.spawn(|| discovery::discover(server, &env))))
                .collect();
            probes
                .into_iter()
                .map(|(server, handle)| (server, handle.join().unwrap_or_else(|_| Err(anyhow::anyhow!("panicked")))))
                .collect::<Vec<_>>()
        });
        let mut sources = store.sources.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for (server, result) in probes {
            match result {
                Ok(models) => {
                    if let Some(cache) = &cache
                        && let Err(err) = cache.store_discovered(&server.provider, &models, now)
                    {
                        log::warn!("caching {} models: {err:#}", server.provider);
                    }
                    sources.discovered.insert(server.provider.clone(), models);
                }
                // Not running is the usual case; the last snapshot stays.
                Err(err) => log::debug!("{} discovery: {err:#}", server.provider),
            }
        }
        let models = assemble(&sources, &config);
        drop(sources);
        *self.models.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = models.into();
    }
}

/// The bundled models, every catalog provider's bundled ones, discoveries
/// in place of a provider's rows, then `models.yml`.
fn assemble(sources: &Sources, config: &ModelsConfig) -> Vec<Model> {
    let mut models = sources.bundled.clone();
    models.extend(spec::providers().providers.iter().flat_map(spec::ProviderSpec::chat_models));
    for (provider, discovered) in &sources.discovered {
        models.retain(|model| model.provider.as_ref() != provider);
        models.extend(discovered.iter().cloned());
    }
    config.apply(&mut models);
    models
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// Chat Completions flags by host, the defaults the catalog's compat rules resolve
/// for the endpoints dove ships; `models.yml` `compat` overrides them.
pub(crate) fn default_compat(provider: &str, api: Api, base_url: &str) -> Compat {
    let official = base_url.contains("api.openai.com") || base_url.contains("chatgpt.com");
    match api {
        Api::OpenAiChat => {
            let openrouter = base_url.contains("openrouter.ai");
            Compat {
                max_tokens_field: if official || openrouter {
                    MaxTokensField::MaxCompletionTokens
                } else {
                    MaxTokensField::MaxTokens
                },
                developer_role: official,
                reasoning_effort: true,
                usage_in_streaming: true,
                strict_tools: official,
                mistral_tool_ids: provider == "mistral" || base_url.contains("mistral.ai"),
                reasoning_format: if openrouter {
                    ReasoningFormat::OpenRouter
                } else if provider == "zai" || base_url.contains("z.ai") {
                    ReasoningFormat::Zai
                } else {
                    ReasoningFormat::OpenAi
                },
            }
        }
        _ => Compat {
            max_tokens_field: MaxTokensField::MaxCompletionTokens,
            developer_role: official,
            reasoning_effort: true,
            usage_in_streaming: true,
            strict_tools: true,
            mistral_tool_ids: false,
            reasoning_format: ReasoningFormat::OpenAi,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AuthKind, ErrorClass, Pricing, ResolvedAuth};

    fn model(provider: &str, id: &str) -> Model {
        Model {
            provider: provider.into(),
            id: id.into(),
            name: id.into(),
            api: Api::OpenAiChat,
            base_url: "http://127.0.0.1:1/v1".into(),
            context_window: 1_000,
            max_tokens: 100,
            images: false,
            thinking: None,
            pricing: Pricing::default(),
            compat: Compat::default(),
            headers: Vec::new(),
        }
    }

    struct Only(&'static [&'static str]);

    impl CredentialSource for Only {
        fn resolve(&self, provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
            Ok(self.0.contains(&provider).then(|| ResolvedAuth { kind: AuthKind::ApiKey, token: "k".into(), ..Default::default() }))
        }

        fn report_failure(&self, _: i64, _: ErrorClass) {}
    }

    #[test]
    fn find_and_available() {
        let catalog = Catalog::from_models(vec![
            model("openai", "gpt-x"),
            model("openai-codex", "gpt-x"),
            model("anthropic", "claude-y"),
            model("openrouter", "anthropic/claude-z"),
        ]);
        assert_eq!(catalog.find("openai-codex/gpt-x").unwrap().provider.as_ref(), "openai-codex");
        assert!(catalog.find("gpt-x").is_none(), "ambiguous bare id");
        assert_eq!(catalog.find("claude-y").unwrap().provider.as_ref(), "anthropic");
        assert_eq!(catalog.find("anthropic/claude-z").unwrap().provider.as_ref(), "openrouter");
        assert_eq!(catalog.find("openrouter/anthropic/claude-z").unwrap().id.as_ref(), "anthropic/claude-z");
        assert!(catalog.find("nope").is_none());

        let available = catalog.available(&Only(&["anthropic", "openrouter"]));
        assert_eq!(available.iter().map(|model| model.id.as_ref()).collect::<Vec<_>>(), vec!["claude-y", "anthropic/claude-z"]);
        assert!(catalog.config_error().is_none());
    }

    #[test]
    fn load_merges_bundled_cache_and_models_yml() {
        let dir = std::env::temp_dir().join(format!("dove-llm-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ModelCache::open(&dir.join("models.db"))
            .unwrap()
            .store_discovered("ollama", &[model("ollama", "llama3")], now_ms())
            .unwrap();
        std::fs::write(
            dir.join("models.yml"),
            "providers:\n  anthropic:\n    modelOverrides:\n      claude-opus-5-5: { name: Opus Renamed }\n",
        )
        .unwrap();
        let catalog = Catalog::load(&dir).unwrap();
        assert_eq!(catalog.find("anthropic/claude-opus-5-5").unwrap().context_window, 1_000_000);
        assert_eq!(catalog.find("anthropic/claude-opus-5-5").unwrap().name.as_ref(), "Opus Renamed");
        assert!(catalog.find("ollama/llama3").is_some());
        assert!(catalog.find("openai-codex/gpt-6.1-sol").is_some());
        assert!(catalog.config_error().is_none());

        std::fs::write(dir.join("models.yml"), "providers: [oops]").unwrap();
        let catalog = Catalog::load(&dir).unwrap();
        assert!(catalog.config_error().is_some());
        assert!(catalog.find("anthropic/claude-opus-5-5").is_some(), "built-ins survive a bad models.yml");
        drop(catalog);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A refresh probes the configured server, swaps the list and caches
    /// what it found.
    #[test]
    fn refresh_discovers_and_caches_local_models() {
        let base = discovery::tests::serve(vec![(
            "GET /v1/models",
            r#"{"data":[{"id":"box-model","context_length":64000,"max_output_tokens":4096}]}"#.into(),
        )]);
        let dir = std::env::temp_dir().join(format!("dove-llm-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Static ollama and lm-studio entries turn the implicit probes off.
        std::fs::write(
            dir.join("models.yml"),
            format!(
                "providers:\n  ollama:\n    baseUrl: http://127.0.0.1:9/v1\n    api: openai-responses\n    models: [{{ id: fixed }}]\n  \
                 lm-studio:\n    baseUrl: http://127.0.0.1:9/v1\n    api: openai-completions\n    models: [{{ id: fixed }}]\n  \
                 box:\n    baseUrl: {base}\n    api: openai-completions\n    discovery: {{ type: openai-models-list }}\n"
            ),
        )
        .unwrap();
        let catalog = Arc::new(Catalog::load(&dir).unwrap());
        assert!(catalog.find("box/box-model").is_none());
        catalog.refresh_now();
        let found = catalog.find("box/box-model").expect("discovered");
        assert_eq!((found.context_window, found.max_tokens, found.api), (64_000, 4_096, Api::OpenAiChat));
        assert_eq!(found.base_url.as_ref(), format!("{base}/v1"));
        assert!(catalog.find("ollama/fixed").is_some());
        drop(catalog);
        assert!(Catalog::load(&dir).unwrap().find("box/box-model").is_some(), "cached for the next start");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
