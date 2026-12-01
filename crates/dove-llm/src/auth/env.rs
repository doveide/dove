//! Credentials from environment variables and `.env` files.
//!
//! Order: the process environment, then `.env` files for keys still unset.
//! dove reads `<agent_dir>/.env`, the config root's `.env` (the agent
//! directory's parent) and `~/.env`.

use std::{collections::HashMap, path::Path};

use crate::{catalog::spec, types::AuthKind};

/// Environment variables for `provider` from the catalog, first set wins:
/// its OAuth-token variables (`XAI_OAUTH_TOKEN`), then its API-key
/// variables (`XAI_API_KEY`).
fn vars(provider: &str) -> impl Iterator<Item = (&'static str, AuthKind)> {
    let spec = spec::provider(provider);
    let oauth = spec.into_iter().flat_map(|spec| spec.oauth_token_env.iter()).map(|name| (name.as_str(), AuthKind::OAuth));
    let keys = spec
        .into_iter()
        .flat_map(|spec| spec.env.iter().filter(|name| !spec.oauth_token_env.contains(name)))
        .map(|name| (name.as_str(), AuthKind::ApiKey));
    oauth.chain(keys)
}

/// The environment variable names that authenticate `provider`.
pub fn provider_vars(provider: &str) -> impl Iterator<Item = &'static str> {
    vars(provider).map(|(name, _)| name)
}

/// The process environment over `.env` files read once.
#[derive(Clone, Debug, Default)]
pub struct DotEnv {
    files: Vec<HashMap<String, String>>,
}

impl DotEnv {
    /// Read `<agent_dir>/.env`, `<agent_dir>/../.env` and `~/.env`, the
    /// ones that exist.
    pub fn load(agent_dir: &Path) -> Self {
        let mut paths = vec![agent_dir.join(".env")];
        if let Some(root) = agent_dir.parent() {
            paths.push(root.join(".env"));
        }
        if let Some(home) = dove_home::home_dir() {
            paths.push(home.join(".env"));
        }
        paths.dedup();
        let files = paths.iter().filter_map(|path| std::fs::read_to_string(path).ok()).map(|text| parse(&text)).collect();
        Self { files }
    }

    /// `name` from the process environment, else the first `.env` file that
    /// sets it. Empty values count as unset.
    pub fn var(&self, name: &str) -> Option<String> {
        std::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| self.files.iter().find_map(|file| file.get(name).filter(|value| !value.is_empty()).cloned()))
    }

    /// Whether any variable for `provider` is set.
    pub fn has_credential(&self, provider: &str) -> bool {
        provider_vars(provider).any(|name| self.var(name).is_some())
    }

    /// The first set variable for `provider`, and whether it's an OAuth token.
    pub fn credential(&self, provider: &str) -> Option<(AuthKind, String)> {
        vars(provider).find_map(|(name, kind)| Some((kind, self.var(name)?)))
    }
}

/// `KEY=value` lines; `export `, quotes and `#` comments handled.
fn parse(text: &str) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let value = value.trim();
        let value = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => match value[1..].find(quote) {
                Some(end) => value[1..=end].to_owned(),
                None => value[1..].to_owned(),
            },
            _ => value.split(" #").next().unwrap_or(value).trim_end().to_owned(),
        };
        vars.insert(key.to_owned(), value);
    }
    vars
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dotenv_lines() {
        let vars = parse(
            "# comment\nexport A=1\nB = \"two words\" \nC='x#y'\nD=plain # trailing\nbad line\n-E=1\nF=\n",
        );
        assert_eq!(vars["A"], "1");
        assert_eq!(vars["B"], "two words");
        assert_eq!(vars["C"], "x#y");
        assert_eq!(vars["D"], "plain");
        assert_eq!(vars["F"], "");
        assert!(!vars.contains_key("-E"));
    }

    #[test]
    fn files_fill_unset_vars_in_order_and_oauth_wins() {
        let env = DotEnv {
            files: vec![
                parse("ANTHROPIC_API_KEY=from-agent-dir\n"),
                parse("ANTHROPIC_API_KEY=from-home\nANTHROPIC_OAUTH_TOKEN=oauth-token\n"),
            ],
        };
        // The process environment of the test run may set these; only
        // assert when it doesn't.
        if std::env::var_os("ANTHROPIC_OAUTH_TOKEN").is_none() && std::env::var_os("ANTHROPIC_API_KEY").is_none() {
            assert_eq!(env.var("ANTHROPIC_API_KEY").as_deref(), Some("from-agent-dir"));
            assert_eq!(env.credential("anthropic"), Some((AuthKind::OAuth, "oauth-token".to_owned())));
            assert_eq!(env.credential("anthropic-api"), Some((AuthKind::ApiKey, "from-agent-dir".to_owned())));
            let key_only = DotEnv { files: vec![parse("ANTHROPIC_API_KEY=only-a-key\n")] };
            // Without a subscription token the key still serves the subscription's
            // provider, as before the split.
            assert_eq!(key_only.credential("anthropic"), Some((AuthKind::ApiKey, "only-a-key".to_owned())));
            assert_eq!(key_only.credential("anthropic-api"), Some((AuthKind::ApiKey, "only-a-key".to_owned())));
        }
        // The subscription reads its token first, then the key; the API its key.
        assert_eq!(provider_vars("anthropic").collect::<Vec<_>>(), vec!["ANTHROPIC_OAUTH_TOKEN", "ANTHROPIC_API_KEY"]);
        assert_eq!(provider_vars("anthropic-api").collect::<Vec<_>>(), vec!["ANTHROPIC_API_KEY"]);
        assert!(env.credential("unknown-provider").is_none());
        assert_eq!(provider_vars("openai-codex").collect::<Vec<_>>(), vec!["OPENAI_CODEX_OAUTH_TOKEN"]);
        assert_eq!(provider_vars("xai-oauth").collect::<Vec<_>>(), vec!["XAI_OAUTH_TOKEN", "XAI_API_KEY"]);
        assert_eq!(provider_vars("coralbricks").collect::<Vec<_>>(), vec!["CORAL_API_KEY", "CORALBRICKS_API_KEY"]);
    }
}
