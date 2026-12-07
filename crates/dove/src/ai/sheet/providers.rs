//! Signing in to a provider: the catalog's providers and how each signs in
//! ([`roster`]), and running a login ([`flows`]). Settings › AI and models
//! and the first run draw them.

pub(crate) mod flows;
pub(crate) mod roster;

pub(crate) use self::flows::login as run_login;
