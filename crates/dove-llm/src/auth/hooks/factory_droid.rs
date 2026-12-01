//! Factory Droid: the `factory-droid-region` after-exchange / after-refresh
//! hook of the WorkOS device login, and the account scope (API host per
//! residency, organization header) its requests carry.
//!
//! The WorkOS bearer must name a Factory organization (`external_org_id`).
//! After each exchange the hook asks Factory's `/api/cli/whoami` for the
//! organization, residency (`region`: global | eu) and inference region; a
//! bearer without an organization is re-scoped once to the account's WorkOS
//! organization through a refresh grant with `organization_id`.
//!
//! Stored in `extra` beside the login's fields: `activeOrganizationId`
//! (the WorkOS selection), `region`, `inferenceRegion`.

use std::time::Duration;

use anyhow::bail;

use crate::{
    auth::{
        common::{self, AuthValue, CredentialExpiry, CredentialField, CredentialMap, HookSet, OAuthRequest, RequestRefresh},
        oauth::{OAuthCredentials, Phase},
        refresh::{self, Client},
    },
    catalog::spec::ProviderSpec,
    types::{AuthKind, Json, ResolvedAuth},
};

pub const PROVIDER: &str = "factory-droid";
pub const CLIENT_ID: &str = "client_01HNM792M5G5G1A2THWPXKFMXB";
const WORKOS_TOKEN_URL: &str = "https://api.workos.com/user_management/authenticate";
/// The droid CLI version Factory sees (`FACTORY_DROID_CLIENT_VERSION`).
pub const CLIENT_VERSION: &str = "1.7.1";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

const ACTIVE_ORG: &str = "activeOrganizationId";
const REGION: &str = "region";
const INFERENCE_REGION: &str = "inferenceRegion";

/// Factory's API hosts and WorkOS's token endpoint.
#[derive(Clone, Debug)]
pub(crate) struct Endpoints {
    pub global: String,
    pub eu: String,
    pub workos_token: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            global: "https://api.factory.ai".to_owned(),
            eu: "https://api.eu.factory.ai".to_owned(),
            workos_token: WORKOS_TOKEN_URL.to_owned(),
        }
    }
}

impl Endpoints {
    /// `factoryDroidApiBaseUrl`: EU residency is served from the EU host.
    pub fn api_base(&self, region: Option<&str>) -> &str {
        if region == Some("eu") { &self.eu } else { &self.global }
    }

    /// The refresh rule of `rules/auth/factory-droid.kdl`.
    pub fn refresh_rule(&self) -> RequestRefresh {
        RequestRefresh {
            require: Vec::new(),
            token: OAuthRequest {
                url: AuthValue::literal(self.workos_token.clone()),
                headers: [("Accept".to_owned(), "application/json".to_owned())].into(),
                timeout_ms: Some(15_000),
                ..OAuthRequest::default()
            },
            credential: credential_map(),
            userinfo: None,
            after_refresh: Some("factory-droid-region".to_owned()),
            headers_hook: None,
        }
    }
}

/// The login and refresh credential map.
pub fn credential_map() -> CredentialMap {
    CredentialMap {
        expires: CredentialExpiry::Jwt { skew_ms: 0, fallback_ms: Some(86_400_000) },
        email: Some(CredentialField { path: Some("user.email".into()), claim: vec!["email".into()], literal: None }),
        account_id: Some(CredentialField { path: Some("user.id".into()), claim: vec!["sub".into()], literal: None }),
        org_id: Some(CredentialField { claim: vec!["external_org_id".into()], ..CredentialField::default() }),
        ..CredentialMap::default()
    }
}

fn extra<'a>(credentials: &'a OAuthCredentials, key: &str) -> Option<&'a str> {
    credentials.extra.get(key).and_then(Json::as_str).filter(|value| !value.is_empty())
}

fn set_extra(credentials: &mut OAuthCredentials, key: &str, value: Option<&str>) {
    // `null` (not absent) so a refresh's identity merge can't bring back a
    // value that belongs to another organization.
    credentials.extra.insert(key.to_owned(), value.map_or(Json::Null, |value| Json::String(value.to_owned())));
}

