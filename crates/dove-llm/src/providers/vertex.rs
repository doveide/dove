//! Google Vertex AI (`google-vertex`): Gemini's `streamGenerateContent` on
//! Vertex hosts, `v1beta1` (long decodes resume with `continuationToken`).
//!
//! With an API key (`GOOGLE_CLOUD_API_KEY`) the request goes to
//! `https://<host>/v1beta1/publishers/google/models/<id>:…` with
//! `x-goog-api-key`; an ambient (not explicit) region that answers 404
//! falls back to the global host. With Application Default Credentials it
//! goes to `…/v1beta1/projects/<project>/locations/<location>/publishers/…`
//! with a bearer token from [`google_vertex_adc::access_token`]. The env
//! hook puts the host, project and location in the credential's
//! `base_url`. Safety filters are off.

use serde_json::{Value, json};

use super::{
    Ending, Provider, Turn,
    gemini::{self, Envelope},
};
use crate::{
    auth::hooks::google_vertex_adc::{self, API_VERSION, endpoint_host},
    http::{self, Failure},
    types::{Api, AuthKind, Context, Model, ResolvedAuth, StopReason, StreamEvent, StreamOptions},
};

const GLOBAL_HOST: &str = "aiplatform.googleapis.com";
const MAX_EMPTY_RETRIES: u32 = 2;
const EMPTY_RETRY_BASE_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

pub struct VertexProvider;

impl Provider for VertexProvider {
    fn api(&self) -> Api {
        Api::GoogleVertex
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
            let target = Target::resolve(model, auth, &env).map_err(Ending::Error)?;
            let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
            match &target.credential {
                Credential::Key(key) => headers.push(("x-goog-api-key".to_owned(), key.clone())),
                Credential::Bearer(token) => headers.push(("authorization".to_owned(), format!("Bearer {token}"))),
                Credential::Adc => {
                    let token = google_vertex_adc::access_token().map_err(|error| Ending::Error(format!("HTTP 401: {error:#}")))?;
                    headers.push(("authorization".to_owned(), format!("Bearer {token}")));
                }
            }
            let headers = super::merge_headers(model, headers);
            let body = request_body(model, ctx, opts);
            let bytes = serde_json::to_vec(&body).unwrap_or_default();
            let mut url = target.url(&model.id);
            let mut fallback = target.global_fallback;
            let mut empty_retries = 0;
            loop {
                let response = match http::post(&url, &headers, &bytes, &opts.abort) {
                    Ok(response) => response,
                    Err(Failure::Http { status: 404, .. }) if fallback => {
                        fallback = false;
                        url = target.global_url(&model.id);
                        continue;
                    }
                    Err(failure) => return Err(failure.into()),
                };
                let resume = |token: &str| {
                    let mut resumed = body.clone();
                    resumed["continuationToken"] = json!(token);
                    let resumed = serde_json::to_vec(&resumed).unwrap_or_default();
                    http::post(&url, &headers, &resumed, &opts.abort).map(|response| response.into_reader())
                };
                let stop = gemini::read_segments(turn, response.into_reader(), Envelope::Bare, resume)?;
                if stop == StopReason::Stop && !gemini::has_meaningful_content(turn) && empty_retries < MAX_EMPTY_RETRIES {
                    empty_retries += 1;
                    turn.msg.content.clear();
                    turn.msg.usage = Default::default();
                    if !http::sleep_abortable(EMPTY_RETRY_BASE_DELAY * 2u32.pow(empty_retries - 1), &opts.abort) {
                        return Err(Ending::Aborted);
                    }
                    continue;
                }
                return Ok(stop);
            }
        });
    }
}

/// The Gemini body plus Vertex's safety settings, all off.
fn request_body(model: &Model, ctx: &Context, opts: &StreamOptions) -> Value {
    let mut body = gemini::build_body(model, ctx, opts);
    body["safetySettings"] = json!([
        { "category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_DANGEROUS_CONTENT", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_SEXUALLY_EXPLICIT", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_HARASSMENT", "threshold": "OFF" },
    ]);
    body
}

enum Credential {
    Key(String),
    Bearer(String),
    /// Keyless: Application Default Credentials.
    Adc,
}

