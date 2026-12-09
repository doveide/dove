//! The Claude and ChatGPT identity steps as named after-exchange hooks
//! (`anthropic-identity`, `openai-codex-profile`), so their catalog
//! `oauth-code` rules run on the generic engine too.

use crate::{
    auth::{
        anthropic,
        oauth::{OAuthCredentials, Phase},
        openai_codex,
    },
    types::Json,
};

/// `after-exchange hook="anthropic-identity"`.
pub(crate) fn anthropic_identity(
    credentials: &mut OAuthCredentials,
    _raw: &Json,
    phase: Phase,
    _stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    anthropic::identity_hook(credentials, phase, anthropic::BOOTSTRAP_URL);
    Ok(())
}

/// `after-exchange hook="openai-codex-profile"`.
pub(crate) fn openai_codex_profile(
    credentials: &mut OAuthCredentials,
    raw: &Json,
    phase: Phase,
    stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    openai_codex::profile_hook(credentials, raw, phase, stored)
}