/// `resolveFactoryDroidInferenceRegion`.
fn inference_region(region: Option<&str>, inference: Option<&str>) -> &'static str {
    match inference {
        Some("global") => "global",
        Some("eu") => "eu",
        Some("us") => "us",
        _ if region == Some("eu") => "eu",
        _ => "global",
    }
}

/// Client identity headers of every Factory request (`factoryDroidClientHeaders`).
pub fn client_headers(org_id: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![
        ("User-Agent".to_owned(), format!("factory-cli/{CLIENT_VERSION}")),
        ("X-Client-Version".to_owned(), CLIENT_VERSION.to_owned()),
        ("X-Factory-Client".to_owned(), "cli".to_owned()),
        ("X-Factory-Request-Surface".to_owned(), "cli_tui".to_owned()),
    ];
    if let Some(org) = org_id.filter(|org| !org.is_empty()) {
        headers.push(("X-Factory-Org-Id".to_owned(), org.to_owned()));
    }
    headers
}

/// The API host for a stored login.
pub fn api_base(credentials: &OAuthCredentials) -> String {
    Endpoints::default().api_base(extra(credentials, REGION)).to_owned()
}

struct Whoami {
    identity: OAuthCredentials,
    accepted: bool,
    failure: Option<anyhow::Error>,
}

fn read_whoami(endpoints: &Endpoints, identity: OAuthCredentials, phase: Phase) -> anyhow::Result<Whoami> {
    let login = phase == Phase::Login;
    let unresolved = |identity: &OAuthCredentials| {
        (login && identity.org_id.is_none()).then(|| anyhow::anyhow!("Factory login did not resolve an organization"))
    };
    let mut headers = vec![
        ("Authorization".to_owned(), format!("Bearer {}", identity.access)),
        ("Accept".to_owned(), "application/json".to_owned()),
    ];
    if let Some(org) = &identity.org_id {
        headers.push(("X-Factory-Org-Id".to_owned(), org.clone()));
    }
    // droid sends it on every whoami; Factory adds newer identity fields only for it.
    headers.push(("X-Factory-Whoami-Extended".to_owned(), "true".to_owned()));
    let url = format!("{}/api/cli/whoami", endpoints.api_base(extra(&identity, REGION)));
    let response = match common::send("GET", &url, &headers, None, REQUEST_TIMEOUT) {
        Ok(response) => response,
        Err(err) if login => return Err(err.context("Factory identity check")),
        Err(_) => {
            let failure = unresolved(&identity);
            return Ok(Whoami { identity, accepted: false, failure });
        }
    };
    if !response.ok() && login {
        let text = match &response.body {
            Json::String(text) => text.clone(),
            other => other.to_string(),
        };
        let failure = anyhow::anyhow!("Factory identity check failed ({}): {text}", response.status);
        return Ok(Whoami { identity, accepted: false, failure: Some(failure) });
    }
    if response.ok()
        && let Json::Object(body) = &response.body
    {
        let org_id = body
            .get("orgId")
            .and_then(Json::as_str)
            .filter(|org| !org.is_empty())
            .map(str::to_owned)
            .or_else(|| identity.org_id.clone());
        // Another organization must not inherit the stored scope.
        let carried = match (&org_id, &identity.org_id) {
            (Some(new), Some(old)) => new == old,
            _ => true,
        };
        let carried_region = carried.then(|| extra(&identity, REGION)).flatten();
        let carried_inference = carried.then(|| extra(&identity, INFERENCE_REGION)).flatten();
        let region = match body.get("region").and_then(Json::as_str) {
            Some(region @ ("eu" | "global")) => Some(region.to_owned()),
            _ => carried_region.map(str::to_owned),
        };
        let inference = match body.get("inferenceRegion").and_then(Json::as_str) {
            Some(inference @ ("global" | "eu" | "us")) => inference.to_owned(),
            _ => inference_region(region.as_deref(), carried_inference).to_owned(),
        };
        let mut resolved = identity;
        resolved.org_id = org_id;
        set_extra(&mut resolved, REGION, region.as_deref());
        set_extra(&mut resolved, INFERENCE_REGION, Some(&inference));
        let accepted = resolved.org_id.is_some();
        let failure = if accepted { None } else { unresolved(&resolved) };
        return Ok(Whoami { identity: resolved, accepted, failure });
    }
    let failure = unresolved(&identity);
    Ok(Whoami { identity, accepted: false, failure })
}

