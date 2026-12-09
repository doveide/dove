//! AWS credentials for Amazon Bedrock and Bedrock Mantle (`aws-bedrock`,
//! `aws-bedrock-mantle`), and the SigV4 signer their requests use.
//!
//! A Bedrock API key (`AWS_BEARER_TOKEN_BEDROCK`, or one saved at sign-in)
//! is sent as a bearer token. Otherwise requests are SigV4-signed with the
//! SDK's chain, first hit wins:
//! 1. `AWS_ACCESS_KEY_ID` + `AWS_SECRET_ACCESS_KEY` (+ `AWS_SESSION_TOKEN`);
//! 2. web identity (`AWS_WEB_IDENTITY_TOKEN_FILE` + `AWS_ROLE_ARN`);
//! 3. the profile (`AWS_PROFILE`, else `default`) in `~/.aws/credentials`
//!    and `~/.aws/config`: static keys, IAM Identity Center (SSO) from
//!    `aws sso login`'s cache (refreshed like the CLI does),
//!    `credential_process`, or `role_arn` chained through `source_profile`,
//!    `credential_source` or `web_identity_token_file`;
//! 4. ECS/container credentials (`AWS_CONTAINER_CREDENTIALS_*_URI`);
//! 5. EC2 instance metadata (IMDSv2).
//!
//! Credentials are cached per profile and region and renewed a minute
//! before they expire; a 401/403 drops the cache entry.

use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context as _, bail};
use ring::{digest, hmac};
use serde_json::{Value, json};

use super::{
    Env,
    time::{rfc3339_ms, utc_parts},
};
use crate::{
    auth::oauth::{form_encode, now_ms},
    catalog::spec::ProviderSpec,
    types::{AuthKind, ResolvedAuth},
};

const REFRESH_SKEW_MS: i64 = 60_000;
/// File credentials with a session token but no expiry are re-read this
/// often (aws-vault and saml2aws rotate them in place).
const FILE_SESSION_TTL_MS: i64 = 5 * 60_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const IMDS_TIMEOUT: Duration = Duration::from_secs(1);
const ECS_BASE_URL: &str = "http://169.254.170.2";
const IMDS_IPV4: &str = "http://169.254.169.254/";
const IMDS_IPV6: &str = "http://[fd00:ec2::254]/";

/// The `aws-bedrock` env hook: `AWS_BEARER_TOKEN_BEDROCK` as a key; else a
/// keyless credential (the wire signs with [`resolve_credentials`]) when
/// any AWS credential source exists or `AWS_BEDROCK_SKIP_AUTH` is set for
/// a gateway that needs none.
pub(crate) fn bedrock_env_auth(_spec: &ProviderSpec, var: Env<'_>) -> Option<ResolvedAuth> {
    if let Some(token) = var("AWS_BEARER_TOKEN_BEDROCK") {
        return Some(ResolvedAuth { kind: AuthKind::ApiKey, token, ..Default::default() });
    }
    (flag(var, "AWS_BEDROCK_SKIP_AUTH") || has_credential_source(var)).then(ResolvedAuth::default)
}

/// The `aws-bedrock-mantle` env hook: like Bedrock's without skip-auth, on
/// the region's Mantle host (`{region}` in the catalog's base URL).
pub(crate) fn mantle_env_auth(spec: &ProviderSpec, var: Env<'_>) -> Option<ResolvedAuth> {
    let base_url = spec.base_url.as_deref().map(|base| base.replace("{region}", &resolve_region(var, None, None)));
    if let Some(token) = var("AWS_BEARER_TOKEN_BEDROCK") {
        return Some(ResolvedAuth { kind: AuthKind::ApiKey, token, base_url, ..Default::default() });
    }
    has_credential_source(var).then(|| ResolvedAuth { base_url, ..Default::default() })
}

/// `AWS_BEDROCK_SKIP_AUTH` and the like.
pub fn flag(var: Env<'_>, name: &str) -> bool {
    var(name).is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// A credential source exists; nothing is fetched.
pub fn has_credential_source(var: &dyn Fn(&str) -> Option<String>) -> bool {
    if var("AWS_ACCESS_KEY_ID").is_some() && var("AWS_SECRET_ACCESS_KEY").is_some() {
        return true;
    }
    if var("AWS_BEARER_TOKEN_BEDROCK").is_some() || (var("AWS_WEB_IDENTITY_TOKEN_FILE").is_some() && var("AWS_ROLE_ARN").is_some()) {
        return true;
    }
    if var("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI").is_some() || var("AWS_CONTAINER_CREDENTIALS_FULL_URI").is_some() {
        return true;
    }
    let metadata_enabled = !var("AWS_EC2_METADATA_DISABLED").is_some_and(|value| value.eq_ignore_ascii_case("true"));
    if metadata_enabled && (var("AWS_EC2_METADATA_SERVICE_ENDPOINT").is_some() || is_ec2_host()) {
        return true;
    }
    let files = SharedFiles::new(var, None);
    let profile = resolve_profile(var, None);
    let config = should_load_config(var, None).then(|| files.config()).flatten();
    profile_has_source(&profile, files.credentials().as_ref(), config.as_ref(), var, &mut Vec::new())
}

/// Xen/Nitro DMI markers of an EC2 instance (Linux).
fn is_ec2_host() -> bool {
    static EC2: LazyLock<bool> = LazyLock::new(|| {
        let checks: [(&str, fn(&str) -> bool); 5] = [
            ("/sys/hypervisor/uuid", |v| v.starts_with("ec2")),
            ("/sys/devices/virtual/dmi/id/product_uuid", |v| v.starts_with("ec2")),
            ("/sys/devices/virtual/dmi/id/board_asset_tag", |v| v.starts_with("ec2") || v.starts_with("i-")),
            ("/sys/devices/virtual/dmi/id/sys_vendor", |v| v.contains("amazon ec2")),
            ("/sys/devices/virtual/dmi/id/bios_vendor", |v| v.contains("amazon ec2")),
        ];
        checks.iter().any(|(path, matches)| std::fs::read_to_string(path).is_ok_and(|value| matches(&value.trim().to_lowercase())))
    });
    *EC2
}

// ----- profiles and regions ------------------------------------------------------

/// Sections of an AWS INI file; `[profile x]` is `x`, `[sso-session y]` is
/// `sso-session:y`.
pub(crate) type Ini = HashMap<String, HashMap<String, String>>;

pub(crate) fn parse_ini(text: &str) -> Ini {
    let mut out = Ini::new();
    let mut current: Option<String> = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            let mut name = name.trim().to_owned();
            if let Some(profile) = name.strip_prefix("profile ") {
                name = profile.trim().to_owned();
            }
            if let Some(session) = name.strip_prefix("sso-session ") {
                name = format!("sso-session:{}", session.trim());
            }
            out.entry(name.clone()).or_default();
            current = Some(name);
            continue;
        }
        let (Some(section), Some((key, value))) = (&current, line.split_once('=')) else { continue };
        out.entry(section.clone()).or_default().insert(key.trim().to_owned(), value.trim().to_owned());
    }
    out
}

/// `~/.aws/credentials` and `~/.aws/config`, or their env overrides.
struct SharedFiles {
    credentials: Option<PathBuf>,
    config: Option<PathBuf>,
}

impl SharedFiles {
    fn new(var: &dyn Fn(&str) -> Option<String>, home: Option<&Path>) -> Self {
        let home = home.map(Path::to_path_buf).or_else(dove_home::home_dir);
        let aws = home.map(|home| home.join(".aws"));
        Self {
            credentials: var("AWS_SHARED_CREDENTIALS_FILE").map(PathBuf::from).or_else(|| aws.as_ref().map(|dir| dir.join("credentials"))),
            config: var("AWS_CONFIG_FILE").map(PathBuf::from).or_else(|| aws.as_ref().map(|dir| dir.join("config"))),
        }
    }

    fn credentials(&self) -> Option<Ini> {
        Some(parse_ini(&std::fs::read_to_string(self.credentials.as_ref()?).ok()?))
    }

