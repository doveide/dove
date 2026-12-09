//! Azure OpenAI Responses (`azure-openai-responses`): the Responses body
//! (stateless, encrypted reasoning replayed) posted to
//! `<base>/responses?api-version=<v>` with the key in `api-key`, as the
//! `AzureOpenAI` SDK client sends it. The body's `model` is the deployment.
//!
//! - Base URL: `AZURE_OPENAI_BASE_URL`, else
//!   `https://<AZURE_OPENAI_RESOURCE_NAME>.openai.azure.com/openai/v1`,
//!   else the model's (or the credential's) base URL.
//! - `api-version`: `AZURE_OPENAI_API_VERSION`, else `v1`.
//! - Deployment: `AZURE_OPENAI_DEPLOYMENT_NAME_MAP` (`model=deployment,…`),
//!   else the model id.

use serde_json::json;

use super::{
    Ending, Provider, Turn, merge_headers,
    openai_responses::{build_openai_body, is_effort_rejection, lower_effort, lowest_effort, read_stream},
    resolve_effort,
};
use crate::{
    http::{self, Failure},
    types::{Api, Context, Model, ResolvedAuth, StreamEvent, StreamOptions},
};

const DEFAULT_API_VERSION: &str = "v1";

pub struct AzureResponsesProvider;

impl Provider for AzureResponsesProvider {
    fn api(&self) -> Api {
        Api::AzureOpenAiResponses
    }

    fn stream(
        &self,
        model: &Model,
        ctx: &Context,
        opts: &StreamOptions,
        auth: &ResolvedAuth,
        sink: &mut dyn FnMut(StreamEvent) -> std::ops::ControlFlow<()>,
    ) {
        let Some((model, auth)) = super::shape(model, auth, opts, sink) else { return };
        let (model, auth) = (&*model, &*auth);
        Turn::run(model, opts, sink, |turn| {
            let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
            let config = Config::resolve(model, auth, &env).map_err(Ending::Error)?;
            let mut effort = resolve_effort(model, opts.effort).or_else(|| lowest_effort(model));
            let mut strict = model.compat.strict_tools;
            loop {
                let mut body = build_openai_body(model, ctx, opts, effort, strict);
                body["model"] = json!(config.deployment);
                let bytes = serde_json::to_vec(&body).unwrap_or_default();
                match http::post(&config.url, &config.headers, &bytes, &opts.abort) {
                    Ok(response) => return read_stream(turn, response.into_reader()),
                    Err(Failure::Http { status: 400 | 422, body, .. }) if effort.is_some() && is_effort_rejection(&body) => {
                        effort = effort.and_then(|current| lower_effort(model, current));
                    }
                    Err(Failure::Http { status: 400, body, .. }) if strict && body.to_lowercase().contains("strict") => strict = false,
                    Err(failure) => return Err(failure.into()),
                }
            }
        });
    }
}

struct Config {
    url: String,
    headers: Vec<(String, String)>,
    deployment: String,
}

impl Config {
    fn resolve(model: &Model, auth: &ResolvedAuth, env: &dyn Fn(&str) -> Option<String>) -> Result<Self, String> {
        let key = Some(auth.token.clone())
            .filter(|token| !token.is_empty())
            .or_else(|| env("AZURE_OPENAI_API_KEY"))
            .ok_or("HTTP 401: Azure OpenAI API key is required. Set AZURE_OPENAI_API_KEY or sign in with a key.")?;
        let configured = model.base_url.trim();
        let base = env("AZURE_OPENAI_BASE_URL")
            .map(|base| base.trim().to_owned())
            .or_else(|| env("AZURE_OPENAI_RESOURCE_NAME").map(|name| format!("https://{name}.openai.azure.com/openai/v1")))
            .or_else(|| (!configured.is_empty()).then(|| configured.to_owned()))
            .ok_or("Azure OpenAI base URL is required. Set AZURE_OPENAI_BASE_URL or AZURE_OPENAI_RESOURCE_NAME.")?;
        let version = env("AZURE_OPENAI_API_VERSION").unwrap_or_else(|| DEFAULT_API_VERSION.to_owned());
        let url = format!(
            "{}/responses?api-version={}",
            base.trim_end_matches('/'),
            crate::auth::oauth::form_encode([("", version.as_str())]).trim_start_matches('=')
        );
        let deployment = env("AZURE_OPENAI_DEPLOYMENT_NAME_MAP")
            .and_then(|map| {
                map.split(',').find_map(|entry| {
                    let (id, deployment) = entry.trim().split_once('=')?;
                    (id.trim() == &*model.id && !deployment.trim().is_empty()).then(|| deployment.trim().to_owned())
                })
            })
            .unwrap_or_else(|| model.id.to_string());
        // Model headers may replace the key header (the SDK's precedence).
        let headers = merge_headers(
            model,
            vec![
                ("content-type".to_owned(), "application/json".to_owned()),
                ("accept".to_owned(), "text/event-stream".to_owned()),
                ("api-key".to_owned(), key),
            ],
        );
        Ok(Self { url, headers, deployment })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::test_support::*, *};
    use crate::types::{AuthKind, Content, Effort, StopReason, ThinkingMode, ThinkingSpec, ToolSpec};