/// Where a request goes and how it authenticates.
struct Target {
    /// `…/v1beta1` (key) or `…/v1beta1/projects/<p>/locations/<l>` (ADC).
    base: String,
    credential: Credential,
    /// An ambient region's 404 retries on the global host (keys only).
    global_fallback: bool,
}

impl Target {
    fn resolve(model: &Model, auth: &ResolvedAuth, env: &dyn Fn(&str) -> Option<String>) -> Result<Self, String> {
        // The credential's base (the env hook's), else the model's when
        // concrete (a proxy or a test server), else the environment's.
        let configured = model.base_url.trim().trim_end_matches('/');
        let concrete = (!configured.is_empty() && !configured.contains('{')).then(|| configured.to_owned());
        let credential = match auth.kind {
            AuthKind::ApiKey if !auth.token.is_empty() => Credential::Key(auth.token.clone()),
            AuthKind::OAuth if !auth.token.is_empty() => Credential::Bearer(auth.token.clone()),
            _ => Credential::Adc,
        };
        let base = match (&credential, concrete) {
            (_, Some(base)) if base.contains("/projects/") || matches!(credential, Credential::Key(_)) => base,
            (Credential::Key(_), None) => {
                let location = google_vertex_adc::location(env).unwrap_or_else(|| "global".to_owned());
                format!("https://{}/{API_VERSION}", endpoint_host(&location))
            }
            (_, concrete) => {
                let project = auth
                    .project_id
                    .clone()
                    .or_else(|| google_vertex_adc::project(env))
                    .ok_or("Vertex AI requires a project ID. Set GOOGLE_CLOUD_PROJECT/GCP_PROJECT/GCLOUD_PROJECT.")?;
                let location = google_vertex_adc::location(env)
                    .ok_or("Vertex AI requires a location. Set GOOGLE_VERTEX_LOCATION/GOOGLE_CLOUD_LOCATION/VERTEX_LOCATION.")?;
                let origin = concrete.unwrap_or_else(|| format!("https://{}/{API_VERSION}", endpoint_host(&location)));
                format!("{origin}/projects/{project}/locations/{location}")
            }
        };
        let host = base.split_once("://").map_or(base.as_str(), |(_, rest)| rest).split('/').next().unwrap_or_default();
        let global_fallback = matches!(credential, Credential::Key(_)) && host != GLOBAL_HOST && host.ends_with(".googleapis.com");
        Ok(Self { base, credential, global_fallback })
    }

    fn url(&self, model_id: &str) -> String {
        format!("{}/publishers/google/models/{model_id}:streamGenerateContent?alt=sse", self.base.trim_end_matches('/'))
    }

    fn global_url(&self, model_id: &str) -> String {
        format!("https://{GLOBAL_HOST}/{API_VERSION}/publishers/google/models/{model_id}:streamGenerateContent?alt=sse")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::test_support::*, *};
    use crate::types::{Content, Effort, ThinkingMode, ThinkingSpec, ToolSpec};

    fn vertex(base: &str) -> Model {
        let mut model = model(Api::GoogleVertex, "google-vertex", "gemini-3.1-pro-preview", base);
        model.thinking = Some(ThinkingSpec { mode: ThinkingMode::GoogleLevel, efforts: vec![Effort::Low, Effort::High], budgets: None });
        model
    }

    const STREAM: &str = concat!(
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Let me check.\"}]}}]}\r\n\r\n",
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"read\",\"args\":{\"path\":\"a\"}},\"thoughtSignature\":\"c2ln\"}]},\"finishReason\":\"STOP\"}],",
        "\"usageMetadata\":{\"promptTokenCount\":50,\"candidatesTokenCount\":7,\"totalTokenCount\":57}}\r\n\r\n",
    );