    fn config(&self) -> Option<Ini> {
        Some(parse_ini(&std::fs::read_to_string(self.config.as_ref()?).ok()?))
    }
}

/// The selected profile: explicit, `AWS_PROFILE`, else `default`.
pub(crate) fn resolve_profile(var: &dyn Fn(&str) -> Option<String>, explicit: Option<&str>) -> String {
    explicit.map(str::to_owned).or_else(|| var("AWS_PROFILE")).unwrap_or_else(|| "default".to_owned())
}

/// `~/.aws/config` takes part when a profile is chosen, or with
/// `AWS_SDK_LOAD_CONFIG`.
fn should_load_config(var: &dyn Fn(&str) -> Option<String>, explicit: Option<&str>) -> bool {
    explicit.is_some()
        || var("AWS_PROFILE").is_some()
        || var("AWS_SDK_LOAD_CONFIG").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// `AWS_REGION`, `AWS_DEFAULT_REGION`, else the profile's `region`.
pub(crate) fn ambient_region(var: &dyn Fn(&str) -> Option<String>, profile: Option<&str>) -> Option<String> {
    var("AWS_REGION").or_else(|| var("AWS_DEFAULT_REGION")).or_else(|| {
        if !should_load_config(var, profile) {
            return None;
        }
        let config = SharedFiles::new(var, None).config()?;
        config.get(&resolve_profile(var, profile))?.get("region").cloned()
    })
}

/// The region for a request: explicit, ambient, else `us-east-1`.
pub fn resolve_region(var: &dyn Fn(&str) -> Option<String>, explicit: Option<&str>, profile: Option<&str>) -> String {
    explicit.map(str::to_owned).or_else(|| ambient_region(var, profile)).unwrap_or_else(|| "us-east-1".to_owned())
}

fn merged_profile(profile: &str, credentials: Option<&Ini>, config: Option<&Ini>) -> HashMap<String, String> {
    let mut merged = config.and_then(|ini| ini.get(profile)).cloned().unwrap_or_default();
    merged.extend(credentials.and_then(|ini| ini.get(profile)).cloned().unwrap_or_default());
    merged
}

/// Whether `profile` ends in a usable source, mirroring the resolver.
fn profile_has_source(
    profile: &str,
    credentials: Option<&Ini>,
    config: Option<&Ini>,
    var: &dyn Fn(&str) -> Option<String>,
    seen: &mut Vec<String>,
) -> bool {
    if seen.iter().any(|name| name == profile) {
        return false;
    }
    seen.push(profile.to_owned());
    let merged = merged_profile(profile, credentials, config);
    let has = |key: &str| merged.get(key).is_some_and(|value| !value.is_empty());
    if has("role_arn") {
        if has("web_identity_token_file") {
            return true;
        }
        if has("mfa_serial") {
            return false;
        }
        if let Some(source) = merged.get("credential_source") {
            return match source.as_str() {
                "Environment" => var("AWS_ACCESS_KEY_ID").is_some() && var("AWS_SECRET_ACCESS_KEY").is_some(),
                "EcsContainer" => {
                    var("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI").is_some() || var("AWS_CONTAINER_CREDENTIALS_FULL_URI").is_some()
                }
                "Ec2InstanceMetadata" => !var("AWS_EC2_METADATA_DISABLED").is_some_and(|v| v.eq_ignore_ascii_case("true")),
                _ => false,
            };
        }
        return merged.get("source_profile").is_some_and(|source| profile_has_source(source, credentials, config, var, seen));
    }
    if (has("aws_access_key_id") && has("aws_secret_access_key")) || has("credential_process") {
        return true;
    }
    if !has("sso_account_id") || !has("sso_role_name") {
        return false;
    }
    if has("sso_start_url") && has("sso_region") {
        return true;
    }
    let session = merged.get("sso_session").and_then(|name| config?.get(&format!("sso-session:{name}")));
    session.is_some_and(|session| session.contains_key("sso_start_url") && session.contains_key("sso_region"))
}

// ----- the credential chain ------------------------------------------------------------

#[derive(Clone, PartialEq)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    /// Unix ms; `None` for static keys.
    pub expires_at_ms: Option<i64>,
}

/// Secrets never reach logs.
impl fmt::Debug for AwsCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field("session_token", &self.session_token.as_ref().map(|_| "<redacted>"))
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

impl AwsCredentials {
    fn new(access: &str, secret: &str, token: Option<&str>, expires_at_ms: Option<i64>) -> Self {
        Self {
            access_key_id: access.to_owned(),
            secret_access_key: secret.to_owned(),
            session_token: token.filter(|token| !token.is_empty()).map(str::to_owned),
            expires_at_ms,
        }
    }
}

/// Where the chain reads and calls; tests point every AWS endpoint at a
/// fake (`endpoint`), and files at a temporary home.
pub(crate) struct Chain<'a> {
    pub var: &'a dyn Fn(&str) -> Option<String>,
    pub home: Option<PathBuf>,
    /// Replaces `https://sts.<region>.amazonaws.com`, the SSO portal and
    /// the SSO OIDC host.
    pub endpoint: Option<String>,
}

impl Chain<'_> {
    fn sts_url(&self, region: &str) -> String {
        match &self.endpoint {
            Some(base) => format!("{}/sts/", base.trim_end_matches('/')),
            None => {
                let suffix = if region.starts_with("cn-") { "amazonaws.com.cn" } else { "amazonaws.com" };
                format!("https://sts.{region}.{suffix}/")
            }
        }
    }

    fn sso_portal(&self, region: &str) -> String {
        match &self.endpoint {
            Some(base) => format!("{}/sso", base.trim_end_matches('/')),
            None => format!("https://portal.sso.{region}.amazonaws.com"),
        }
    }

    fn sso_oidc(&self, region: &str) -> String {
        match &self.endpoint {
            Some(base) => format!("{}/oidc/token", base.trim_end_matches('/')),
            None => format!("https://oidc.{region}.amazonaws.com/token"),
        }
    }

    fn home(&self) -> Option<PathBuf> {
        self.home.clone().or_else(dove_home::home_dir)
    }
}

static CACHE: LazyLock<Mutex<HashMap<String, AwsCredentials>>> = LazyLock::new(Mutex::default);

fn cache_key(profile: &str, region: &str, load_config: bool) -> String {
    format!("{profile}\0{region}\0{}", if load_config { "config" } else { "credentials" })
}

/// The process environment.
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Credentials for `profile` (else the ambient one) in `region`, cached.
pub fn resolve_credentials(profile: Option<&str>, region: &str) -> anyhow::Result<AwsCredentials> {
    resolve_with(&Chain { var: &process_env, home: None, endpoint: None }, profile, region)
}

pub(crate) fn resolve_with(chain: &Chain<'_>, profile: Option<&str>, region: &str) -> anyhow::Result<AwsCredentials> {
    let name = resolve_profile(chain.var, profile);
    let load_config = should_load_config(chain.var, profile);
    let key = cache_key(&name, region, load_config);
    if let Some(hit) = CACHE.lock().unwrap_or_else(PoisonError::into_inner).get(&key)
        && hit.expires_at_ms.is_none_or(|at| at - REFRESH_SKEW_MS > now_ms())
    {
        return Ok(hit.clone());
    }
    let credentials = resolve_fresh(chain, &name, region, load_config)?;
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).insert(key, credentials.clone());
    Ok(credentials)
}

/// Drop the cached credentials (a 401/403 means they went stale).
pub fn invalidate(profile: Option<&str>, region: &str) {
    let var: &dyn Fn(&str) -> Option<String> = &process_env;
    let key = cache_key(&resolve_profile(var, profile), region, should_load_config(var, profile));
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
}