/// The account's WorkOS organization, from `/api/cli/org`.
fn lookup_workos_org(endpoints: &Endpoints, credentials: &OAuthCredentials, region: Option<&str>) -> Option<String> {
    let headers = [
        ("Authorization".to_owned(), format!("Bearer {}", credentials.access)),
        ("Accept".to_owned(), "application/json".to_owned()),
    ];
    let url = format!("{}/api/cli/org", endpoints.api_base(region));
    let response = common::send("GET", &url, &headers, None, REQUEST_TIMEOUT).ok()?;
    if !response.ok() {
        return None;
    }
    response.body.get("workosOrgIds")?.as_array()?.first()?.as_str().filter(|org| !org.is_empty()).map(str::to_owned)
}

/// The hooks of the scoped refresh: this hook again, at the same endpoints.
struct ScopedRefreshHooks<'a> {
    endpoints: &'a Endpoints,
}

impl HookSet for ScopedRefreshHooks<'_> {
    fn env(&self, name: &str) -> Option<String> {
        common::process_env(name)
    }

    fn headers(&self, name: &str) -> anyhow::Result<Vec<(String, String)>> {
        bail!("the Factory refresh has no headers hook {name}")
    }

    fn value(&self, name: &str) -> anyhow::Result<String> {
        bail!("the Factory refresh has no value hook {name}")
    }

    fn after(
        &self,
        name: &str,
        credentials: &mut OAuthCredentials,
        raw: &Json,
        phase: Phase,
        stored: Option<&OAuthCredentials>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(name == "factory-droid-region", "the Factory refresh has no after hook {name}");
        *credentials = attach_with(self.endpoints, std::mem::take(credentials), raw, phase, stored)?;
        Ok(())
    }
}

/// `attachFactoryDroidRegion` against `endpoints`.
pub(crate) fn attach_with(
    endpoints: &Endpoints,
    credentials: OAuthCredentials,
    raw: &Json,
    phase: Phase,
    stored: Option<&OAuthCredentials>,
) -> anyhow::Result<OAuthCredentials> {
    if raw.get("refresh_token").and_then(Json::as_str).is_none() || credentials.refresh.is_empty() {
        bail!("Factory token response missing refresh token");
    }
    let stored_active = stored.and_then(|stored| extra(stored, ACTIVE_ORG));
    let selected =
        raw.get("organization_id").and_then(Json::as_str).map(str::to_owned).or_else(|| stored_active.map(str::to_owned));
    // The token's Factory organization claim belongs to the new bearer: a
    // different claim is an organization change even when the WorkOS
    // selection is unchanged.
    let org_changed = matches!((&credentials.org_id, stored.and_then(|stored| stored.org_id.as_ref())), (Some(new), Some(old)) if new != old);
    let same_org = !org_changed
        && match (&selected, stored_active) {
            (Some(selected), Some(active)) => selected == active,
            _ => true,
        };
    let mut identity = credentials.clone();
    set_extra(&mut identity, ACTIVE_ORG, selected.as_deref());
    if identity.org_id.is_none() && same_org {
        identity.org_id = stored.and_then(|stored| stored.org_id.clone());
    }
    let carried = |key| if same_org { stored.and_then(|stored| extra(stored, key)) } else { None };
    set_extra(&mut identity, REGION, carried(REGION));
    set_extra(&mut identity, INFERENCE_REGION, carried(INFERENCE_REGION));

    let whoami = read_whoami(endpoints, identity.clone(), phase)?;
    // Factory rejects a bearer without an organization claim: when neither
    // the claim nor whoami names one and none is selected yet, scope the
    // grant to the account's one. The scoped refresh re-enters this hook
    // with that organization selected, so it never repeats.
    if credentials.org_id.is_none()
        && !whoami.accepted
        && selected.is_none()
        && let Some(workos_org) = lookup_workos_org(endpoints, &credentials, extra(&identity, REGION))
    {
        let mut scoping = identity.clone();
        set_extra(&mut scoping, ACTIVE_ORG, Some(&workos_org));
        let client = Client { client_id: Some(CLIENT_ID.to_owned()), ..Client::default() };
        let hooks = ScopedRefreshHooks { endpoints };
        if let Ok(scoped) = refresh::refresh_request(&endpoints.refresh_rule(), PROVIDER, &client, &scoping, &hooks) {
            if phase == Phase::Refresh {
                return Ok(scoped);
            }
            // The nested refresh checked whoami leniently; a login must see
            // Factory accept the bearer.
            let confirmed = read_whoami(endpoints, scoped, Phase::Login)?;
            if let Some(failure) = confirmed.failure {
                return Err(failure);
            }
            let mut identity = confirmed.identity;
            identity.email = identity.email.or(credentials.email);
            identity.account_id = identity.account_id.or(credentials.account_id);
            return Ok(identity);
        }
    }
    match whoami.failure {
        Some(failure) => Err(failure),
        None => Ok(whoami.identity),
    }
}