    #[test]
    fn adc_credentials_stream_text_and_tool_calls_on_the_project_path() {
        let (base, requests) = serve(vec![sse(STREAM)]);
        // What the env hook resolves for ADC: keyless, the project/location base.
        let auth = ResolvedAuth {
            kind: AuthKind::OAuth,
            token: "ya29.adc".into(),
            project_id: Some("proj".into()),
            base_url: Some(format!("{base}/v1beta1/projects/proj/locations/us-central1")),
            ..Default::default()
        };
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
        let (events, message) =
            collect(&VertexProvider, &vertex("https://{location}-aiplatform.googleapis.com"), &ctx, &StreamOptions::default(), &auth);
        assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
        assert_eq!(text_of(&events), "Let me check.");
        let Content::ToolCall { name, arguments, .. } = &message.content[1] else { panic!() };
        assert_eq!((name.as_str(), arguments), ("read", &json!({ "path": "a" })));
        assert_eq!((message.usage.input, message.usage.output), (50, 7));
        let request = requests.recv().unwrap();
        assert_eq!(
            request.path,
            "/v1beta1/projects/proj/locations/us-central1/publishers/google/models/gemini-3.1-pro-preview:streamGenerateContent?alt=sse"
        );
        assert_eq!(request.header("authorization"), Some("Bearer ya29.adc"));
        assert_eq!(request.body["safetySettings"][0], json!({ "category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "OFF" }));
        assert!(request.body["contents"].is_array());
    }

    #[test]
    fn api_key_publisher_path_continuations_and_errors() {
        let first = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"one \"}]},\"finishReason\":\"CONTINUATION\",\"continuationToken\":\"ct\"}],\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":2}}\n\n";
        let second = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"two\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":1}}\n\n";
        let (base, requests) = serve(vec![sse(first), sse(second)]);
        let auth = ResolvedAuth {
            kind: AuthKind::ApiKey,
            token: "AIza-key".into(),
            base_url: Some(format!("{base}/v1beta1")),
            ..Default::default()
        };
        let ctx = Context { system: vec![], messages: vec![user("long")], tools: vec![] };
        let (events, message) = collect(&VertexProvider, &vertex(""), &ctx, &StreamOptions::default(), &auth);
        assert_eq!(message.stop_reason, StopReason::Stop, "{:?}", message.error_message);
        assert_eq!(text_of(&events), "one two");
        assert_eq!((message.usage.input, message.usage.output), (22, 3));
        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/v1beta1/publishers/google/models/gemini-3.1-pro-preview:streamGenerateContent?alt=sse");
        assert_eq!(request.header("x-goog-api-key"), Some("AIza-key"));
        assert_eq!(requests.recv().unwrap().body["continuationToken"], "ct");

        let (base, _r) =
            serve(vec![(403, "application/json", br#"{"error":{"code":403,"message":"denied","status":"PERMISSION_DENIED"}}"#.to_vec())]);
        let auth = ResolvedAuth { kind: AuthKind::ApiKey, token: "k".into(), base_url: Some(base), ..Default::default() };
        let (_, message) = collect(&VertexProvider, &vertex(""), &ctx, &StreamOptions::default(), &auth);
        assert_eq!(crate::classify_error(None, message.error_message.as_deref().unwrap()), crate::ErrorClass::Auth);
    }

    #[test]
    fn targets_from_the_environment() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
        };
        let key = ResolvedAuth { kind: AuthKind::ApiKey, token: "k".into(), ..Default::default() };
        let target = Target::resolve(
            &vertex("https://{location}-aiplatform.googleapis.com"),
            &key,
            &env(&[("GOOGLE_CLOUD_LOCATION", "europe-west4")]),
        )
        .unwrap();
        assert_eq!(
            target.url("m"),
            "https://europe-west4-aiplatform.googleapis.com/v1beta1/publishers/google/models/m:streamGenerateContent?alt=sse"
        );
        assert!(target.global_fallback);
        let adc = ResolvedAuth::default();
        let error = Target::resolve(&vertex(""), &adc, &env(&[("GOOGLE_CLOUD_LOCATION", "us")])).err().unwrap();
        assert!(error.contains("project ID"), "{error}");
        let target = Target::resolve(&vertex(""), &adc, &env(&[("GCLOUD_PROJECT", "p"), ("VERTEX_LOCATION", "us")])).unwrap();
        assert_eq!(target.base, "https://aiplatform.us.rep.googleapis.com/v1beta1/projects/p/locations/us");
        assert!(matches!(target.credential, Credential::Adc));
    }
}