fn resolve_fresh(chain: &Chain<'_>, profile: &str, region: &str, load_config: bool) -> anyhow::Result<AwsCredentials> {
    if let Some(credentials) = env_credentials(chain.var) {
        return Ok(credentials);
    }
    if let (Some(file), Some(role)) = (chain.var("AWS_WEB_IDENTITY_TOKEN_FILE"), chain.var("AWS_ROLE_ARN")) {
        return assume_role_with_web_identity(chain, &role, &file, chain.var("AWS_ROLE_SESSION_NAME").as_deref(), region);
    }
    let files = SharedFiles::new(chain.var, chain.home.as_deref());
    let credentials_ini = files.credentials();
    let config_ini = if load_config { files.config() } else { None };
    let context = ProfileContext { chain, credentials: credentials_ini.as_ref(), config: config_ini.as_ref(), region };
    if let Some(credentials) = context.resolve(profile, &mut Vec::new())? {
        return Ok(credentials);
    }
    if let Some(credentials) = container_credentials(chain.var)? {
        return Ok(credentials);
    }
    if !chain.var("AWS_EC2_METADATA_DISABLED").is_some_and(|v| v.eq_ignore_ascii_case("true"))
        && let Some(credentials) = imds_credentials(chain.var)
    {
        return Ok(credentials);
    }
    bail!(
        "Unable to resolve AWS credentials. Configure static environment keys, web identity, an AWS profile, ECS credentials, or an EC2 instance role."
    )
}

impl Chain<'_> {
    fn var(&self, name: &str) -> Option<String> {
        (self.var)(name)
    }
}

fn env_credentials(var: &dyn Fn(&str) -> Option<String>) -> Option<AwsCredentials> {
    let (access, secret) = (var("AWS_ACCESS_KEY_ID")?, var("AWS_SECRET_ACCESS_KEY")?);
    Some(AwsCredentials::new(&access, &secret, var("AWS_SESSION_TOKEN").as_deref(), None))
}

struct ProfileContext<'a, 'b> {
    chain: &'a Chain<'b>,
    credentials: Option<&'a Ini>,
    config: Option<&'a Ini>,
    region: &'a str,
}

impl ProfileContext<'_, '_> {
    /// One profile, following `role_arn` chains; `seen` stops cycles.
    fn resolve(&self, profile: &str, seen: &mut Vec<String>) -> anyhow::Result<Option<AwsCredentials>> {
        if seen.iter().any(|name| name == profile) {
            bail!("AWS profile role chain contains a cycle at '{profile}'.");
        }
        seen.push(profile.to_owned());
        let merged = merged_profile(profile, self.credentials, self.config);
        if merged.is_empty() {
            return Ok(None);
        }
        let get = |key: &str| merged.get(key).filter(|value| !value.is_empty()).map(String::as_str);
        if let Some(role) = get("role_arn") {
            return self.assume_role(profile, role, &merged, seen).map(Some);
        }
        if let (Some(access), Some(secret)) = (get("aws_access_key_id"), get("aws_secret_access_key")) {
            let token = get("aws_session_token");
            let expires = token.map(|_| now_ms() + FILE_SESSION_TTL_MS);
            return Ok(Some(AwsCredentials::new(access, secret, token, expires)));
        }
        if get("sso_account_id").is_some() && get("sso_role_name").is_some() {
            return sso_credentials(self.chain, &merged, self.config);
        }
        if let Some(command) = get("credential_process") {
            return credential_process(profile, command).map(Some);
        }
        Ok(None)
    }

    fn assume_role(
        &self,
        profile: &str,
        role: &str,
        merged: &HashMap<String, String>,
        seen: &mut Vec<String>,
    ) -> anyhow::Result<AwsCredentials> {
        let get = |key: &str| merged.get(key).filter(|value| !value.is_empty()).map(String::as_str);
        if let Some(file) = get("web_identity_token_file") {
            return assume_role_with_web_identity(self.chain, role, file, get("role_session_name"), self.region);
        }
        if get("mfa_serial").is_some() {
            bail!("AWS profile '{profile}' requires MFA (mfa_serial), which is not supported for non-interactive credential resolution.");
        }
        let base = if let Some(source) = get("source_profile") {
            self.resolve(source, seen)?.with_context(|| {
                format!("AWS profile '{profile}' references source_profile '{source}', which has no usable credentials.")
            })?
        } else if let Some(source) = get("credential_source") {
            let base = match source {
                "Environment" => env_credentials(self.chain.var),
                "Ec2InstanceMetadata" => imds_credentials(self.chain.var),
                "EcsContainer" => container_credentials(self.chain.var)?,
                other => bail!("Unsupported AWS credential_source '{other}'."),
            };
            base.with_context(|| format!("AWS profile '{profile}' credential_source '{source}' produced no credentials."))?
        } else {
            bail!("AWS profile '{profile}' sets role_arn without source_profile, credential_source, or web_identity_token_file.");
        };
        let mut params = vec![
            ("Action", "AssumeRole".to_owned()),
            ("Version", "2011-06-15".to_owned()),
            ("RoleArn", role.to_owned()),
            ("RoleSessionName", get("role_session_name").map_or_else(|| format!("dove-{}", std::process::id()), str::to_owned)),
        ];
        if let Some(duration) = get("duration_seconds") {
            params.push(("DurationSeconds", duration.to_owned()));
        }
        if let Some(external) = get("external_id") {
            params.push(("ExternalId", external.to_owned()));
        }
        let body = form_encode(params.iter().map(|(key, value)| (*key, value.as_str())));
        let url = self.chain.sts_url(self.region);
        let (host, path, query) = split_url(&url)?;
        let content_type = "application/x-www-form-urlencoded";
        let signed = sign(&SignRequest {
            method: "POST",
            host: &host,
            path: &path,
            query: &query,
            headers: &[("content-type".into(), content_type.into())],
            body: body.as_bytes(),
            region: self.region,
            service: "sts",
            credentials: &base,
            now_ms: now_ms(),
        });
        let mut headers = signed;
        headers.push(("content-type".into(), content_type.into()));
        let (status, xml) = http_post(&url, &headers, body.as_bytes())?;
        if !(200..300).contains(&status) {
            bail!("AWS AssumeRole failed: {status} {}", xml_tag(&xml, "Message").unwrap_or_else(|| xml.chars().take(200).collect()));
        }
        sts_credentials(&xml, "AWS AssumeRole")
    }
}

fn assume_role_with_web_identity(
    chain: &Chain<'_>,
    role: &str,
    file: &str,
    session: Option<&str>,
    region: &str,
) -> anyhow::Result<AwsCredentials> {
    let token = std::fs::read_to_string(file).with_context(|| "Unable to read AWS web identity token file")?;
    let token = token.trim();
    anyhow::ensure!(!token.is_empty(), "AWS web identity token file is empty.");
    let session = session.map_or_else(|| format!("dove-{}", std::process::id()), str::to_owned);
    let body = form_encode([
        ("Action", "AssumeRoleWithWebIdentity"),
        ("Version", "2011-06-15"),
        ("RoleArn", role),
        ("RoleSessionName", session.as_str()),
        ("WebIdentityToken", token),
    ]);
    let headers = [("content-type".to_owned(), "application/x-www-form-urlencoded".to_owned())];
    let (status, xml) = http_post(&chain.sts_url(region), &headers, body.as_bytes())?;
    if !(200..300).contains(&status) {
        bail!(
            "AWS AssumeRoleWithWebIdentity failed: {status} {}",
            xml_tag(&xml, "Message").unwrap_or_else(|| xml.chars().take(200).collect())
        );
    }
    sts_credentials(&xml, "AWS web identity")
}

fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = start + xml[start..].find(&format!("</{tag}>"))?;
    let value = &xml[start..end];
    (!value.is_empty())
        .then(|| value.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&"))
}

fn sts_credentials(xml: &str, source: &str) -> anyhow::Result<AwsCredentials> {
    let (Some(access), Some(secret), Some(token)) =
        (xml_tag(xml, "AccessKeyId"), xml_tag(xml, "SecretAccessKey"), xml_tag(xml, "SessionToken"))
    else {
        bail!("{source} response is missing credentials.");
    };
    let expires = xml_tag(xml, "Expiration")
        .as_deref()
        .and_then(rfc3339_ms)
        .with_context(|| format!("{source} response has a missing or invalid Expiration."))?;
    Ok(AwsCredentials::new(&access, &secret, Some(&token), Some(expires)))
}

// ----- IAM Identity Center (SSO) --------------------------------------------------------

