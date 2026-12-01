//! Login engines: one per catalog login kind (`api-key`, `oauth-code`,
//! `device-code`), driven by the provider's [`Login`] spec, plus `custom`
//! logins run by name through [`hooks`]. Refresh dispatches the same way:
//! `request` refreshes run the registered refresh engine, `hook` refreshes a
//! named hook.

use anyhow::bail;

use super::{
    LoginOutcome, api_key, device,
    oauth_code::OAuthCodeEngine,
    hooks::{self, Env, LoginContext},
    oauth::OAuthCredentials,
    refresh,
};
use crate::catalog::spec::{Login, ProviderSpec, Refresh, RequestRefresh};

/// Runs one kind of login from its spec.
pub(crate) trait Engine: Sync {
    /// Sign in with `login` (one of `cx.provider.auth`).
    fn login(&self, cx: &LoginContext<'_>, login: &Login) -> anyhow::Result<LoginOutcome>;
}

/// Runs a `refresh { token … }` grant.
pub(crate) trait RefreshEngine: Sync {
    fn refresh(
        &self,
        provider: &ProviderSpec,
        rule: &RequestRefresh,
        stored: &OAuthCredentials,
        env: Env<'_>,
    ) -> anyhow::Result<OAuthCredentials>;
}

/// Engines by login kind.
const ENGINES: &[(&str, &dyn Engine)] = &[
    ("api-key", &api_key::ApiKeyEngine),
    ("device-code", &device::DeviceEngine),
    ("oauth-code", &OAuthCodeEngine),
];

/// The `request` refresh engine.
const REFRESH_ENGINE: Option<&dyn RefreshEngine> = Some(&refresh::RequestRefreshEngine);

/// Run `provider`'s login number `method`.
pub(crate) fn login(cx: &LoginContext<'_>, method: usize) -> anyhow::Result<LoginOutcome> {
    let provider = cx.provider;
    let Some(login) = provider.auth.get(method) else {
        bail!("{} has no sign-in method {method}", provider.name);
    };
    if let Some(reason) = &provider.disabled {
        bail!("{} is turned off: {reason}", provider.name);
    }
    if let Login::Custom { hook } = login {
        return hooks::login(hook)?(cx);
    }
    let kind = login.kind();
    let Some((_, engine)) = ENGINES.iter().find(|(id, _)| *id == kind) else {
        bail!("this build of dove can't run {kind} logins ({})", provider.name);
    };
    engine.login(cx, login)
}

/// Refresh `stored` by `provider`'s refresh rule.
pub(crate) fn refresh(provider: &ProviderSpec, stored: &OAuthCredentials, env: Env<'_>) -> anyhow::Result<OAuthCredentials> {
    match &provider.refresh {
        None | Some(Refresh::None) => bail!("the {} login can't be refreshed; sign in again", provider.name),
        Some(Refresh::Hook { hook }) => hooks::refresh(hook)?(provider, stored, env),
        Some(Refresh::Request(rule)) => match REFRESH_ENGINE {
            Some(engine) => engine.refresh(provider, rule, stored, env),
            None => bail!("this build of dove can't refresh the {} login; sign in again", provider.name),
        },
    }
}