    const STREAM: &str = concat!(
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_A\",\"name\":\"read\",\"arguments\":\"\"}}\n\n",
        "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":0,\"delta\":\"{\\\"path\\\":\\\"a\\\"}\"}\n\n",
        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_A\",\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a\\\"}\"}}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":4}}}\n\n",
    );

    #[test]
    fn api_key_header_api_version_deployment_and_tool_call() {
        let (base, requests) = serve(vec![sse(STREAM)]);
        let mut model = model(Api::AzureOpenAiResponses, "azure", "gpt-5.5", &format!("{base}/openai/v1"));
        model.thinking = Some(ThinkingSpec { mode: ThinkingMode::Effort, efforts: vec![Effort::Low, Effort::High], budgets: None });
        let auth = ResolvedAuth { kind: AuthKind::ApiKey, token: "azure-key".into(), ..Default::default() };
        let ctx = Context {
            system: vec!["sys".into()],
            messages: vec![user("read a")],
            tools: vec![ToolSpec {
                name: "read".into(),
                description: "Read".into(),
                parameters: json!({ "type": "object" }),
                strict: false,
            }],
        };
        let opts = StreamOptions { effort: Some(Effort::High), ..Default::default() };
        let (_, message) = collect(&AzureResponsesProvider, &model, &ctx, &opts, &auth);
        assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
        let Content::ToolCall { name, arguments, .. } = &message.content[0] else { panic!("{:?}", message.content) };
        assert_eq!((name.as_str(), arguments), ("read", &json!({ "path": "a" })));
        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/openai/v1/responses?api-version=v1");
        assert_eq!(request.header("api-key"), Some("azure-key"));
        assert!(request.header("authorization").is_none());
        assert_eq!(request.body["model"], "gpt-5.5");
        assert_eq!(request.body["store"], false);
        assert_eq!(request.body["reasoning"]["effort"], "high");
    }

    #[test]
    fn configuration_from_the_environment() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
        };
        let model = model(Api::AzureOpenAiResponses, "azure", "gpt-5.5", "");
        let key = ResolvedAuth { kind: AuthKind::ApiKey, token: "k".into(), ..Default::default() };
        let config = Config::resolve(
            &model,
            &key,
            &env(&[
                ("AZURE_OPENAI_RESOURCE_NAME", "contoso"),
                ("AZURE_OPENAI_API_VERSION", "2025-04-01-preview"),
                ("AZURE_OPENAI_DEPLOYMENT_NAME_MAP", "gpt-4o=prod-4o, gpt-5.5=prod-55"),
            ]),
        )
        .unwrap();
        assert_eq!(config.url, "https://contoso.openai.azure.com/openai/v1/responses?api-version=2025-04-01-preview");
        assert_eq!(config.deployment, "prod-55");
        let error = Config::resolve(&model, &key, &env(&[])).err().unwrap();
        assert!(error.contains("base URL"), "{error}");
        let error = Config::resolve(&model, &ResolvedAuth::default(), &env(&[("AZURE_OPENAI_BASE_URL", "https://x")])).err().unwrap();
        assert!(error.starts_with("HTTP 401"), "{error}");
        let from_env = Config::resolve(
            &model,
            &ResolvedAuth::default(),
            &env(&[("AZURE_OPENAI_BASE_URL", "https://x/openai/v1/"), ("AZURE_OPENAI_API_KEY", "ek")]),
        )
        .unwrap();
        assert_eq!(from_env.url, "https://x/openai/v1/responses?api-version=v1");
        assert!(from_env.headers.contains(&("api-key".into(), "ek".into())));
    }
}