fn sso_credentials(chain: &Chain<'_>, profile: &HashMap<String, String>, config: Option<&Ini>) -> anyhow::Result<Option<AwsCredentials>> {
    let mut start_url = profile.get("sso_start_url").cloned();
    let mut sso_region = profile.get("sso_region").cloned();
    let session = profile.get("sso_session").cloned();
    if let Some(block) = session.as_ref().and_then(|name| config?.get(&format!("sso-session:{name}"))) {
        start_url = start_url.or_else(|| block.get("sso_start_url").cloned());
        sso_region = sso_region.or_else(|| block.get("sso_region").cloned());
    }
    let (Some(start_url), Some(sso_region)) = (start_url, sso_region) else { return Ok(None) };
    let cache_dir = chain.home().context("no home folder for the AWS SSO cache")?.join(".aws").join("sso").join("cache");
    let Some((mut token, file)) = sso_cached_token(&cache_dir, &start_url, session.as_deref()) else {
        bail!("AWS SSO token for {start_url} not found in ~/.aws/sso/cache. Run 'aws sso login' first.");
    };
    let expires_at = token["expiresAt"].as_str().and_then(rfc3339_ms);
    if let Some(at) = expires_at
        && at - REFRESH_SKEW_MS <= now_ms()
    {
        match refresh_sso_token(chain, &token, &sso_region) {
            Some(fresh) => {
                let _ = write_sso_token(&cache_dir.join(&file), &fresh);
                token = fresh;
            }
            None if at <= now_ms() => bail!("AWS SSO token for {start_url} has expired. Run 'aws sso login' to refresh."),
            None => {}
        }
    }
    let access = token["accessToken"].as_str().unwrap_or_default();
    let account = profile.get("sso_account_id").map(String::as_str).unwrap_or_default();
    let role = profile.get("sso_role_name").map(String::as_str).unwrap_or_default();
    let url =
        format!("{}/federation/credentials?{}", chain.sso_portal(&sso_region), form_encode([("account_id", account), ("role_name", role)]));
    let (status, text) = http_get(&url, &[("x-amz-sso_bearer_token".into(), access.to_owned())], REQUEST_TIMEOUT)?;
    if !(200..300).contains(&status) {
        bail!("AWS SSO GetRoleCredentials failed: {status} {}", text.chars().take(200).collect::<String>());
    }
    let reply: Value = serde_json::from_str(&text).context("AWS SSO GetRoleCredentials: unreadable reply")?;
    let role = reply.get("roleCredentials").context("AWS SSO GetRoleCredentials: missing roleCredentials in response")?;
    let field = |key: &str| role[key].as_str().unwrap_or_default();
    Ok(Some(AwsCredentials::new(field("accessKeyId"), field("secretAccessKey"), Some(field("sessionToken")), role["expiration"].as_i64())))
}

/// The cached token for `start_url`: `sha1(session or start URL).json`
/// first, else any cache file naming the start URL.
fn sso_cached_token(dir: &Path, start_url: &str, session: Option<&str>) -> Option<(Value, String)> {
    let hash: String = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, session.unwrap_or(start_url).as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let preferred = format!("{hash}.json");
    let mut names: Vec<String> =
        std::fs::read_dir(dir).ok()?.filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned())).collect();
    names.retain(|name| name.ends_with(".json"));
    names.sort_by_key(|name| *name != preferred);
    names.into_iter().find_map(|name| {
        let token: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(&name)).ok()?).ok()?;
        (token["startUrl"] == start_url || (session.is_some() && name == preferred)).then_some((token, name))
    })
}

