//! LLM access for dove's own agent runtime: one blocking streaming provider
//! per wire API, the model catalog with pricing, and credentials.
//!
//! - [`types`]: the shared contract (messages, models, stream events).
//! - [`providers`]: [`Provider`] implementations and the [`Providers`] registry.
//! - [`sse`] / [`http`]: SSE framing, the shared HTTP agent, retries, error classes.
//! - [`catalog`]: the model [`Catalog`] and cost math ([`price`]).
//! - [`auth`]: [`CredentialSource`], the encrypted [`AuthStore`], OAuth logins.
//! - [`search`]: web search on the provider's servers or a search API ([`SearchAnswer`]).

pub mod auth;
pub mod catalog;
pub mod http;
pub mod providers;
pub mod search;
pub mod sse;
pub mod types;

pub use auth::{AuthStore, CredentialSource, DeviceCode, LoginOutcome, LoginPrompt, LoginUi};
pub use catalog::{Catalog, price};
pub use http::{FailureKind, classify_error, failure_kind, is_refusal};
pub use providers::{
    Provider, Providers,
    deepseek_dsml::{is_dsml_leak_target, remove_dsml_leak},
    effort_opens_prompt,
    loop_guard::is_loop_error,
    prompt_cache_outlives_pauses,
};
pub use search::{SearchAnswer, Source};
pub use types::*;
