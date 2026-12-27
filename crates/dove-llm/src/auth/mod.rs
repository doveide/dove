//! Credentials: environment variables, stored API keys and OAuth logins in
//! `auth.db`, sealed with a master key kept in the OS keyring or (on Linux and
//! non-Developer-ID macOS builds) a private file beside the database.
//!
//! Resolution order for a provider: `models.yml` `apiKey`, stored OAuth
//! (refreshed 60 s before expiry), a login-saved API key, environment
//! variables (and `.env` files), any other stored API key, then keyless
//! local providers.

pub mod anthropic;
pub mod api_key;
pub mod check;
pub mod common;
pub mod device;
pub mod engine;
pub mod env;
pub mod hooks;
pub mod mcp;
pub mod oauth;
pub mod oauth_code;
pub mod openai_codex;
pub mod refresh;
pub mod relay;
pub mod store;

pub use check::{check_key, key_refused, server_models};
pub use store::{AuthStore, mask_key};

use crate::types::{ErrorClass, ResolvedAuth};

/// The kind of a stored credential: `oauth` or `api_key` in `auth.db`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialType {
    OAuth,
    ApiKey,
}

impl CredentialType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OAuth => "oauth",
            Self::ApiKey => "api_key",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "oauth" => Some(Self::OAuth),
            "api_key" => Some(Self::ApiKey),
            _ => None,
        }
    }
}

/// What a login produced: an OAuth login to store and refresh, or an API
/// key (pasted, minted from a login, or a provider's sign-in that hands
/// back a key).
#[derive(Clone, PartialEq)]
pub enum LoginOutcome {
    OAuth(oauth::OAuthCredentials),
    ApiKey(String),
}

/// Keys never reach logs.
impl std::fmt::Debug for LoginOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OAuth(credentials) => f.debug_tuple("OAuth").field(credentials).finish(),
            Self::ApiKey(_) => f.write_str("ApiKey(<redacted>)"),
        }
    }
}

/// A device-code login's code (RFC 8628), for [`LoginUi::device_code`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceCode {
    pub user_code: String,
    pub verification_uri: String,
    /// The URI with the code filled in, when the provider gives one.
    pub verification_uri_complete: Option<String>,
    /// How long the code is good for.
    pub expires_in_secs: Option<u64>,
}

/// A question a login asks, for [`LoginUi::prompt`] (an API key, an
/// Enterprise domain, an account URL).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoginPrompt {
    pub message: String,
    pub placeholder: Option<String>,
    /// Mask the answer (keys, tokens).
    pub secret: bool,
    /// An empty answer is an answer, not a cancel.
    pub allow_empty: bool,
}

/// The provider stopped accepting `provider`'s sign-in (a 401 disabled it)
/// and it can't be refreshed: the user has to sign in again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginRevoked {
    pub provider: String,
}

impl std::fmt::Display for LoginRevoked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.provider == hooks::muse_code::PROVIDER {
            return f.write_str(hooks::muse_code::REVOKED);
        }
        let name = crate::catalog::spec::provider(&self.provider).map_or(self.provider.as_str(), |spec| spec.name.as_str());
        write!(f, "{name} no longer accepts your sign-in. Sign in again in Settings › Providers.")
    }
}

impl std::error::Error for LoginRevoked {}

pub trait CredentialSource: Send + Sync {
    /// The credential to use for `provider`, refreshed first if it is about
    /// to expire. `None` when there is none.
    fn resolve(&self, provider: &str) -> anyhow::Result<Option<ResolvedAuth>>;

    /// A request with `credential_id` failed with `class` (a 401 refreshes
    /// or disables it).
    fn report_failure(&self, credential_id: i64, class: ErrorClass);

    /// Whether `provider` has any credential (or needs none). Presence only:
    /// no refresh, no command, no network, so model lists can call it freely.
    fn has_credential(&self, provider: &str) -> bool {
        matches!(self.resolve(provider), Ok(Some(_)))
    }
}

/// The UI a login drives. [`AuthStore::login`] calls `prompt_paste` on a
/// second thread while it waits for the browser callback, hence `Sync`.
pub trait LoginUi: Sync {
    /// Show the authorization URL and open it in the browser.
    fn open_url(&self, url: &str);
    /// Ask the user to paste the redirect URL or code; `None` cancels.
    fn prompt_paste(&self, message: &str) -> Option<String>;
    /// The login finished another way (the browser callback arrived, or it
    /// timed out): close a pending `prompt_paste`, which should then return
    /// `None`. A login only returns once `prompt_paste` has.
    fn dismiss_prompt(&self) {}
    /// Show a device-code login's code and open its verification page.
    fn device_code(&self, code: &DeviceCode) {
        self.open_url(code.verification_uri_complete.as_deref().unwrap_or(&code.verification_uri));
    }
    /// Ask a login's question (an API key, a domain, an account URL);
    /// `None` cancels.
    fn prompt(&self, prompt: &LoginPrompt) -> Option<String> {
        self.prompt_paste(&prompt.message)
    }
    /// A line of progress ("Validating API key...").
    fn progress(&self, _message: &str) {}
    /// The user cancelled; polling logins stop.
    fn cancelled(&self) -> bool {
        false
    }
}
