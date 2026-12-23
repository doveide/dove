//! What the Providers page (and the first run) run off the UI thread: a
//! provider's login, by its catalog method, and a key's check.
//!
//! Test instances run scripted ones instead: `dev-logins` builds under
//! `DOVE_AUTOMATION=1` with `DOVE_DEV_LOGINS=1` (release builds never), so
//! automation shows every state of a sign-in without an account or the
//! network. A browser login opens a page that never answers (Cancel ends
//! it), a device login shows `WDJB-MJHT`, a login of its own asks its
//! question first, and a key containing `bad` is refused while any other
//! lists 12 models. Nothing is stored by a scripted login.

use dove_llm::{AuthStore, LoginUi, auth::check_key};

use super::roster::Method;

/// Run `provider`'s login `method` (its index in the catalog entry).
pub(crate) fn login(auth: &AuthStore, provider: &str, index: usize, method: &Method, ui: &dyn LoginUi) -> anyhow::Result<()> {
    if dev::enabled() {
        return dev::login(provider, method, ui);
    }
    auth.login(provider, index, ui)
}

/// Check `key` for `provider`: `Ok(Some(n))` when it lists `n` models.
pub(crate) fn check(provider: &str, base_url: &str, key: &str) -> anyhow::Result<Option<usize>> {
    if dev::enabled() {
        return dev::check(key);
    }
    check_key(provider, base_url, key)
}

#[cfg(feature = "dev-logins")]
mod dev {
    use std::time::Duration;

    use dove_llm::{
        LoginUi,
        auth::{DeviceCode, LoginPrompt},
    };

    use super::Method;

    /// A device code expires (providers give 10–15 minutes).
    const CODE_LIFETIME: Duration = Duration::from_secs(600);
    /// How often a scripted device login looks for a cancel, as the device
    /// engine polls.
    const POLL: Duration = Duration::from_millis(250);

    pub(super) fn enabled() -> bool {
        let on = |name: &str| std::env::var_os(name).is_some_and(|value| value == "1");
        on("DOVE_AUTOMATION") && on("DOVE_DEV_LOGINS")
    }

    pub(super) fn login(provider: &str, method: &Method, ui: &dyn LoginUi) -> anyhow::Result<()> {
        match method {
            Method::Browser => browser(provider, ui),
            Method::Device => device(ui),
            Method::Hook => {
                let (message, placeholder) = question(provider);
                let answer = ui
                    .prompt(&LoginPrompt {
                        message: message.into(),
                        placeholder: Some(placeholder.into()),
                        allow_empty: true,
                        ..LoginPrompt::default()
                    })
                    .ok_or_else(|| anyhow::anyhow!("login cancelled"))?;
                log::info!("dev login: {provider} answered {} characters", answer.len());
                device(ui)
            }
            Method::Key(_) | Method::Environment => anyhow::bail!("{provider} has no login to run"),
        }
    }

    fn browser(provider: &str, ui: &dyn LoginUi) -> anyhow::Result<()> {
        ui.open_url(&format!("https://login.example.invalid/{provider}/authorize?response_type=code"));
        match ui.prompt_paste("If the browser can't reach dove, paste the redirect URL here") {
            Some(_) => anyhow::bail!("this test instance doesn't sign in"),
            None => anyhow::bail!("login cancelled"),
        }
    }

    fn device(ui: &dyn LoginUi) -> anyhow::Result<()> {
        ui.progress("Requesting a code…");
        ui.device_code(&DeviceCode {
            user_code: "WDJB-MJHT".into(),
            verification_uri: "https://github.com/login/device".into(),
            expires_in_secs: Some(CODE_LIFETIME.as_secs()),
            ..DeviceCode::default()
        });
        ui.progress("Waiting for you to enter the code");
        let started = std::time::Instant::now();
        while started.elapsed() < CODE_LIFETIME {
            if ui.cancelled() {
                anyhow::bail!("login cancelled");
            }
            std::thread::sleep(POLL);
        }
        anyhow::bail!("the code expired")
    }

    /// What a login of its own asks first, as the real hooks do.
    fn question(provider: &str) -> (&'static str, &'static str) {
        match provider {
            "github-copilot" => ("GitHub Enterprise URL or domain (leave empty for github.com)", "company.ghe.com"),
            "snowflake" => ("Your Snowflake account URL", "https://<account>.snowflakecomputing.com"),
            "cloudflare-ai-gateway" | "cloudflare-workers-ai" => ("Your Cloudflare account ID", "0123456789abcdef"),
            _ => ("Anything this sign-in needs first", ""),
        }
    }

    pub(super) fn check(key: &str) -> anyhow::Result<Option<usize>> {
        std::thread::sleep(Duration::from_millis(300));
        if key.contains("bad") {
            return Err(dove_llm::auth::api_key::ValidationError { status: Some(401), message: "the key was refused (401)".into() }.into());
        }
        Ok(Some(12))
    }
}

#[cfg(not(feature = "dev-logins"))]
mod dev {
    use dove_llm::LoginUi;

    use super::Method;

    pub(super) fn enabled() -> bool {
        false
    }

    pub(super) fn login(_: &str, _: &Method, _: &dyn LoginUi) -> anyhow::Result<()> {
        unreachable!("scripted logins are only in dev-logins builds")
    }

    pub(super) fn check(_: &str) -> anyhow::Result<Option<usize>> {
        unreachable!("scripted key checks are only in dev-logins builds")
    }
}
