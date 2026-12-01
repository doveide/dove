//! The Agents step's card: Flock, where it stands and whether a click
//! signs it in.

use dove_agents::{AgentInfo, InstallState};
use gpui_kit::SharedString;

/// Where Flock stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardState {
    /// As far as dove can tell, signed in.
    Ready,
    /// No credential found.
    SignIn,
    /// Can't run here, with why.
    Unavailable(SharedString),
}

#[derive(Clone, Debug)]
pub struct Card {
    pub name: SharedString,
    pub version: Option<SharedString>,
    pub signed_in: Option<bool>,
    pub state: CardState,
}

impl Card {
    /// Flock's card from the agent store's entry.
    pub fn new(flock: &AgentInfo) -> Self {
        let state = match (&flock.install, flock.signed_in) {
            (_, Some(false)) => CardState::SignIn,
            (_, Some(true)) => CardState::Ready,
            (InstallState::Unavailable(reason), None) => CardState::Unavailable(SharedString::from(reason.to_string())),
            (InstallState::Installed, None) => CardState::Ready,
        };
        Card {
            name: flock.name.to_string().into(),
            version: flock.version.as_ref().map(|version| version.to_string().into()),
            signed_in: flock.signed_in,
            state,
        }
    }

    /// The line under the name as one line: the version (major and minor)
    /// and where Flock stands. "2.1 · signed in", "1.0 · sign in". The
    /// card draws [`Self::subtitle_parts`].
    #[cfg(test)]
    pub fn subtitle(&self) -> SharedString {
        match self.subtitle_parts() {
            (Some(version), word) => format!("{version} · {word}").into(),
            (None, word) => word,
        }
    }

    /// The version and the state, so a narrow card can break the line
    /// between them.
    pub fn subtitle_parts(&self) -> (Option<SharedString>, SharedString) {
        let version = self.version.as_deref().map(|version| SharedString::from(short_version(version)));
        match &self.state {
            CardState::Ready if self.signed_in == Some(true) => (version, "signed in".into()),
            CardState::Ready => (None, version.unwrap_or_else(|| "ready".into())),
            CardState::SignIn => (version, "sign in".into()),
            CardState::Unavailable(reason) => (None, reason.clone()),
        }
    }
}

/// A version cut to major and minor for a card ("18.11.0" → "18.11",
/// "v2.1.299-beta" → "v2.1"); the card's tooltip has all of it.
pub fn short_version(version: &str) -> String {
    let (prefix, rest) = match version.strip_prefix('v') {
        Some(rest) => ("v", rest),
        None => ("", version),
    };
    let core = rest.split(['-', '+', ' ']).next().unwrap_or(rest);
    let parts: Vec<&str> = core.split('.').take(2).collect();
    format!("{prefix}{}", parts.join("."))
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn flock(install: InstallState, signed_in: Option<bool>) -> AgentInfo {
        AgentInfo { name: "Flock".into(), description: "".into(), version: Some("14.2".into()), install, signed_in }
    }

    #[test]
    fn a_signed_in_flock_is_ready() {
        let card = Card::new(&flock(InstallState::Installed, Some(true)));
        assert_eq!(card.state, CardState::Ready);
        assert_eq!(card.subtitle().as_ref(), "14.2 · signed in");
        let unknown = Card::new(&flock(InstallState::Installed, None));
        assert_eq!(unknown.state, CardState::Ready);
        assert_eq!(unknown.subtitle().as_ref(), "14.2");
    }

    #[test]
    fn flock_without_a_provider_asks_to_sign_in() {
        let card = Card::new(&flock(InstallState::Unavailable("Sign in or add an API key".into()), Some(false)));
        assert_eq!(card.state, CardState::SignIn);
        assert_eq!(card.subtitle().as_ref(), "14.2 · sign in");
        let broken = Card::new(&flock(InstallState::Unavailable("no configuration directory".into()), None));
        assert_eq!(broken.state, CardState::Unavailable("no configuration directory".into()));
        assert_eq!(broken.subtitle().as_ref(), "no configuration directory");
    }

    #[test]
    fn versions_shorten_to_major_and_minor() {
        assert_eq!(short_version("18.11.0"), "18.11");
        assert_eq!(short_version("v14.2"), "v14.2");
        assert_eq!(short_version("v2.1.299-beta.1"), "v2.1");
        assert_eq!(short_version("0.62"), "0.62");
        assert_eq!(short_version("7"), "7");
    }
}