/// The registered `factory-droid-region` after-exchange / after-refresh hook.
pub(crate) fn attach(
    credentials: &mut OAuthCredentials,
    raw: &Json,
    phase: Phase,
    stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    *credentials = attach_with(&Endpoints::default(), std::mem::take(credentials), raw, phase, stored)?;
    Ok(())
}

/// The registered request-auth hook: the account's residency host, the
/// droid client identity with its organization, and the inference region
/// the wire picks upstreams for (`resolveFactoryDroidInferenceRegion`;
/// carried in an internal header the wire strips).
pub(crate) fn request_auth(_spec: &ProviderSpec, credentials: &OAuthCredentials, auth: &mut ResolvedAuth) -> anyhow::Result<()> {
    auth.kind = AuthKind::ApiKey;
    auth.base_url = Some(api_base(credentials));
    auth.headers.extend(client_headers(credentials.org_id.as_deref()));
    let region = inference_region(extra(credentials, REGION), extra(credentials, INFERENCE_REGION));
    auth.headers.push((crate::providers::factory_droid::INFERENCE_REGION_HEADER.to_owned(), region.to_owned()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde_json::json;

    use super::*;
    use crate::auth::common::test_server;

    fn jwt(claims: Json) -> String {
        format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    fn endpoints(base: &str) -> Endpoints {
        Endpoints { global: format!("{base}/global"), eu: format!("{base}/eu"), workos_token: format!("{base}/workos/token") }
    }

    fn login(access: &str, org: Option<&str>) -> OAuthCredentials {
        OAuthCredentials {
            access: access.into(),
            refresh: "rt".into(),
            expires: 1,
            org_id: org.map(str::to_owned),
            email: Some("a@b.c".into()),
            ..Default::default()
        }
    }

    fn run(endpoints: &Endpoints, credentials: OAuthCredentials, raw: &Json, phase: Phase, stored: Option<&OAuthCredentials>) -> anyhow::Result<OAuthCredentials> {
        attach_with(endpoints, credentials, raw, phase, stored)
    }

    #[test]
    fn whoami_sets_organization_residency_and_inference_region() {
        let (base, seen) = test_server::serve(|request| match request.path.as_str() {
            "/eu/api/cli/whoami" | "/global/api/cli/whoami" => (200, r#"{"orgId":"org_f","region":"eu"}"#.into()),
            _ => (404, String::new()),
        });
        let raw = json!({"access_token": "x", "refresh_token": "rt"});
        let resolved = run(&endpoints(&base), login("tok", Some("org_f")), &raw, Phase::Login, None).unwrap();
        assert_eq!(resolved.org_id.as_deref(), Some("org_f"));
        assert_eq!(resolved.extra[REGION], "eu");
        assert_eq!(resolved.extra[INFERENCE_REGION], "eu");
        let request = seen.lock().unwrap()[0].clone();
        assert_eq!(request.path, "/global/api/cli/whoami");
        assert_eq!(request.header("x-factory-org-id"), Some("org_f"));
        assert_eq!(request.header("x-factory-whoami-extended"), Some("true"));
        assert_eq!(request.header("authorization"), Some("Bearer tok"));
        assert_eq!(client_headers(Some("org_f")).last().unwrap(), &("X-Factory-Org-Id".to_owned(), "org_f".to_owned()));
    }

    #[test]
    fn a_bearer_without_organization_is_scoped_by_a_refresh() {
        let scoped_token = jwt(json!({"sub": "user_1", "external_org_id": "org_scoped", "exp": 2_000_000_000}));
        let token_for_server = scoped_token.clone();
        let (base, seen) = test_server::serve(move |request| match request.path.as_str() {
            "/global/api/cli/whoami" if request.header("x-factory-org-id").is_none() => (200, "{}".into()),
            "/global/api/cli/whoami" => (200, r#"{"orgId":"org_scoped","region":"global","inferenceRegion":"us"}"#.into()),
            "/global/api/cli/org" => (200, r#"{"workosOrgIds":["org_workos"]}"#.into()),
            "/workos/token" => (
                200,
                json!({"access_token": token_for_server, "refresh_token": "rt2", "organization_id": "org_workos"}).to_string(),
            ),
            _ => (404, String::new()),
        });
        let raw = json!({"access_token": "plain", "refresh_token": "rt"});
        let resolved = run(&endpoints(&base), login("plain", None), &raw, Phase::Login, None).unwrap();
        assert_eq!(resolved.access, scoped_token);
        assert_eq!(resolved.refresh, "rt2");
        assert_eq!(resolved.org_id.as_deref(), Some("org_scoped"));
        assert_eq!(resolved.extra[ACTIVE_ORG], "org_workos");
        assert_eq!(resolved.extra[INFERENCE_REGION], "us");
        assert_eq!(resolved.email.as_deref(), Some("a@b.c"));
        let requests = seen.lock().unwrap().clone();
        let refresh = requests.iter().find(|request| request.path == "/workos/token").unwrap();
        assert_eq!(refresh.param("grant_type").as_deref(), Some("refresh_token"));
        assert_eq!(refresh.param("organization_id").as_deref(), Some("org_workos"));
        assert_eq!(refresh.param("client_id").as_deref(), Some(CLIENT_ID));
    }

    #[test]
    fn login_without_organization_or_with_rejected_identity_fails() {
        let (base, _) = test_server::serve(|request| match request.path.as_str() {
            "/global/api/cli/whoami" => (200, "{}".into()),
            _ => (404, String::new()),
        });
        let raw = json!({"refresh_token": "rt"});
        let err = run(&endpoints(&base), login("t", None), &raw, Phase::Login, None).unwrap_err();
        assert!(err.to_string().contains("did not resolve an organization"), "{err}");

        let (base, _) = test_server::serve(|_| (403, "forbidden".into()));
        let err = run(&endpoints(&base), login("t", Some("org")), &raw, Phase::Login, None).unwrap_err();
        assert!(err.to_string().contains("identity check failed (403)"), "{err}");
        let err = run(&endpoints(&base), login("t", Some("org")), &json!({}), Phase::Login, None).unwrap_err();
        assert!(err.to_string().contains("missing refresh token"), "{err}");
    }

    #[test]
    fn refresh_keeps_the_stored_scope_for_the_same_organization_only() {
        let (base, _) = test_server::serve(|_| (500, String::new()));
        let mut stored = login("old", Some("org_a"));
        set_extra(&mut stored, REGION, Some("eu"));
        set_extra(&mut stored, INFERENCE_REGION, Some("eu"));
        set_extra(&mut stored, ACTIVE_ORG, Some("wo_a"));
        let raw = json!({"refresh_token": "rt"});
        let same = run(&endpoints(&base), login("new", None), &raw, Phase::Refresh, Some(&stored)).unwrap();
        assert_eq!((same.org_id.as_deref(), same.extra[REGION].as_str()), (Some("org_a"), Some("eu")));
        let other = run(&endpoints(&base), login("new", Some("org_b")), &raw, Phase::Refresh, Some(&stored)).unwrap();
        assert_eq!(other.org_id.as_deref(), Some("org_b"));
        assert_eq!(other.extra[REGION], Json::Null);
    }
}