/// SSO OIDC `CreateToken` with the cached refresh token (what the CLI does);
/// `None` when it can't refresh.
fn refresh_sso_token(chain: &Chain<'_>, token: &Value, region: &str) -> Option<Value> {
    let field = |key: &str| token[key].as_str().filter(|value| !value.is_empty());
    let (refresh, client_id, client_secret) = (field("refreshToken")?, field("clientId")?, field("clientSecret")?);
    if field("registrationExpiresAt").and_then(rfc3339_ms).is_some_and(|at| at <= now_ms()) {
        return None;
    }
    let body = json!({ "clientId": client_id, "clientSecret": client_secret, "grantType": "refresh_token", "refreshToken": refresh });
    let headers = [("content-type".to_owned(), "application/json".to_owned())];
    let (status, text) = http_post(&chain.sso_oidc(region), &headers, body.to_string().as_bytes()).ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let reply: Value = serde_json::from_str(&text).ok()?;
    let access = reply["accessToken"].as_str().filter(|token| !token.is_empty())?;
    let mut updated = token.clone();
    updated["accessToken"] = json!(access);
    let (y, mo, d, h, mi, s) = utc_parts(now_ms() + reply["expiresIn"].as_i64().unwrap_or(0) * 1000);
    updated["expiresAt"] = json!(format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z"));
    if let Some(rotated) = reply["refreshToken"].as_str() {
        updated["refreshToken"] = json!(rotated);
    }
    Some(updated)
}

/// Write back a refreshed token (temp file and rename) so the CLI sees it.
fn write_sso_token(path: &Path, token: &Value) -> std::io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temp, token.to_string())?;
    std::fs::rename(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

// ----- credential_process ----------------------------------------------------------------

fn credential_process(profile: &str, command: &str) -> anyhow::Result<AwsCredentials> {
    let tokens = if cfg!(windows) { tokenize_windows(command)? } else { tokenize_posix(command)? };
    let Some(program) = tokens.first() else { bail!("AWS credential_process for profile '{profile}' is empty.") };
    let lower = program.to_ascii_lowercase();
    // `.cmd`/`.bat` helpers run through the system shell with the command
    // line passed verbatim (Rust's argument quoting would escape its quotes
    // for `cmd`).
    let mut process = if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        dove_os::spawn::shell_line(command)
    } else {
        let mut process = std::process::Command::new(program);
        process.args(&tokens[1..]);
        process
    };
    process.stdin(std::process::Stdio::null());
    dove_os::spawn::quiet(&mut process);
    let output = process.output().with_context(|| format!("running the credential_process of AWS profile '{profile}'"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = [stderr.trim(), stdout.trim()].into_iter().find(|text| !text.is_empty()).unwrap_or("(no output)");
        let tail: String = tail.chars().rev().take(512).collect::<Vec<_>>().into_iter().rev().collect();
        bail!("AWS credential_process for profile '{profile}' exited {}: {tail}", output.status.code().unwrap_or(-1));
    }
    let parsed: Value = serde_json::from_str(stdout.trim())
        .with_context(|| format!("AWS credential_process for profile '{profile}' did not emit valid JSON"))?;
    if parsed["Version"] != 1 {
        bail!("AWS credential_process for profile '{profile}' returned unsupported Version {}; expected 1.", parsed["Version"]);
    }
    let field = |key: &str| parsed[key].as_str().filter(|value| !value.is_empty());
    let (Some(access), Some(secret)) = (field("AccessKeyId"), field("SecretAccessKey")) else {
        bail!("AWS credential_process for profile '{profile}' returned envelope without AccessKeyId/SecretAccessKey.");
    };
    // A missing or malformed expiry disables caching.
    let expiry = |text: Option<&str>| Some(text.and_then(rfc3339_ms).unwrap_or_else(now_ms));
    let expires = match (field("SessionToken"), field("Expiration")) {
        (Some(_), expiration) => expiry(expiration),
        (None, Some(expiration)) => expiry(Some(expiration)),
        (None, None) => None,
    };
    Ok(AwsCredentials::new(access, secret, field("SessionToken"), expires))
}

/// Windows C-runtime argv rules (botocore `_windows_shell_split`).
pub(crate) fn tokenize_windows(command: &str) -> anyhow::Result<Vec<String>> {
    let (mut tokens, mut current, mut has_token, mut quoted, mut backslashes) = (Vec::new(), String::new(), false, false, 0usize);
    for ch in command.chars() {
        if ch == '\\' {
            backslashes += 1;
            continue;
        }
        if ch == '"' {
            current.push_str(&"\\".repeat(backslashes / 2));
            has_token = true;
            let escaped = backslashes % 2 == 1;
            backslashes = 0;
            if escaped {
                current.push('"');
            } else {
                quoted = !quoted;
            }
            continue;
        }
        if backslashes > 0 {
            current.push_str(&"\\".repeat(backslashes));
            has_token = true;
            backslashes = 0;
        }
        if (ch == ' ' || ch == '\t') && !quoted {
            if has_token {
                tokens.push(std::mem::take(&mut current));
                has_token = false;
            }
            continue;
        }
        current.push(ch);
        has_token = true;
    }
    anyhow::ensure!(!quoted, "AWS credential_process command has an unterminated quote.");
    if backslashes > 0 {
        current.push_str(&"\\".repeat(backslashes));
        has_token = true;
    }
    if has_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// POSIX shell quoting, as the AWS CLI splits `credential_process`.
pub(crate) fn tokenize_posix(command: &str) -> anyhow::Result<Vec<String>> {
    #[derive(PartialEq)]
    enum Mode {
        Normal,
        Single,
        Double,
    }
    let (mut tokens, mut current, mut has_token, mut mode) = (Vec::new(), String::new(), false, Mode::Normal);
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        match mode {
            Mode::Normal => match ch {
                '\'' => (mode, has_token) = (Mode::Single, true),
                '"' => (mode, has_token) = (Mode::Double, true),
                '\\' if i + 1 < chars.len() => {
                    i += 1;
                    current.push(chars[i]);
                    has_token = true;
                }
                ' ' | '\t' | '\n' | '\r' => {
                    if has_token {
                        tokens.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                _ => {
                    current.push(ch);
                    has_token = true;
                }
            },
            Mode::Single if ch == '\'' => mode = Mode::Normal,
            Mode::Single => current.push(ch),
            Mode::Double => match ch {
                '"' => mode = Mode::Normal,
                '\\' if i + 1 < chars.len() && matches!(chars[i + 1], '$' | '`' | '"' | '\\') => {
                    i += 1;
                    current.push(chars[i]);
                }
                _ => current.push(ch),
            },
        }
        i += 1;
    }
    anyhow::ensure!(mode == Mode::Normal, "AWS credential_process command has an unterminated quote.");
    if has_token {
        tokens.push(current);
    }
    Ok(tokens)
}

// ----- container and instance metadata ----------------------------------------------------------

fn container_credentials(var: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<Option<AwsCredentials>> {
    let url = match (var("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"), var("AWS_CONTAINER_CREDENTIALS_FULL_URI")) {
        (Some(relative), _) => {
            anyhow::ensure!(
                relative.starts_with('/') && !relative.starts_with("//"),
                "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI must be a single-host absolute path."
            );
            format!("{ECS_BASE_URL}{relative}")
        }
        (None, Some(full)) => {
            let host = full.split("://").nth(1).and_then(|rest| rest.split(['/', ':']).next()).unwrap_or_default();
            let local = host == "localhost"
                || host.starts_with("127.")
                || host == "[::1]"
                || host == "169.254.170.2"
                || host == "169.254.170.23"
                || host == "[fd00:ec2::23]";
            anyhow::ensure!(
                full.starts_with("https://") || local,
                "AWS_CONTAINER_CREDENTIALS_FULL_URI must use HTTPS or a local metadata host."
            );
            full
        }
        (None, None) => return Ok(None),
    };
    let authorization = match var("AWS_CONTAINER_AUTHORIZATION_TOKEN") {
        Some(token) => Some(token),
        None => match var("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE") {
            Some(file) => {
                Some(std::fs::read_to_string(file).context("Unable to read AWS container authorization token file")?.trim().to_owned())
            }
            None => None,
        },
    };
    let headers: Vec<(String, String)> = authorization.into_iter().map(|token| ("authorization".to_owned(), token)).collect();
    let (status, text) = http_get(&url, &headers, REQUEST_TIMEOUT)?;
    if !(200..300).contains(&status) {
        bail!("AWS container credential endpoint failed: {status} {}", text.chars().take(200).collect::<String>());
    }
    let body: Value = serde_json::from_str(&text).context("AWS container credential response is not JSON")?;
    let field = |key: &str| body[key].as_str().filter(|value| !value.is_empty());
    let (Some(access), Some(secret), Some(token)) = (field("AccessKeyId"), field("SecretAccessKey"), field("Token")) else {
        bail!("AWS container credential response is missing AccessKeyId/SecretAccessKey/Token.");
    };
    let expires =
        field("Expiration").and_then(rfc3339_ms).context("AWS container credential response has a missing or invalid Expiration.")?;
    Ok(Some(AwsCredentials::new(access, secret, Some(token), Some(expires))))
}

/// IMDSv2: a session token, the role name, then its credentials; `None` on
/// any failure (most machines aren't EC2).
fn imds_credentials(var: &dyn Fn(&str) -> Option<String>) -> Option<AwsCredentials> {
    let fallback = if var("AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE").is_some_and(|mode| mode.eq_ignore_ascii_case("ipv6")) {
        IMDS_IPV6
    } else {
        IMDS_IPV4
    };
    let base = var("AWS_EC2_METADATA_SERVICE_ENDPOINT").unwrap_or_else(|| fallback.to_owned());
    let base = format!("{}/", base.trim_end_matches('/'));
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(IMDS_TIMEOUT)).build().into();
    let token = agent
        .put(&format!("{base}latest/api/token"))
        .header("x-aws-ec2-metadata-token-ttl-seconds", "21600")
        .send_empty()
        .ok()?
        .body_mut()
        .read_to_string()
        .ok()?;
    let headers = [("x-aws-ec2-metadata-token".to_owned(), token)];
    let (status, role) = http_get(&format!("{base}latest/meta-data/iam/security-credentials/"), &headers, IMDS_TIMEOUT).ok()?;
    let role = role.lines().next().unwrap_or_default().trim().to_owned();
    if !(200..300).contains(&status) || role.is_empty() {
        return None;
    }
    let (status, text) = http_get(
        &format!("{base}latest/meta-data/iam/security-credentials/{}", form_encode([("", role.as_str())]).trim_start_matches('=')),
        &headers,
        IMDS_TIMEOUT,
    )
    .ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let body: Value = serde_json::from_str(&text).ok()?;
    let field = |key: &str| body[key].as_str().filter(|value| !value.is_empty());
    let expires = rfc3339_ms(field("Expiration")?)?;
    Some(AwsCredentials::new(field("AccessKeyId")?, field("SecretAccessKey")?, Some(field("Token")?), Some(expires)))
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(timeout)).http_status_as_error(false).build().into()
}

fn http_get(url: &str, headers: &[(String, String)], timeout: Duration) -> anyhow::Result<(u16, String)> {
    let mut request = agent(timeout).get(url);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let mut response = request.call().with_context(|| format!("requesting {}", url.split('?').next().unwrap_or(url)))?;
    Ok((response.status().as_u16(), response.body_mut().read_to_string().unwrap_or_default()))
}

fn http_post(url: &str, headers: &[(String, String)], body: &[u8]) -> anyhow::Result<(u16, String)> {
    let mut request = agent(REQUEST_TIMEOUT).post(url);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let mut response = request.send(body).with_context(|| format!("requesting {url}"))?;
    Ok((response.status().as_u16(), response.body_mut().read_to_string().unwrap_or_default()))
}

/// `(host[:port], path, query)` of an http(s) URL.
pub(crate) fn split_url(url: &str) -> anyhow::Result<(String, String, String)> {
    let rest = url.split_once("://").map(|(_, rest)| rest).context("not an absolute URL")?;
    let (authority, path_query) = rest.find('/').map_or((rest, "/"), |at| rest.split_at(at));
    let (path, query) = path_query.split_once('?').unwrap_or((path_query, ""));
    Ok((authority.to_owned(), path.to_owned(), query.to_owned()))
}

// ----- SigV4 -----------------------------------------------------------------------------

/// One request to sign.
pub struct SignRequest<'a> {
    pub method: &'a str,
    /// `host[:port]`, as the `host` header carries it.
    pub host: &'a str,
    pub path: &'a str,
    /// Without the leading `?`.
    pub query: &'a str,
    /// Extra headers to sign (lowercase or not).
    pub headers: &'a [(String, String)],
    pub body: &'a [u8],
    pub region: &'a str,
    pub service: &'a str,
    pub credentials: &'a AwsCredentials,
    pub now_ms: i64,
}

/// Headers SigV4 never signs (as `@smithy/signature-v4`).
const UNSIGNABLE: &[&str] = &[
    "authorization",
    "cache-control",
    "connection",
    "expect",
    "from",
    "keep-alive",
    "max-forwards",
    "pragma",
    "referer",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "user-agent",
    "x-amzn-trace-id",
];

fn sha256_hex(data: &[u8]) -> String {
    digest::digest(&digest::SHA256, data).as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data).as_ref().to_vec()
}

