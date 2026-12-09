//! Amazon Bedrock Mantle (`bedrock-mantle`): OpenAI's Responses API on
//! `https://bedrock-mantle.<region>.api.aws/openai/v1`, authenticated by a
//! Bedrock API key (bearer) or, without one, SigV4 (service
//! `bedrock-mantle`) with the AWS credential chain. The `openai-responses`
//! wire calls [`prepare`] on every request; other providers pass through.

use super::bedrock::CredentialSource;
use crate::{
    auth::hooks::aws::{self, SignRequest},
    types::{AuthKind, Model, ResolvedAuth},
};

pub const PROVIDER: &str = "bedrock-mantle";

/// The URL and headers to send: `{region}` filled in, and the request
/// signed when the credential is no bearer token.
pub(super) fn prepare(
    model: &Model,
    auth: &ResolvedAuth,
    url: &str,
    headers: Vec<(String, String)>,
    body: &[u8],
) -> Result<(String, Vec<(String, String)>), String> {
    if &*model.provider != PROVIDER {
        return Ok((url.to_owned(), headers));
    }
    prepare_with(auth, url, headers, body, &aws::process_env, aws::resolve_credentials, super::now_ms())
}

fn prepare_with(
    auth: &ResolvedAuth,
    url: &str,
    mut headers: Vec<(String, String)>,
    body: &[u8],
    env: &dyn Fn(&str) -> Option<String>,
    credentials: CredentialSource,
    now_ms: i64,
) -> Result<(String, Vec<(String, String)>), String> {
    let region = aws::resolve_region(env, None, None);
    let url = url.replace("{region}", &region);
    if auth.kind != AuthKind::None && !auth.token.is_empty() {
        return Ok((url, headers));
    }
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
    if let Some(token) = env("AWS_BEARER_TOKEN_BEDROCK") {
        headers.push(("authorization".into(), format!("Bearer {token}")));
        return Ok((url, headers));
    }
    let (host, path, query) = aws::split_url(&url).map_err(|error| format!("{error:#}"))?;
    // The region the host names wins (the credential's own base URL).
    let region = host
        .strip_prefix("bedrock-mantle.")
        .and_then(|rest| rest.split('.').next())
        .filter(|region| !region.is_empty())
        .map_or(region, str::to_owned);
    let credentials = credentials(None, &region).map_err(|error| format!("HTTP 401: {error:#}"))?;
    let content_type = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map_or_else(|| "application/json".to_owned(), |(_, value)| value.clone());
    let signed = aws::sign(&SignRequest {
        method: "POST",
        host: &host,
        path: &path,
        query: &query,
        headers: &[("content-type".into(), content_type)],
        body,
        region: &region,
        service: "bedrock-mantle",
        credentials: &credentials,
        now_ms,
    });
    for (name, value) in signed.into_iter().filter(|(name, _)| name != "host") {
        headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
        headers.push((name, value));
    }
    Ok((url, headers))
}

#[cfg(test)]
mod tests {
    use super::{
        super::{openai_responses::ResponsesProvider, test_support::*},
        *,
    };
    use crate::{
        auth::hooks::aws::AwsCredentials,
        types::{Api, Context, StopReason, StreamOptions},
    };

    fn credentials(_: Option<&str>, _: &str) -> anyhow::Result<AwsCredentials> {
        Ok(AwsCredentials {
            access_key_id: "AKIDMANTLE".into(),
            secret_access_key: "secret".into(),
            session_token: None,
            expires_at_ms: None,
        })
    }

    #[test]
    fn region_bearer_and_sigv4() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
        };
        let headers = vec![("content-type".to_owned(), "application/json".to_owned()), ("authorization".to_owned(), "Bearer ".to_owned())];
        let base = "https://bedrock-mantle.{region}.api.aws/openai/v1/responses";
        let key = ResolvedAuth { kind: AuthKind::ApiKey, token: "bedrock-key".into(), ..Default::default() };
        let (url, _) = prepare_with(&key, base, headers.clone(), b"{}", &env(&[("AWS_REGION", "us-west-2")]), credentials, 0).unwrap();
        assert_eq!(url, "https://bedrock-mantle.us-west-2.api.aws/openai/v1/responses");

        let keyless = ResolvedAuth::default();
        let (_, sent) =
            prepare_with(&keyless, base, headers.clone(), b"{}", &env(&[("AWS_BEARER_TOKEN_BEDROCK", "env-key")]), credentials, 0).unwrap();
        assert_eq!(sent.iter().filter(|(name, _)| name == "authorization").count(), 1);
        assert!(sent.contains(&("authorization".into(), "Bearer env-key".into())));

        let signed_url = "https://bedrock-mantle.eu-north-1.api.aws/openai/v1/responses";
        let (_, sent) =
            prepare_with(&keyless, signed_url, headers, b"{}", &env(&[("AWS_REGION", "us-east-1")]), credentials, 1_794_564_000_000)
                .unwrap();
        let authorization = &sent.iter().find(|(name, _)| name == "authorization").unwrap().1;
        assert!(
            authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIDMANTLE/20261113/eu-north-1/bedrock-mantle/aws4_request"),
            "{authorization}"
        );
        assert!(sent.iter().any(|(name, value)| name == "x-amz-date" && value == "20261113T100000Z"));
    }

    #[test]
    fn responses_wire_sends_mantle_requests_with_the_bearer_key() {
        let sse_body = concat!(
            "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[]}}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"m1\",\"output_index\":0,\"content_index\":0,\"delta\":\"hi\"}\n\n",
            "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"m1\",\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"hi\"}]}}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n",
        );
        let (base, requests) = serve(vec![sse(sse_body)]);
        let model = model(Api::OpenAiResponses, PROVIDER, "openai.gpt-5.6-terra", &format!("{base}/openai/v1"));
        let auth = ResolvedAuth { kind: AuthKind::ApiKey, token: "bedrock-key".into(), ..Default::default() };
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![] };
        let (events, message) = collect(&ResponsesProvider::openai(), &model, &ctx, &StreamOptions::default(), &auth);
        assert_eq!(message.stop_reason, StopReason::Stop, "{:?}", message.error_message);
        assert_eq!(text_of(&events), "hi");
        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/openai/v1/responses");
        assert_eq!(request.header("authorization"), Some("Bearer bedrock-key"));
        assert_eq!(request.body["model"], "openai.gpt-5.6-terra");
    }
}