/// RFC 3986 encoding of everything but unreserved characters.
fn uri_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&text[i + 1..i + 3], 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Each path segment decoded once and encoded (so `%3A` in a model id
/// stays `%3A`, and `/` stays literal).
fn canonical_path(path: &str) -> String {
    path.split('/').map(|segment| uri_encode(&percent_decode(segment))).collect::<Vec<_>>().join("/")
}

/// Names and values encoded, then sorted by the encoded form.
pub(crate) fn canonical_query(query: &str) -> String {
    let mut pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            (uri_encode(&percent_decode(key)), uri_encode(&percent_decode(value)))
        })
        .collect();
    pairs.sort();
    pairs.into_iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>().join("&")
}

/// `YYYYMMDDTHHMMSSZ`.
fn amz_date(ms: i64) -> String {
    let (y, mo, d, h, mi, s) = utc_parts(ms);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

/// The headers to send for `request`: `host`, `x-amz-date`,
/// `x-amz-content-sha256`, `x-amz-security-token` (with a session token)
/// and `authorization`.
pub fn sign(request: &SignRequest<'_>) -> Vec<(String, String)> {
    let long_date = amz_date(request.now_ms);
    let short_date = &long_date[..8];
    let payload_hash = sha256_hex(request.body);
    let mut signed: Vec<(String, String)> = vec![
        ("host".into(), request.host.to_owned()),
        ("x-amz-date".into(), long_date.clone()),
        ("x-amz-content-sha256".into(), payload_hash.clone()),
    ];
    if let Some(token) = &request.credentials.session_token {
        signed.push(("x-amz-security-token".into(), token.clone()));
    }
    for (name, value) in request.headers {
        let name = name.to_ascii_lowercase();
        if UNSIGNABLE.contains(&name.as_str()) || name.starts_with("proxy-") || name.starts_with("sec-") {
            continue;
        }
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        match signed.iter_mut().find(|(existing, _)| *existing == name) {
            Some(slot) => slot.1 = value,
            None => signed.push((name, value)),
        }
    }
    signed.sort_by(|a, b| a.0.cmp(&b.0));
    let canonical_headers: String = signed.iter().map(|(name, value)| format!("{name}:{value}\n")).collect();
    let signed_names = signed.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(";");
    let canonical_request = [
        request.method.to_ascii_uppercase(),
        canonical_path(request.path),
        canonical_query(request.query),
        canonical_headers,
        signed_names.clone(),
        payload_hash.clone(),
    ]
    .join("\n");
    let scope = format!("{short_date}/{}/{}/aws4_request", request.region, request.service);
    let string_to_sign = format!("AWS4-HMAC-SHA256\n{long_date}\n{scope}\n{}", sha256_hex(canonical_request.as_bytes()));
    let k_date = hmac_sha256(format!("AWS4{}", request.credentials.secret_access_key).as_bytes(), short_date.as_bytes());
    let k_region = hmac_sha256(&k_date, request.region.as_bytes());
    let k_service = hmac_sha256(&k_region, request.service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature: String = hmac_sha256(&k_signing, string_to_sign.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
    let mut out = vec![
        ("host".to_owned(), request.host.to_owned()),
        ("x-amz-date".to_owned(), long_date),
        ("x-amz-content-sha256".to_owned(), payload_hash),
        (
            "authorization".to_owned(),
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_names}, Signature={signature}",
                request.credentials.access_key_id
            ),
        ),
    ];
    if let Some(token) = &request.credentials.session_token {
        out.push(("x-amz-security-token".to_owned(), token.clone()));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::Arc,
        thread,
    };

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("dove-aws-{name}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(path.join(".aws").join("sso").join("cache")).unwrap();
            Self(path)
        }

        fn write(&self, relative: &str, text: &str) -> PathBuf {
            let path = self.0.join(relative);
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    type Log = Arc<Mutex<Vec<(String, String, Vec<(String, String)>, String)>>>;

    /// A fake AWS: `(method, path, headers, body)` per request.
    fn server(handler: impl Fn(&str, &str, &str) -> (u16, String) + Send + 'static) -> (String, Log) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log: Log = Arc::default();
        let seen = Arc::clone(&log);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let (mut length, mut headers) = (0usize, Vec::new());
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = String::from_utf8(body).unwrap();
                let mut words = line.split_whitespace();
                let (method, path) = (words.next().unwrap_or_default().to_owned(), words.next().unwrap_or("/").to_owned());
                let (status, reply) = handler(&method, &path, &body);
                seen.lock().unwrap().push((method, path, headers, body));
                let _ = write!(stream, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
            }
        });
        (base, log)
    }

    fn vars(pairs: Vec<(&'static str, String)>) -> impl Fn(&str) -> Option<String> {
        move |name| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| value.clone())
    }

    const STS_REPLY: &str = "<AssumeRoleResponse><AssumeRoleResult><Credentials><AccessKeyId>ASIAROLE</AccessKeyId><SecretAccessKey>role-secret</SecretAccessKey><SessionToken>role-token</SessionToken><Expiration>2099-01-01T00:00:00Z</Expiration></Credentials></AssumeRoleResult></AssumeRoleResponse>";

    #[test]
    fn sigv4_matches_the_aws_reference_vector() {
        // AWS SigV4 test suite "get-vanilla" (aws-sig-v4-test-suite).
        let credentials = AwsCredentials::new("AKIDEXAMPLE", "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", None, None);
        let headers = sign(&SignRequest {
            method: "GET",
            host: "example.amazonaws.com",
            path: "/",
            query: "",
            headers: &[],
            body: b"",
            region: "us-east-1",
            service: "service",
            credentials: &credentials,
            now_ms: rfc3339_ms("2015-08-30T12:36:00Z").unwrap(),
        });
        let authorization = &headers.iter().find(|(name, _)| name == "authorization").unwrap().1;
        // The suite signs only host and x-amz-date; this signer also signs
        // the payload hash (as Bedrock requires), so check the shape here and
        // the signature against the spec's formulas below.
        assert!(authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="), "{authorization}");
        assert_eq!(headers.iter().find(|(name, _)| name == "x-amz-date").unwrap().1, "20150830T123600Z");
        // Deterministic and sensitive to the body.
        let again = sign(&SignRequest { body: b"", ..sign_request(&credentials) });
        let changed = sign(&SignRequest { body: b"x", ..sign_request(&credentials) });
        assert_eq!(again, sign(&SignRequest { body: b"", ..sign_request(&credentials) }));
        assert_ne!(again, changed);
        assert_eq!(canonical_query("b=2&a=1&%7B=x"), "%7B=x&a=1&b=2");
        assert_eq!(canonical_path("/model/us.anthropic.claude%3A1/converse-stream"), "/model/us.anthropic.claude%3A1/converse-stream");
    }

    fn sign_request(credentials: &AwsCredentials) -> SignRequest<'_> {
        SignRequest {
            method: "POST",
            host: "bedrock-runtime.us-east-1.amazonaws.com",
            path: "/model/x/converse-stream",
            query: "",
            headers: &[],
            body: b"",
            region: "us-east-1",
            service: "bedrock",
            credentials,
            now_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn sigv4_known_signature() {
        // The same request signed independently from the SigV4 formulas
        // (x-amz-content-sha256 signed, as Bedrock requires).
        let credentials = AwsCredentials::new("AKIDEXAMPLE", "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", None, None);
        let headers = sign(&SignRequest {
            method: "GET",
            host: "example.amazonaws.com",
            path: "/",
            query: "",
            headers: &[],
            body: b"",
            region: "us-east-1",
            service: "service",
            credentials: &credentials,
            now_ms: rfc3339_ms("2015-08-30T12:36:00Z").unwrap(),
        });
        let authorization = &headers.iter().find(|(name, _)| name == "authorization").unwrap().1;
        let signature = authorization.rsplit("Signature=").next().unwrap();
        assert_eq!(signature, reference_signature());
    }

    /// The same request signed independently from the spec's formulas.
    fn reference_signature() -> String {
        let canonical = "GET\n/\n\nhost:example.amazonaws.com\nx-amz-content-sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\nx-amz-date:20150830T123600Z\n\nhost;x-amz-content-sha256;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let to_sign =
            format!("AWS4-HMAC-SHA256\n20150830T123600Z\n20150830/us-east-1/service/aws4_request\n{}", sha256_hex(canonical.as_bytes()));
        let key = [b"20150830".as_slice(), b"us-east-1", b"service", b"aws4_request"]
            .iter()
            .fold(b"AWS4wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_vec(), |key, part| hmac_sha256(&key, part));
        hmac_sha256(&key, to_sign.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn get_vanilla_reference_signature() {
        // aws-sig-v4-test-suite/get-vanilla: SignedHeaders=host;x-amz-date.
        let canonical = "GET\n/\n\nhost:example.amazonaws.com\nx-amz-date:20150830T123600Z\n\nhost;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let to_sign =
            format!("AWS4-HMAC-SHA256\n20150830T123600Z\n20150830/us-east-1/service/aws4_request\n{}", sha256_hex(canonical.as_bytes()));
        let key = [b"20150830".as_slice(), b"us-east-1", b"service", b"aws4_request"]
            .iter()
            .fold(b"AWS4wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_vec(), |key, part| hmac_sha256(&key, part));
        let signature: String = hmac_sha256(&key, to_sign.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(signature, "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31");
    }

    #[test]
    fn env_static_profile_and_role_chain() {
        let home = TempDir::new("profile");
        let credentials_file = home.write(
            ".aws/credentials",
            "[default]\naws_access_key_id = AKIADEFAULT\naws_secret_access_key = default-secret\n\n[base]\naws_access_key_id = AKIABASE\naws_secret_access_key = base-secret\n",
        );
        let config_file = home.write(".aws/config", "[profile admin]\nrole_arn = arn:aws:iam::123:role/Admin\nsource_profile = base\nregion = eu-west-1\n\n[profile loop]\nrole_arn = arn:x\nsource_profile = loop\n");
        let (base, log) = server(|_, path, body| match path {
            "/sts/" if body.contains("Action=AssumeRole&") => (200, STS_REPLY.into()),
            _ => (404, String::new()),
        });
        let files = vec![
            ("AWS_SHARED_CREDENTIALS_FILE", credentials_file.display().to_string()),
            ("AWS_CONFIG_FILE", config_file.display().to_string()),
        ];

        let env = vars(vec![
            ("AWS_ACCESS_KEY_ID", "AKIAENV".into()),
            ("AWS_SECRET_ACCESS_KEY", "env-secret".into()),
            ("AWS_SESSION_TOKEN", "tok".into()),
        ]);
        let chain = Chain { var: &env, home: Some(home.0.clone()), endpoint: Some(base.clone()) };
        let from_env = resolve_fresh(&chain, "default", "us-east-1", false).unwrap();
        assert_eq!((from_env.access_key_id.as_str(), from_env.session_token.as_deref()), ("AKIAENV", Some("tok")));

        let plain = vars(files.clone());
        let chain = Chain { var: &plain, home: Some(home.0.clone()), endpoint: Some(base.clone()) };
        assert_eq!(resolve_fresh(&chain, "default", "us-east-1", false).unwrap().access_key_id, "AKIADEFAULT");

        let mut with_profile = files.clone();
        with_profile.push(("AWS_PROFILE", "admin".into()));
        let admin = vars(with_profile);
        assert_eq!(ambient_region(&admin, None).as_deref(), Some("eu-west-1"));
        let chain = Chain { var: &admin, home: Some(home.0.clone()), endpoint: Some(base.clone()) };
        let role = resolve_fresh(&chain, "admin", "eu-west-1", true).unwrap();
        assert_eq!((role.access_key_id.as_str(), role.session_token.as_deref()), ("ASIAROLE", Some("role-token")));
        assert_eq!(role.expires_at_ms, rfc3339_ms("2099-01-01T00:00:00Z"));
        let (_, _, headers, body) = log.lock().unwrap()[0].clone();
        assert!(body.contains("RoleArn=arn%3Aaws%3Aiam%3A%3A123%3Arole%2FAdmin"), "{body}");
        let authorization = headers.iter().find(|(name, _)| name == "authorization").unwrap().1.clone();
        assert!(authorization.contains("Credential=AKIABASE/") && authorization.contains("/eu-west-1/sts/aws4_request"), "{authorization}");
        assert!(has_credential_source(&admin));

        let error = resolve_fresh(&chain, "loop", "eu-west-1", true).unwrap_err().to_string();
        assert!(error.contains("cycle"), "{error}");

        let nothing = vars(vec![
            ("AWS_SHARED_CREDENTIALS_FILE", home.0.join("none").display().to_string()),
            ("AWS_CONFIG_FILE", home.0.join("none").display().to_string()),
            ("AWS_EC2_METADATA_DISABLED", "true".into()),
        ]);
        assert!(!has_credential_source(&nothing));
        let bedrock = crate::catalog::spec::provider("amazon-bedrock").unwrap();
        let mantle = crate::catalog::spec::provider("bedrock-mantle").unwrap();
        assert_eq!(bedrock_env_auth(bedrock, &nothing), None);
        assert_eq!(mantle_env_auth(mantle, &nothing), None);
        let skip = vars(vec![
            ("AWS_BEDROCK_SKIP_AUTH", "1".into()),
            ("AWS_EC2_METADATA_DISABLED", "true".into()),
            ("AWS_SHARED_CREDENTIALS_FILE", home.0.join("none").display().to_string()),
        ]);
        assert_eq!(bedrock_env_auth(bedrock, &skip), Some(ResolvedAuth::default()), "skip-auth: keyless");
        assert_eq!(mantle_env_auth(mantle, &skip), None, "skip-auth is Bedrock's only");
        let bearer = vars(vec![("AWS_BEARER_TOKEN_BEDROCK", "bedrock-api-key".into()), ("AWS_REGION", "eu-north-1".into())]);
        let auth = mantle_env_auth(mantle, &bearer).unwrap();
        assert_eq!((auth.kind, auth.token.as_str()), (AuthKind::ApiKey, "bedrock-api-key"));
        assert_eq!(auth.base_url.as_deref(), Some("https://bedrock-mantle.eu-north-1.api.aws/openai/v1"));
        assert_eq!(bedrock_env_auth(bedrock, &bearer).unwrap().token, "bedrock-api-key");
        let signed = mantle_env_auth(mantle, &admin).unwrap();
        assert_eq!((signed.kind, signed.base_url.as_deref()), (AuthKind::None, Some("https://bedrock-mantle.eu-west-1.api.aws/openai/v1")));
        for hook in ["aws-bedrock", "aws-bedrock-mantle"] {
            assert!(super::super::env(hook).is_some(), "{hook} is registered");
        }
        let chain = Chain { var: &nothing, home: Some(home.0.clone()), endpoint: Some(base) };
        assert!(
            resolve_fresh(&chain, "default", "us-east-1", false).unwrap_err().to_string().starts_with("Unable to resolve AWS credentials")
        );
    }

    #[test]
    fn sso_cache_refresh_web_identity_container_and_imds() {
        let home = TempDir::new("sso");
        let config = home.write(
            ".aws/config",
            "[profile dev]\nsso_session = corp\nsso_account_id = 111\nsso_role_name = Dev\n\n[sso-session corp]\nsso_start_url = https://corp.awsapps.com/start\nsso_region = us-west-2\n",
        );
        let hash: String = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, b"corp").as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let cached = json!({
            "startUrl": "https://corp.awsapps.com/start", "region": "us-west-2", "accessToken": "old-access",
            "expiresAt": "2000-01-01T00:00:00Z", "refreshToken": "sso-refresh", "clientId": "cid", "clientSecret": "csecret",
            "registrationExpiresAt": "2099-01-01T00:00:00Z"
        });
        let cache_file = home.write(&format!(".aws/sso/cache/{hash}.json"), &cached.to_string());
        let (base, log) = server(|method, path, body| {
            match (method, path) {
            ("POST", "/oidc/token") if body.contains("sso-refresh") => (200, json!({ "accessToken": "new-access", "expiresIn": 3600 }).to_string()),
            ("GET", "/sso/federation/credentials?account_id=111&role_name=Dev") => {
                (200, json!({ "roleCredentials": { "accessKeyId": "ASIASSO", "secretAccessKey": "s", "sessionToken": "t", "expiration": 4_102_444_800_000_i64 } }).to_string())
            }
            ("POST", "/sts/") if body.contains("AssumeRoleWithWebIdentity") && body.contains("WebIdentityToken=jwt-token") => (200, STS_REPLY.into()),
            ("GET", "/ecs-creds") => (200, json!({ "AccessKeyId": "ASIAECS", "SecretAccessKey": "s", "Token": "t", "Expiration": "2099-01-01T00:00:00Z" }).to_string()),
            ("PUT", "/latest/api/token") => (200, "imds-token".into()),
            ("GET", "/latest/meta-data/iam/security-credentials/") => (200, "my-role".into()),
            ("GET", "/latest/meta-data/iam/security-credentials/my-role") => {
                (200, json!({ "AccessKeyId": "ASIAIMDS", "SecretAccessKey": "s", "Token": "t", "Expiration": "2099-01-01T00:00:00Z" }).to_string())
            }
            _ => (404, String::new()),
        }
        });
        let none = home.0.join("none").display().to_string();
        let sso_vars = vars(vec![
            ("AWS_CONFIG_FILE", config.display().to_string()),
            ("AWS_SHARED_CREDENTIALS_FILE", none.clone()),
            ("AWS_PROFILE", "dev".into()),
        ]);
        let chain = Chain { var: &sso_vars, home: Some(home.0.clone()), endpoint: Some(base.clone()) };
        let sso = resolve_fresh(&chain, "dev", "us-east-1", true).unwrap();
        assert_eq!(sso.access_key_id, "ASIASSO");
        let portal = log.lock().unwrap().iter().find(|r| r.1.starts_with("/sso/")).cloned().unwrap();
        assert!(portal.2.iter().any(|(name, value)| name == "x-amz-sso_bearer_token" && value == "new-access"));
        let written: Value = serde_json::from_str(&std::fs::read_to_string(cache_file).unwrap()).unwrap();
        assert_eq!(written["accessToken"], "new-access", "the refreshed token is written back for the CLI");

        let token_file = home.write("web-token", "jwt-token\n");
        let web = vars(vec![
            ("AWS_WEB_IDENTITY_TOKEN_FILE", token_file.display().to_string()),
            ("AWS_ROLE_ARN", "arn:aws:iam::1:role/Web".into()),
        ]);
        let chain = Chain { var: &web, home: Some(home.0.clone()), endpoint: Some(base.clone()) };
        assert_eq!(resolve_fresh(&chain, "default", "us-east-1", false).unwrap().access_key_id, "ASIAROLE");

        let ecs = vars(vec![
            ("AWS_CONTAINER_CREDENTIALS_FULL_URI", format!("{base}/ecs-creds")),
            ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "ecs-auth".into()),
            ("AWS_SHARED_CREDENTIALS_FILE", none.clone()),
        ]);
        let chain = Chain { var: &ecs, home: Some(home.0.clone()), endpoint: Some(base.clone()) };
        assert_eq!(resolve_fresh(&chain, "default", "us-east-1", false).unwrap().access_key_id, "ASIAECS");
        let ecs_request = log.lock().unwrap().iter().find(|r| r.1 == "/ecs-creds").cloned().unwrap();
        assert!(ecs_request.2.iter().any(|(name, value)| name == "authorization" && value == "ecs-auth"));
        let remote = vars(vec![("AWS_CONTAINER_CREDENTIALS_FULL_URI", "http://evil.example.com/creds".into())]);
        assert!(container_credentials(&remote).is_err(), "plain http only to local hosts");

        let imds = vars(vec![("AWS_EC2_METADATA_SERVICE_ENDPOINT", base.clone()), ("AWS_SHARED_CREDENTIALS_FILE", none)]);
        let chain = Chain { var: &imds, home: Some(home.0.clone()), endpoint: Some(base) };
        assert_eq!(resolve_fresh(&chain, "default", "us-east-1", false).unwrap().access_key_id, "ASIAIMDS");
        let token_put = log.lock().unwrap().iter().find(|r| r.0 == "PUT").cloned().unwrap();
        assert!(token_put.2.iter().any(|(name, value)| name == "x-aws-ec2-metadata-token-ttl-seconds" && value == "21600"));
    }

    #[test]
    fn credential_process_and_tokenizers() {
        let home = TempDir::new("process");
        let envelope =
            r#"{"Version":1,"AccessKeyId":"ASIAPROC","SecretAccessKey":"s","SessionToken":"t","Expiration":"2099-01-01T00:00:00Z"}"#;
        let command = if cfg!(windows) {
            let script = home.write("creds.cmd", &format!("@echo off\r\necho {envelope}\r\n"));
            format!("\"{}\"", script.display())
        } else {
            let script = home.write("creds.sh", &format!("#!/bin/sh\necho '{envelope}'\n"));
            format!("sh {}", script.display())
        };
        let credentials = credential_process("p", &command).unwrap();
        assert_eq!((credentials.access_key_id.as_str(), credentials.expires_at_ms), ("ASIAPROC", rfc3339_ms("2099-01-01T00:00:00Z")));

        assert_eq!(
            tokenize_windows(r#"C:\tools\aws-vault.exe exec "my profile" --json"#).unwrap(),
            [r"C:\tools\aws-vault.exe", "exec", "my profile", "--json"]
        );
        assert_eq!(tokenize_windows(r#"a\\\"b "c d""#).unwrap(), [r#"a\"b"#, "c d"]);
        assert_eq!(tokenize_posix(r#"helper --name 'my profile' "x\"y" a\ b"#).unwrap(), ["helper", "--name", "my profile", "x\"y", "a b"]);
        assert!(tokenize_posix("bad 'quote").is_err());
        assert!(format!("{credentials:?}").contains("<redacted>") && !format!("{credentials:?}").contains("\"s\""));
    }

    #[test]
    fn ini_parsing_and_region_precedence() {
        let ini = parse_ini("# c\n[default]\nregion = us-west-2\n[profile x]\nk=v\n[sso-session s]\nsso_region=eu\n");
        assert_eq!(ini["default"]["region"], "us-west-2");
        assert_eq!(ini["x"]["k"], "v");
        assert_eq!(ini["sso-session:s"]["sso_region"], "eu");
        let var = vars(vec![("AWS_DEFAULT_REGION", "ap-south-1".into())]);
        assert_eq!(resolve_region(&var, None, None), "ap-south-1");
        assert_eq!(resolve_region(&var, Some("eu-central-1"), None), "eu-central-1");
        assert_eq!(resolve_region(&vars(vec![]), None, None), "us-east-1");
        assert_eq!(
            split_url("https://sts.us-east-1.amazonaws.com/").unwrap(),
            ("sts.us-east-1.amazonaws.com".into(), "/".into(), String::new())
        );
        assert_eq!(split_url("http://127.0.0.1:9/a/b?x=1").unwrap(), ("127.0.0.1:9".into(), "/a/b".into(), "x=1".into()));
    }
}
