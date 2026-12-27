//! `auth.db` in the agent directory, in an `auth_credentials` table, with
//! each row's `data` sealed by ChaCha20-Poly1305 under a 32-byte master key.
//! On Windows and Developer ID–signed macOS builds that key lives in the OS
//! keyring (Credential Manager, the Keychain); on Linux and non-Developer-ID
//! macOS builds (self-signed releases, `make install`, `cargo run`) it lives
//! in a private `auth.key` beside `auth.db`, avoiding Linux's volatile
//! keyutils and macOS Keychain prompts after every rebuild or update. Backups
//! containing both files must be treated as credentials.
//!
//! Only the key lives in the keyring: Credential Manager caps a secret at
//! 2 560 bytes, too small for ChatGPT's JWT bundles (checked by
//! `credential_manager_caps_secrets_at_2560_bytes`).

use std::{
    fs::{File, OpenOptions, TryLockError},
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError, RwLock},
    time::{Duration, Instant},
};

use anyhow::{Context as _, anyhow};
use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use rand::RngCore as _;
use rusqlite::{Connection, OptionalExtension as _, params};
use sha2::{Digest as _, Sha256};

use super::{
    CredentialSource, CredentialType, LoginOutcome, LoginUi, anthropic, api_key, engine,
    env::DotEnv,
    hooks::{self, LoginContext},
    mcp,
    oauth::{OAuthCredentials, TokenError, now_ms},
    openai_codex,
};
use crate::{
    catalog::{
        discovery,
        models_yml::{AuthMode, ModelsConfig},
        spec::{self, Login, ProviderSpec, Refresh},
    },
    types::{AuthKind, ErrorClass, Json, ResolvedAuth},
};

const KEYRING_SERVICE: &str = "dove";
const KEYRING_USER: &str = "auth-master-key";
const NONCE_LEN: usize = 12;
/// A credential rejected this soon after it was written isn't refreshed
/// again; it's disabled.
const REJECTED_AFTER_WRITE_SECS: i64 = 60;
/// Locked by the process that is refreshing a login, beside `auth.db`.
const REFRESH_LOCK_FILE: &str = "auth.refresh.lock";
/// How long to wait for another process's refresh: longer than one request
/// to a token endpoint may take (30 s).
const REFRESH_WAIT: Duration = Duration::from_secs(45);
const REFRESH_POLL: Duration = Duration::from_millis(50);
/// `PRAGMA user_version` of `auth.db` once Anthropic API keys moved from
/// the Claude subscription (`anthropic`) to `anthropic-api`.
const VERSION_ANTHROPIC_API: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS auth_credentials (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    provider TEXT NOT NULL,
    credential_type TEXT NOT NULL,
    data BLOB NOT NULL,
    disabled_cause TEXT DEFAULT NULL,
    identity_key TEXT DEFAULT NULL,
    created_at INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER)),
    updated_at INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER))
);
CREATE INDEX IF NOT EXISTS idx_auth_credentials_provider ON auth_credentials(provider);
";

pub struct AuthStore {
    db: Mutex<Connection>,
    cipher: ChaCha20Poly1305,
    /// `models.yml`'s keys and `auth` modes, re-read by [`Self::reload_config`].
    config: RwLock<ModelsConfig>,
    agent_dir: PathBuf,
    /// Where `auth.db` is: `agent_dir`, but for a [`Self::open_saved`] store.
    login_dir: PathBuf,
    /// Opened with [`Self::open_saved`]: another dove's logins, which this
    /// store renews but never adds, removes or disables.
    borrowed: bool,
    dotenv: DotEnv,
    recovery_notice: Option<&'static str>,
    /// Catalog entries a test adds (a provider whose login points at a mock
    /// server), looked up before the bundled catalog.
    #[cfg(test)]
    test_specs: Vec<ProviderSpec>,
    /// Single-flights refreshes in this process ([`Self::refreshing`]).
    refresh_lock: Mutex<()>,
}

/// Held while a login is refreshed: no other thread, and no other process
/// that shares the store, refreshes one meanwhile. The file unlocks as it
/// closes, also when its process dies.
struct Refreshing<'a> {
    _process: Option<File>,
    _thread: MutexGuard<'a, ()>,
}

/// A decrypted row.
struct Row {
    id: i64,
    provider: String,
    kind: CredentialType,
    data: Json,
    updated_at: i64,
}

/// `provider` and the login's identity, hashed: one row per identity.
fn identity_key(provider: &str, credentials: &OAuthCredentials) -> Option<String> {
    credentials
        .identity()
        .map(|identity| Sha256::digest(format!("{provider}\n{identity}").as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The provider id `provider`'s credentials are stored under (`store_as`).
fn credential_provider(provider: &str) -> &str {
    spec::provider(provider).map_or(provider, ProviderSpec::credential_provider)
}

fn refreshes(spec: &&ProviderSpec) -> bool {
    matches!(spec.refresh, Some(Refresh::Hook { .. } | Refresh::Request(_)))
}

/// A row as read, still sealed.
struct RawRow {
    id: i64,
    provider: String,
    kind: String,
    sealed: Vec<u8>,
    updated_at: i64,
}

impl AuthStore {
    pub fn open(agent_dir: &Path) -> anyhow::Result<Self> {
        if dove_os::secrets::keyring_keeps() {
            Self::open_with_keyring(
                agent_dir,
                || read_keyring_key(KEYRING_SERVICE, KEYRING_USER),
                |key| write_keyring_key(KEYRING_SERVICE, KEYRING_USER, key),
            )
        } else {
            Self::open_with_key_file(agent_dir, || legacy_master_key(KEYRING_SERVICE, KEYRING_USER))
        }
    }

    /// [`Self::open`] for a test instance (`DOVE_AUTOMATION=1`): the master
    /// key lives in `auth.key` in `agent_dir`, never in the OS keyring.
    pub fn open_isolated(agent_dir: &Path) -> anyhow::Result<Self> {
        let key = file_master_key(agent_dir)?;
        Self::open_with_key(agent_dir, &key)
    }

    /// The logins dove saved in `saved_dir`, for a run whose own
    /// `agent_dir` (a test's profile or `DOVE_HOME`) has none. Everything
    /// else, `models.yml` and `.env` included, is `agent_dir`'s. Nothing is
    /// created, migrated or archived in `saved_dir`: without a login this
    /// build can read there, opening fails.
    pub fn open_saved(agent_dir: &Path, saved_dir: &Path) -> anyhow::Result<Self> {
        Self::open_saved_with(agent_dir, saved_dir, || read_keyring_key(KEYRING_SERVICE, KEYRING_USER))
    }

    fn open_saved_with(
        agent_dir: &Path,
        saved_dir: &Path,
        read_keyring: impl FnOnce() -> anyhow::Result<Option<[u8; 32]>>,
    ) -> anyhow::Result<Self> {
        const NONE: &str = "dove has no saved sign-ins on this computer; sign in under Settings › Providers first";
        let path = saved_dir.join("auth.db");
        anyhow::ensure!(path.is_file(), NONE);
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(&path, flags).with_context(|| format!("opening {}", path.display()))?;
        db.busy_timeout(Duration::from_secs(5))?;
        anyhow::ensure!(database_has_credentials(&db)?, NONE);
        let key = match read_key_file(saved_dir)? {
            Some(key) => Some(key),
            None => read_keyring()?,
        };
        let key = key.context("the key of dove's saved sign-ins isn't on this computer")?;
        anyhow::ensure!(unlocks_database(&db, &key)?, "this build can't read dove's saved sign-ins");
        Ok(Self { login_dir: saved_dir.to_owned(), borrowed: true, ..Self::new(agent_dir, db, &key) })
    }

    /// Notice for the current launch if unreadable saved sign-ins were archived.
    pub fn recovery_notice(&self) -> Option<&'static str> {
        self.recovery_notice
    }

    /// [`Self::open`] where the OS keyring keeps the key
    /// ([`dove_os::secrets::keyring_keeps`]). If a previous non-Developer-ID
    /// build left `auth.key` beside `auth.db`, migrate that key into the OS
    /// keyring before removing the file so saved sign-ins survive the upgrade.
    fn open_with_keyring(
        agent_dir: &Path,
        read_keyring: impl FnOnce() -> anyhow::Result<Option<[u8; 32]>>,
        write_keyring: impl FnOnce(&[u8; 32]) -> anyhow::Result<()>,
    ) -> anyhow::Result<Self> {
        let mut db = open_database(agent_dir)?;
        let key = keyring_master_key(agent_dir, &mut db, read_keyring, write_keyring)?;
        Self::from_db(agent_dir, db, &key, None)
    }

    /// [`Self::open`] where the OS keyring doesn't keep the key
    /// ([`dove_os::secrets::keyring_keeps`]): it is in `auth.key`.
    fn open_with_key_file(agent_dir: &Path, legacy_key: impl FnOnce() -> anyhow::Result<Option<[u8; 32]>>) -> anyhow::Result<Self> {
        let mut db = open_database(agent_dir)?;
        let (key, notice) = key_file_master_key(agent_dir, &mut db, legacy_key)?;
        Self::from_db(agent_dir, db, &key, notice)
    }

    fn open_with_key(agent_dir: &Path, key: &[u8; 32]) -> anyhow::Result<Self> {
        Self::from_db(agent_dir, open_database(agent_dir)?, key, None)
    }

    fn from_db(agent_dir: &Path, mut db: Connection, key: &[u8; 32], recovery_notice: Option<&'static str>) -> anyhow::Result<Self> {
        let path = agent_dir.join("auth.db");
        db.pragma_update(None, "journal_mode", "WAL")?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA).with_context(|| format!("creating the schema of {}", path.display()))?;
        for column in ["source", "source_key"] {
            let present = tx.prepare("SELECT 1 FROM pragma_table_info('auth_credentials') WHERE name = ?1")?.exists([column])?;
            if !present {
                tx.execute_batch(&format!("ALTER TABLE auth_credentials ADD COLUMN {column} TEXT DEFAULT NULL"))
                    .with_context(|| format!("adding {column} to {}", path.display()))?;
            }
        }
        // Rows copied from another app's database (any `source` but dove's
        // own) hold that app's tokens, which dove must never refresh.
        tx.execute("DELETE FROM auth_credentials WHERE source IS NOT NULL AND source != 'dove'", [])
            .with_context(|| format!("dropping copied logins from {}", path.display()))?;
        tx.commit()?;
        let store = Self { recovery_notice, ..Self::new(agent_dir, db, key) };
        if let Err(err) = store.split_anthropic_keys() {
            log::warn!("auth.db: moving Anthropic API keys to {}: {err:#}", anthropic::API_PROVIDER);
        }
        Ok(store)
    }

    fn new(agent_dir: &Path, db: Connection, key: &[u8; 32]) -> Self {
        let (config, config_error) = ModelsConfig::load(agent_dir);
        if let Some(err) = config_error {
            log::warn!("models.yml ignored for credentials: {err}");
        }
        Self {
            db: Mutex::new(db),
            cipher: ChaCha20Poly1305::new(Key::from_slice(key)),
            config: RwLock::new(config),
            agent_dir: agent_dir.to_owned(),
            login_dir: agent_dir.to_owned(),
            borrowed: false,
            dotenv: DotEnv::load(agent_dir),
            recovery_notice: None,
            #[cfg(test)]
            test_specs: Vec::new(),
            refresh_lock: Mutex::new(()),
        }
    }

    /// Before `anthropic-api`, a Console key was a second login of the
    /// Claude subscription (`anthropic`), where its sign-in shadowed it.
    /// Once per `auth.db`: every key stored there is copied to
    /// `anthropic-api` (sealed anew: the provider is part of a row's seal).
    /// Beside a subscription sign-in the key moves; as the only Claude
    /// credential it also stays, so `anthropic/…` roles and models keep
    /// running on it.
    fn split_anthropic_keys(&self) -> anyhow::Result<()> {
        let version: i64 = self.lock_db().query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version >= VERSION_ANTHROPIC_API {
            return Ok(());
        }
        let keys = self.rows(anthropic::PROVIDER, Some(CredentialType::ApiKey), true)?;
        let signed_in = !self.rows(anthropic::PROVIDER, Some(CredentialType::OAuth), true)?.is_empty();
        let key_of = |row: &Row| row.data.get("key").and_then(Json::as_str).map(str::to_owned);
        let mut present: Vec<String> =
            self.rows(anthropic::API_PROVIDER, Some(CredentialType::ApiKey), false)?.iter().filter_map(key_of).collect();
        let mut copies = Vec::new();
        for row in &keys {
            let Some(key) = key_of(row) else { continue };
            if !present.contains(&key) {
                copies.push(self.seal(anthropic::API_PROVIDER, CredentialType::ApiKey, &row.data)?);
                present.push(key);
            }
        }
        let mut db = self.lock_db();
        let tx = db.transaction()?;
        for sealed in copies {
            tx.execute(
                "INSERT INTO auth_credentials (provider, credential_type, data) VALUES (?1, 'api_key', ?2)",
                params![anthropic::API_PROVIDER, sealed],
            )?;
        }
        if signed_in {
            for row in &keys {
                tx.execute("DELETE FROM auth_credentials WHERE id = ?1", [row.id])?;
            }
        }
        tx.pragma_update(None, "user_version", VERSION_ANTHROPIC_API)?;
        tx.commit()?;
        if !keys.is_empty() {
            let kept = if signed_in { "moved" } else { "copied (kept for anthropic too)" };
            log::info!("auth.db: {} Anthropic API key(s) {kept} to {}", keys.len(), anthropic::API_PROVIDER);
        }
        Ok(())
    }

    /// Read `models.yml` again (a provider was added or changed).
    pub fn reload_config(&self) {
        let (config, config_error) = ModelsConfig::load(&self.agent_dir);
        if let Some(err) = config_error {
            log::warn!("models.yml ignored for credentials: {err}");
        }
        *self.config.write().unwrap_or_else(PoisonError::into_inner) = config;
    }

    fn config(&self) -> std::sync::RwLockReadGuard<'_, ModelsConfig> {
        self.config.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Save a login API key for `provider`, replacing the previous one.
    pub fn set_api_key(&self, provider: &str, key: &str) -> anyhow::Result<()> {
        self.ensure_own()?;
        let key = key.trim();
        anyhow::ensure!(!key.is_empty(), "the API key is empty");
        let provider = credential_provider(provider);
        let previous: Vec<i64> = self
            .rows(provider, Some(CredentialType::ApiKey), false)?
            .into_iter()
            .filter(|row| row.data.get("source").and_then(Json::as_str) == Some("login"))
            .map(|row| row.id)
            .collect();
        let data = serde_json::json!({ "key": key, "source": "login" });
        let sealed = self.seal(provider, CredentialType::ApiKey, &data)?;
        let mut db = self.lock_db();
        let tx = db.transaction()?;
        for id in previous {
            tx.execute("DELETE FROM auth_credentials WHERE id = ?1", [id])?;
        }
        tx.execute("INSERT INTO auth_credentials (provider, credential_type, data) VALUES (?1, 'api_key', ?2)", params![provider, sealed])?;
        tx.commit()?;
        Ok(())
    }

    /// Remove `provider`'s API key saved through a login form (what
    /// [`Self::set_api_key`] stores); its sign-ins and keys stored some
    /// other way stay.
    pub fn remove_api_key(&self, provider: &str) -> anyhow::Result<()> {
        self.ensure_own()?;
        let provider = credential_provider(provider);
        let saved: Vec<i64> = self
            .rows(provider, Some(CredentialType::ApiKey), false)?
            .into_iter()
            .filter(|row| row.data.get("source").and_then(Json::as_str) == Some("login"))
            .map(|row| row.id)
            .collect();
        let db = self.lock_db();
        for id in saved {
            db.execute("DELETE FROM auth_credentials WHERE id = ?1", [id])?;
        }
        Ok(())
    }

    /// Check `key` with `provider`'s probe (see [`super::check_key`]), then
    /// save it. `Ok(Some(n))`: the key listed `n` models.
    pub fn save_api_key_checked(&self, provider: &str, key: &str) -> anyhow::Result<Option<usize>> {
        let spec = spec::provider(provider).ok_or_else(|| anyhow!("dove doesn't know the provider {provider}"))?;
        let rule = spec.auth.iter().find_map(|login| match login {
            Login::ApiKey(rule) => Some(rule),
            _ => None,
        });
        let key = match rule {
            Some(rule) => api_key::normalize(rule, key)?,
            None => Some(key.trim().to_owned()).filter(|key| !key.is_empty()),
        };
        let Some(key) = key else {
            return match rule.and_then(|rule| rule.empty_fallback.as_deref()) {
                Some(fallback) => self.save_login_key(spec, fallback).map(|()| None),
                None => Err(anyhow!("the API key is empty")),
            };
        };
        let env = |name: &str| self.dotenv.var(name);
        let listed = api_key::check_provider_key(spec, &key, &env)?;
        self.set_api_key(spec.credential_provider(), &key)?;
        Ok(listed)
    }

    /// A key a login produced; an empty one (a keyless local engine's
    /// fallback) stores nothing.
    fn save_login_key(&self, spec: &ProviderSpec, key: &str) -> anyhow::Result<()> {
        if key.trim().is_empty() {
            return Ok(());
        }
        self.set_api_key(spec.credential_provider(), key)
    }

    /// `provider`'s stored API key, masked for display (`sk-or-v1-••••3f2a`):
    /// the login key resolution would use, else any stored one. `None` when
    /// no key is stored.
    pub fn key_hint(&self, provider: &str) -> anyhow::Result<Option<String>> {
        Ok(self.api_key(provider)?.map(|key| mask_key(&key)))
    }

    /// `provider`'s stored API key in full (Show, where it is listed): the
    /// one [`Self::key_hint`] masks.
    pub fn api_key(&self, provider: &str) -> anyhow::Result<Option<String>> {
        let rows = self.rows(provider, Some(CredentialType::ApiKey), true)?;
        let key_of = |row: &Row| row.data.get("key").and_then(Json::as_str).map(str::to_owned);
        Ok(rows
            .iter()
            .filter(|row| row.data.get("source").and_then(Json::as_str) == Some("login"))
            .find_map(key_of)
            .or_else(|| rows.iter().find_map(key_of)))
    }

    /// Sign in to `provider` with its sign-in method `method` (an index into
    /// the catalog entry's `auth`), and store the result under the
    /// provider's credential id (`store_as`).
    pub fn login(&self, provider: &str, method: usize, ui: &dyn LoginUi) -> anyhow::Result<()> {
        let spec = self.spec(provider).ok_or_else(|| anyhow!("dove doesn't know the provider {provider}"))?;
        let target = spec.credential_provider();
        let env = |name: &str| self.dotenv.var(name);
        match engine::login(&LoginContext { provider: spec, ui, env: &env }, method)? {
            LoginOutcome::ApiKey(key) => self.save_login_key(spec, &key),
            // A sign-in that yields a key (OpenRouter) keeps only the key.
            LoginOutcome::OAuth(credentials) if spec.result.as_deref() == Some("api-key") => self.save_login_key(spec, &credentials.access),
            LoginOutcome::OAuth(credentials) => self.save_oauth(target, &credentials).map(drop),
        }
    }

    /// Sign in to the MCP server at `server_url` (discovery, client
    /// registration, the browser PKCE flow) and store the login, replacing an
    /// older one. `challenge` is the server's `WWW-Authenticate`, if known.
    pub fn mcp_login(&self, server_url: &str, challenge: Option<&str>, ui: &dyn LoginUi) -> anyhow::Result<()> {
        let credentials = mcp::login(server_url, challenge, ui)?;
        let key = mcp::credential_key(server_url);
        self.logout(&key)?;
        self.save_oauth(&key, &credentials)?;
        Ok(())
    }

    /// The bearer token for the MCP server at `server_url`, refreshed when it
    /// expires within 60 s. `None` when there is no usable login (a refresh
    /// the server rejects disables that login).
    pub fn mcp_token(&self, server_url: &str) -> anyhow::Result<Option<String>> {
        let key = mcp::credential_key(server_url);
        for row in self.rows(&key, Some(CredentialType::OAuth), true)? {
            let Ok(credentials) = serde_json::from_value::<OAuthCredentials>(row.data) else { continue };
            if !credentials.needs_refresh(now_ms()) {
                return Ok(Some(credentials.access));
            }
            let _single_flight = self.refreshing();
            let current = self.row(row.id)?.and_then(|row| serde_json::from_value::<OAuthCredentials>(row.data).ok());
            let Some(current) = current else { continue };
            if !current.needs_refresh(now_ms()) {
                return Ok(Some(current.access));
            }
            if current.refresh.is_empty() {
                self.disable(row.id, "expired")?;
                continue;
            }
            match mcp::refresh(server_url, &current) {
                Ok(fresh) => {
                    self.update_oauth(row.id, &key, &fresh)?;
                    return Ok(Some(fresh.access));
                }
                Err(err) => match err.downcast_ref::<TokenError>() {
                    Some(rejected) if matches!(rejected.status, 400 | 401 | 403) => {
                        if let Some(renewed) = self.renewed_elsewhere(row.id, &current)? {
                            return Ok(Some(renewed.access));
                        }
                        log::warn!("the login for MCP server {server_url} was rejected on refresh ({})", rejected.status);
                        self.disable(row.id, &format!("refresh rejected ({})", rejected.status))?;
                    }
                    _ => return Err(err.context(format!("refreshing the login for {server_url}"))),
                },
            }
        }
        Ok(None)
    }

    /// The MCP server at `server_url` rejected its token: the next
    /// [`Self::mcp_token`] refreshes it (or, without a refresh token, the
    /// login is dropped).
    pub fn mcp_token_rejected(&self, server_url: &str) -> anyhow::Result<()> {
        let key = mcp::credential_key(server_url);
        for row in self.rows(&key, Some(CredentialType::OAuth), true)? {
            match serde_json::from_value::<OAuthCredentials>(row.data) {
                Ok(mut credentials) if !credentials.refresh.is_empty() && credentials.expires != 0 => {
                    credentials.expires = 0;
                    self.update_oauth(row.id, &key, &credentials)?;
                }
                _ => self.disable(row.id, "rejected by the MCP server")?,
            }
        }
        Ok(())
    }

    /// Whether a usable login for the MCP server at `server_url` is stored.
    pub fn mcp_signed_in(&self, server_url: &str) -> bool {
        self.rows(&mcp::credential_key(server_url), Some(CredentialType::OAuth), true).is_ok_and(|rows| !rows.is_empty())
    }

    /// Forget the login for the MCP server at `server_url`.
    pub fn mcp_logout(&self, server_url: &str) -> anyhow::Result<()> {
        self.logout(&mcp::credential_key(server_url))
    }

    /// Forget every credential stored for `provider`.
    pub fn logout(&self, provider: &str) -> anyhow::Result<()> {
        self.ensure_own()?;
        self.lock_db().execute("DELETE FROM auth_credentials WHERE provider = ?1", [provider])?;
        Ok(())
    }

    /// Why `provider`'s sign-in stopped working, when the provider rejected
    /// it and nothing else is signed in (Muse Code's non-expiring login once
    /// Meta revokes it; any login whose refresh was refused). `None` while a
    /// usable login exists or none was stored; signing out clears it.
    pub fn revoked_login(&self, provider: &str) -> Option<String> {
        if self.rows(provider, Some(CredentialType::OAuth), true).is_ok_and(|rows| !rows.is_empty()) {
            return None;
        }
        self.lock_db()
            .query_row(
                "SELECT disabled_cause FROM auth_credentials
                 WHERE provider = ?1 AND credential_type = 'oauth' AND disabled_cause IS NOT NULL
                 ORDER BY id DESC LIMIT 1",
                [provider],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// What is stored, per provider and kind, for active credentials.
    /// Presence only: nothing is decrypted or refreshed.
    pub fn stored(&self) -> anyhow::Result<Vec<(String, CredentialType)>> {
        let db = self.lock_db();
        let mut statement = db.prepare(
            "SELECT DISTINCT provider, credential_type FROM auth_credentials WHERE disabled_cause IS NULL
             ORDER BY provider, credential_type",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        let mut stored = Vec::new();
        for row in rows {
            let (provider, kind) = row?;
            if let Some(kind) = CredentialType::parse(&kind) {
                stored.push((provider, kind));
            }
        }
        Ok(stored)
    }

    /// `provider`'s catalog entry.
    fn spec(&self, provider: &str) -> Option<&ProviderSpec> {
        #[cfg(test)]
        if let Some(spec) = self.test_specs.iter().find(|spec| spec.id == provider) {
            return Some(spec);
        }
        spec::provider(provider)
    }

    /// The catalog entry whose refresh rule refreshes logins stored under
    /// `provider`: its own, else one that stores its logins there.
    fn refresh_spec(&self, provider: &str) -> Option<&ProviderSpec> {
        self.spec(provider)
            .filter(refreshes)
            .or_else(|| spec::providers().providers.iter().filter(|spec| spec.credential_provider() == provider).find(refreshes))
    }

    fn lock_db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn aad(provider: &str, kind: CredentialType) -> String {
        format!("dove-auth-v1|{provider}|{}", kind.as_str())
    }

    fn seal(&self, provider: &str, kind: CredentialType, data: &Json) -> anyhow::Result<Vec<u8>> {
        let mut nonce = [0u8; NONCE_LEN];
        rand::rng().fill_bytes(&mut nonce);
        let plaintext = serde_json::to_vec(data)?;
        let aad = Self::aad(provider, kind);
        let ciphertext = self
            .cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: &plaintext, aad: aad.as_bytes() })
            .map_err(|_| anyhow!("encrypting a credential failed"))?;
        let mut sealed = nonce.to_vec();
        sealed.extend_from_slice(&ciphertext);
        Ok(sealed)
    }

    fn unseal(cipher: &ChaCha20Poly1305, provider: &str, kind: CredentialType, sealed: &[u8]) -> Option<Json> {
        if sealed.len() <= NONCE_LEN {
            return None;
        }
        let (nonce, ciphertext) = sealed.split_at(NONCE_LEN);
        let aad = Self::aad(provider, kind);
        let plaintext = cipher.decrypt(Nonce::from_slice(nonce), Payload { msg: ciphertext, aad: aad.as_bytes() }).ok()?;
        serde_json::from_slice(&plaintext).ok()
    }

    /// `provider`'s rows, oldest first, decrypted; `active` skips disabled
    /// ones. Rows that don't decrypt (another master key) are skipped.
    fn rows(&self, provider: &str, kind: Option<CredentialType>, active: bool) -> anyhow::Result<Vec<Row>> {
        let db = self.lock_db();
        let mut statement = db.prepare(
            "SELECT id, provider, credential_type, data, updated_at
             FROM auth_credentials
             WHERE provider = ?1 AND (?2 IS NULL OR credential_type = ?2) AND (?3 = 0 OR disabled_cause IS NULL)
             ORDER BY id ASC",
        )?;
        let raw = statement
            .query_map(params![provider, kind.map(CredentialType::as_str), active], |row| {
                Ok(RawRow { id: row.get(0)?, provider: row.get(1)?, kind: row.get(2)?, sealed: row.get(3)?, updated_at: row.get(4)? })
            })?
            .collect::<Result<Vec<RawRow>, _>>()?;
        drop(statement);
        drop(db);
        Ok(raw.into_iter().filter_map(|raw| self.open_row(raw)).collect())
    }

    fn open_row(&self, raw: RawRow) -> Option<Row> {
        let kind = CredentialType::parse(&raw.kind)?;
        match Self::unseal(&self.cipher, &raw.provider, kind, &raw.sealed) {
            Some(data) => Some(Row { id: raw.id, provider: raw.provider, kind, data, updated_at: raw.updated_at }),
            None => {
                log::warn!("auth.db: credential {} ({}) can't be decrypted with the current master key", raw.id, raw.provider);
                None
            }
        }
    }

    /// An active row by id.
    fn row(&self, id: i64) -> anyhow::Result<Option<Row>> {
        let found = self
            .lock_db()
            .query_row(
                "SELECT provider, credential_type, data, updated_at
                 FROM auth_credentials WHERE id = ?1 AND disabled_cause IS NULL",
                [id],
                |row| Ok(RawRow { id, provider: row.get(0)?, kind: row.get(1)?, sealed: row.get(2)?, updated_at: row.get(3)? }),
            )
            .optional()?;
        Ok(found.and_then(|raw| self.open_row(raw)))
    }

    /// Store a login: a login of the same identity is replaced (and
    /// re-enabled), another is added beside it.
    fn save_oauth(&self, provider: &str, credentials: &OAuthCredentials) -> anyhow::Result<i64> {
        self.ensure_own()?;
        let identity = identity_key(provider, credentials);
        let sealed = self.seal(provider, CredentialType::OAuth, &serde_json::to_value(credentials)?)?;
        let db = self.lock_db();
        let existing: Option<i64> = match &identity {
            Some(identity) => db
                .query_row(
                    "SELECT id FROM auth_credentials WHERE provider = ?1 AND credential_type = 'oauth' AND identity_key = ?2
                     ORDER BY id ASC LIMIT 1",
                    params![provider, identity],
                    |row| row.get(0),
                )
                .optional()?,
            None => None,
        };
        match existing {
            Some(id) => {
                db.execute(
                    "UPDATE auth_credentials SET data = ?1, disabled_cause = NULL,
                     updated_at = CAST(strftime('%s','now') AS INTEGER) WHERE id = ?2",
                    params![sealed, id],
                )?;
                Ok(id)
            }
            None => {
                db.execute(
                    "INSERT INTO auth_credentials (provider, credential_type, data, identity_key) VALUES (?1, 'oauth', ?2, ?3)",
                    params![provider, sealed, identity],
                )?;
                Ok(db.last_insert_rowid())
            }
        }
    }

    fn update_oauth(&self, id: i64, provider: &str, credentials: &OAuthCredentials) -> anyhow::Result<()> {
        let sealed = self.seal(provider, CredentialType::OAuth, &serde_json::to_value(credentials)?)?;
        self.lock_db().execute(
            "UPDATE auth_credentials SET data = ?1, updated_at = CAST(strftime('%s','now') AS INTEGER) WHERE id = ?2",
            params![sealed, id],
        )?;
        Ok(())
    }

    /// Adding and removing logins is for the dove they belong to.
    fn ensure_own(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.borrowed, "this run uses dove's saved sign-ins and can't change them");
        Ok(())
    }

    fn disable(&self, id: i64, cause: &str) -> anyhow::Result<()> {
        if self.borrowed {
            log::warn!("auth.db: saved credential {id} stays as it is: {cause}");
            return Ok(());
        }
        self.lock_db().execute(
            "UPDATE auth_credentials SET disabled_cause = ?1, updated_at = CAST(strftime('%s','now') AS INTEGER) WHERE id = ?2",
            params![cause, id],
        )?;
        Ok(())
    }

    /// Local servers and `auth: none` providers need no credential.
    fn keyless(&self, provider: &str) -> bool {
        provider == discovery::OLLAMA || provider == discovery::LM_STUDIO || self.config().keyless(provider)
    }

    /// A stored login as requests send it; the provider's request-auth hook
    /// shapes it (per-account host, headers, a minted key).
    fn oauth_auth(provider: &str, credentials: &OAuthCredentials, id: i64) -> anyhow::Result<ResolvedAuth> {
        let mut auth = ResolvedAuth {
            kind: AuthKind::OAuth,
            token: credentials.access.clone(),
            account_id: (provider == openai_codex::PROVIDER)
                .then(|| credentials.account_id.clone().or_else(|| openai_codex::account_id(&credentials.access)))
                .flatten(),
            project_id: credentials.project_id.clone(),
            credential_id: Some(id),
            ..Default::default()
        };
        if let Some(hook) = hooks::request_auth(provider)
            && let Some(spec) = spec::provider(provider)
        {
            hook(spec, credentials, &mut auth)?;
        }
        Ok(auth)
    }

    /// Whether stored logins of `provider` can refresh.
    fn refreshes(&self, provider: &str) -> bool {
        self.refresh_spec(provider).is_some()
    }

    /// Refresh `current` by the catalog's rule (the refresh engine or the
    /// provider's refresh hook).
    fn refresh_login(&self, provider: &str, current: &OAuthCredentials) -> anyhow::Result<OAuthCredentials> {
        let spec = self.refresh_spec(provider).ok_or_else(|| anyhow!("the {provider} login can't be refreshed"))?;
        let env = |name: &str| self.dotenv.var(name);
        engine::refresh(spec, current, &env)
    }

    /// Wait for the right to refresh a login. A provider takes each refresh
    /// token once, so two processes sending the same one would sign each
    /// other out. Where the file can't be locked, or its holder hangs, the
    /// refresh goes ahead without it.
    fn refreshing(&self) -> Refreshing<'_> {
        let thread = self.refresh_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let path = self.login_dir.join(REFRESH_LOCK_FILE);
        let file = match OpenOptions::new().create(true).truncate(false).write(true).open(&path) {
            Ok(file) => file,
            Err(err) => {
                log::warn!("can't open {}: {err}", path.display());
                return Refreshing { _process: None, _thread: thread };
            }
        };
        let deadline = Instant::now() + REFRESH_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Refreshing { _process: Some(file), _thread: thread },
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => std::thread::sleep(REFRESH_POLL),
                Err(err) => {
                    log::warn!("can't lock {}: {err}", path.display());
                    return Refreshing { _process: None, _thread: thread };
                }
            }
        }
    }

    /// The login in row `id` when another process replaced `rejected` while
    /// its refresh was under way: a dove too old to take the lock.
    fn renewed_elsewhere(&self, id: i64, rejected: &OAuthCredentials) -> anyhow::Result<Option<OAuthCredentials>> {
        Ok(self
            .row(id)?
            .and_then(|row| serde_json::from_value::<OAuthCredentials>(row.data).ok())
            .filter(|now| now.access != rejected.access && !now.needs_refresh(now_ms())))
    }

    /// The first usable stored login, refreshed when it expires within 60 s.
    /// A refresh the provider rejects disables that login and moves on.
    fn resolve_oauth(&self, provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
        for row in self.rows(provider, Some(CredentialType::OAuth), true)? {
            let Ok(credentials) = serde_json::from_value::<OAuthCredentials>(row.data) else { continue };
            if !credentials.needs_refresh(now_ms()) {
                return Self::oauth_auth(provider, &credentials, row.id).map(Some);
            }
            if !self.refreshes(provider) {
                continue;
            }
            let _single_flight = self.refreshing();
            // Another thread or process may have refreshed it while this
            // one waited.
            let current = self.row(row.id)?.and_then(|row| serde_json::from_value::<OAuthCredentials>(row.data).ok());
            let Some(current) = current else { continue };
            if !current.needs_refresh(now_ms()) {
                return Self::oauth_auth(provider, &current, row.id).map(Some);
            }
            match self.refresh_login(provider, &current) {
                Ok(fresh) => {
                    self.update_oauth(row.id, provider, &fresh)?;
                    return Self::oauth_auth(provider, &fresh, row.id).map(Some);
                }
                Err(err) => match err.downcast_ref::<TokenError>() {
                    Some(rejected) if matches!(rejected.status, 400 | 401 | 403) => {
                        if let Some(renewed) = self.renewed_elsewhere(row.id, &current)? {
                            return Self::oauth_auth(provider, &renewed, row.id).map(Some);
                        }
                        log::warn!("the {provider} login was rejected on refresh ({}); disabling it", rejected.status);
                        self.disable(row.id, &format!("refresh rejected ({})", rejected.status))?;
                    }
                    _ => return Err(err.context(format!("refreshing the {provider} login"))),
                },
            }
        }
        Ok(None)
    }

    fn api_key_auth(token: String, credential_id: Option<i64>) -> ResolvedAuth {
        ResolvedAuth { kind: AuthKind::ApiKey, token, credential_id, ..Default::default() }
    }

    /// Credentials from the provider's env hook (ADC, AWS, Foundry).
    fn env_hook_auth(&self, provider: &str) -> Option<ResolvedAuth> {
        let spec = spec::provider(provider)?;
        let hook = hooks::env(spec.env_hook.as_deref()?)?;
        let env = |name: &str| self.dotenv.var(name);
        hook(spec, &env)
    }

    /// Order: `models.yml` `apiKey`, stored OAuth (refreshed), the
    /// login API key, the environment (the provider's env hook, read in
    /// place of its variables, then the variables), any other
    /// stored API key, then keyless providers (`kind: None`).
    fn resolve_credential(&self, provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
        let provider = credential_provider(provider);
        // The guard is dropped before anything else reads the config.
        let configured = {
            let config = self.config();
            config.resolve_api_key(provider, |name| self.dotenv.var(name)).map(|key| {
                let oauth = config.providers.get(provider).is_some_and(|config| config.auth == Some(AuthMode::OAuth));
                (key, oauth)
            })
        };
        if let Some((key, oauth)) = configured {
            let mut auth = Self::api_key_auth(key, None);
            if oauth {
                auth.kind = AuthKind::OAuth;
            }
            return Ok(Some(auth));
        }
        if let Some(auth) = self.resolve_oauth(provider)? {
            return Ok(Some(auth));
        }
        let keys = self.rows(provider, Some(CredentialType::ApiKey), true)?;
        let key_of = |row: &Row| row.data.get("key").and_then(Json::as_str).map(str::to_owned);
        if let Some((row, key)) = keys
            .iter()
            .filter(|row| row.data.get("source").and_then(Json::as_str) == Some("login"))
            .find_map(|row| Some((row, key_of(row)?)))
        {
            return Ok(Some(Self::api_key_auth(key, Some(row.id))));
        }
        if let Some(auth) = self.env_hook_auth(provider) {
            return Ok(Some(auth));
        }
        if let Some((kind, token)) = self.dotenv.credential(provider) {
            let account_id =
                (provider == openai_codex::PROVIDER && kind == AuthKind::OAuth).then(|| openai_codex::account_id(&token)).flatten();
            return Ok(Some(ResolvedAuth { kind, token, account_id, ..Default::default() }));
        }
        if let Some((row, key)) = keys.iter().find_map(|row| Some((row, key_of(row)?))) {
            return Ok(Some(Self::api_key_auth(key, Some(row.id))));
        }
        if self.keyless(provider) {
            return Ok(Some(ResolvedAuth::default()));
        }
        // A sign-in the provider stopped accepting says so instead of
        // looking like no sign-in at all.
        if self.revoked_login(provider).is_some() {
            return Err(super::LoginRevoked { provider: provider.to_owned() }.into());
        }
        Ok(None)
    }
}

impl CredentialSource for AuthStore {
    /// [`AuthStore::resolve_credential`], with the provider's request
    /// headers hook applied (a missing setting fails the request with why).
    fn resolve(&self, provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
        let Some(mut auth) = self.resolve_credential(provider)? else { return Ok(None) };
        if let Some(name) = spec::provider(provider).and_then(|spec| spec.headers_hook.as_deref()) {
            let env = |name: &str| self.dotenv.var(name);
            auth.headers.extend(hooks::headers(name)?(&env)?);
        }
        Ok(Some(auth))
    }

    /// A 401/403: an OAuth login with a refresh token is refreshed on the
    /// next resolve, unless it was just written (then, like an API key, it's
    /// disabled). Other classes leave credentials alone.
    fn report_failure(&self, credential_id: i64, class: ErrorClass) {
        if class != ErrorClass::Auth {
            return;
        }
        let row = match self.row(credential_id) {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(err) => {
                log::warn!("auth.db: reading credential {credential_id}: {err:#}");
                return;
            }
        };
        let now_secs = now_ms() / 1000;
        let fresh = now_secs - row.updated_at < REJECTED_AFTER_WRITE_SECS;
        let result = match row.kind {
            CredentialType::OAuth => match serde_json::from_value::<OAuthCredentials>(row.data) {
                Ok(mut credentials) if !credentials.refresh.is_empty() && !fresh && self.refreshes(&row.provider) => {
                    credentials.expires = 0;
                    self.update_oauth(row.id, &row.provider, &credentials)
                }
                _ => self.disable(row.id, "rejected by the provider"),
            },
            CredentialType::ApiKey => self.disable(row.id, "rejected by the provider"),
        };
        if let Err(err) = result {
            log::warn!("auth.db: updating credential {credential_id}: {err:#}");
        }
    }

    fn has_credential(&self, provider: &str) -> bool {
        let provider = credential_provider(provider);
        self.config().has_api_key(provider)
            || self.rows(provider, None, true).is_ok_and(|rows| !rows.is_empty())
            || self.dotenv.has_credential(provider)
            || self.keyless(provider)
            || self.env_hook_auth(provider).is_some()
    }
}

/// `sk-or-v1-abcd…3f2a` → `sk-or-v1-••••3f2a`: the key's leading
/// `prefix-` segments (within its first 12 characters) and its last 4.
/// Keys of 8 characters or fewer show only the dots.
pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    if chars.len() <= 8 {
        return "••••".to_string();
    }
    let head_len = chars.iter().take(12).rposition(|c| *c == '-').map_or(0, |ix| ix + 1);
    let head: String = chars[..head_len].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}••••{tail}")
}

/// A fresh random master key.
fn random_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    rand::rng().fill_bytes(&mut key);
    key
}

/// The key older builds kept in the OS keyring (Linux's keyutils, or the
/// macOS Keychain before non-Developer-ID builds moved to `auth.key`), when
/// it is still there.
fn legacy_master_key(service: &str, user: &str) -> anyhow::Result<Option<[u8; 32]>> {
    let entry = keyring::Entry::new(service, user).context("opening the legacy OS keyring entry")?;
    match entry.get_secret() {
        Ok(secret) => <[u8; 32]>::try_from(secret.as_slice()).map(Some).map_err(|_| anyhow!("the legacy auth master key is not 32 bytes")),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err).context("reading the legacy OS keyring entry"),
    }
}

fn read_keyring_key(service: &str, user: &str) -> anyhow::Result<Option<[u8; 32]>> {
    let entry = keyring::Entry::new(service, user).context("opening the OS keyring")?;
    match entry.get_secret() {
        Ok(secret) => <[u8; 32]>::try_from(secret.as_slice())
            .map(Some)
            .map_err(|_| anyhow!("the auth master key in the OS keyring ({service}/{user}) is not 32 bytes")),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err).context("reading the auth master key from the OS keyring"),
    }
}

fn write_keyring_key(service: &str, user: &str, key: &[u8; 32]) -> anyhow::Result<()> {
    let entry = keyring::Entry::new(service, user).context("opening the OS keyring")?;
    entry.set_secret(key).context("storing the auth master key in the OS keyring")
}

#[cfg(all(test, not(target_os = "linux")))]
fn master_key(service: &str, user: &str) -> anyhow::Result<[u8; 32]> {
    match read_keyring_key(service, user)? {
        Some(key) => Ok(key),
        None => {
            let key = random_key();
            write_keyring_key(service, user, &key)?;
            Ok(key)
        }
    }
}

/// Read or create the master key in the OS keyring, migrating `auth.key` into
/// the keyring first when present (e.g., upgrading from a self-signed macOS
/// build to a Developer ID–signed release).
fn keyring_master_key(
    agent_dir: &Path,
    db: &mut Connection,
    read_keyring: impl FnOnce() -> anyhow::Result<Option<[u8; 32]>>,
    write_keyring: impl FnOnce(&[u8; 32]) -> anyhow::Result<()>,
) -> anyhow::Result<[u8; 32]> {
    if read_key_file(agent_dir)?.is_none() {
        return match read_keyring()? {
            Some(key) => Ok(key),
            None => {
                let key = random_key();
                write_keyring(&key)?;
                Ok(key)
            }
        };
    }

    // Serialize key-file-to-keyring migration with concurrent launches.
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let Some(file_key) = read_key_file(agent_dir)? else {
        drop(tx);
        return match read_keyring()? {
            Some(key) => Ok(key),
            None => {
                let key = random_key();
                write_keyring(&key)?;
                Ok(key)
            }
        };
    };

    let has_rows = database_has_credentials(&tx)?;
    let existing = read_keyring()?;
    let chosen = if existing == Some(file_key) {
        file_key
    } else if has_rows && unlocks_database(&tx, &file_key)? {
        write_keyring(&file_key)?;
        file_key
    } else if let Some(keyring_key) = existing {
        keyring_key
    } else {
        write_keyring(&file_key)?;
        file_key
    };

    remove_key_file(agent_dir);
    tx.commit()?;
    Ok(chosen)
}

fn remove_key_file(agent_dir: &Path) {
    let path = key_file(agent_dir);
    if let Err(err) = std::fs::remove_file(&path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("auth.db: removing migrated {}: {err}", path.display());
    }
}

/// Only consult the legacy keyring when an existing database contains saved
/// credentials.
fn key_file_master_key(
    agent_dir: &Path,
    db: &mut Connection,
    legacy_key: impl FnOnce() -> anyhow::Result<Option<[u8; 32]>>,
) -> anyhow::Result<([u8; 32], Option<&'static str>)> {
    if let Some(key) = read_key_file(agent_dir)? {
        return Ok((key, None));
    }

    // Serialize the legacy-key check and archival with other launches.
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some(key) = read_key_file(agent_dir)? {
        return Ok((key, None));
    }
    if !database_has_credentials(&tx)? {
        return Ok((write_key_file(agent_dir, &random_key())?, None));
    }
    match legacy_key() {
        Ok(Some(key)) if unlocks_database(&tx, &key)? => return Ok((write_key_file(agent_dir, &key)?, None)),
        Err(err) => log::warn!("auth.db: {err:#}"),
        _ => {}
    }

    // Archive in SQLite rather than renaming a live database and its WAL.
    // Commit before publishing a new key so a crash cannot mask legacy rows.
    let archive = format!("auth_credentials_unreadable_{:016x}", rand::random::<u64>());
    tx.execute_batch(&format!(
        "ALTER TABLE auth_credentials RENAME TO {archive};
         DROP INDEX IF EXISTS idx_auth_credentials_provider;"
    ))
    .context("archiving unreadable saved sign-ins")?;
    tx.commit()?;
    let notice = "Dove couldn’t recover your old saved sign-ins. Sign in again or add a new API key in Settings › Providers.";
    log::warn!("{notice} Encrypted rows were kept in auth.db ({archive}).");
    Ok((write_key_file(agent_dir, &random_key())?, Some(notice)))
}

/// A legacy key is only worth persisting if it opens at least one row.
/// The old build could have minted a different key after an earlier reboot.
fn unlocks_database(db: &Connection, key: &[u8; 32]) -> anyhow::Result<bool> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let mut statement = db.prepare("SELECT provider, credential_type, data FROM auth_credentials")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let Some(kind) = CredentialType::parse(row.get_ref(1)?.as_str()?) else { continue };
        if AuthStore::unseal(&cipher, row.get_ref(0)?.as_str()?, kind, row.get_ref(2)?.as_blob()?).is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `auth.key` beside `auth.db`.
fn key_file(agent_dir: &Path) -> PathBuf {
    agent_dir.join("auth.key")
}

/// Only a missing file permits initialization or migration.
fn read_key_file(agent_dir: &Path) -> anyhow::Result<Option<[u8; 32]>> {
    let path = key_file(agent_dir);
    match std::fs::read(&path) {
        Ok(bytes) => <[u8; 32]>::try_from(bytes.as_slice())
            .map(Some)
            .map_err(|_| anyhow!("{} is not a 32-byte master key; restore the original file", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// Publish a complete, owner-only key without replacing a concurrent
/// opener's key. Every opener must use the first key published.
fn write_key_file(agent_dir: &Path, key: &[u8; 32]) -> anyhow::Result<[u8; 32]> {
    std::fs::create_dir_all(agent_dir).with_context(|| format!("creating {}", agent_dir.display()))?;
    let path = key_file(agent_dir);
    let mut temp = tempfile::NamedTempFile::new_in(agent_dir).context("creating a private auth master key file")?;
    temp.write_all(key).context("writing the auth master key")?;
    temp.as_file().sync_all().context("syncing the auth master key")?;
    match temp.persist_noclobber(&path) {
        Ok(_) => {
            dove_os::paths::sync_dir(agent_dir).context("syncing the auth master key directory")?;
            Ok(*key)
        }
        Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {
            read_key_file(agent_dir)?.context("the auth master key disappeared during startup")
        }
        Err(err) => Err(err.error).with_context(|| format!("publishing {}", path.display())),
    }
}

fn open_database(agent_dir: &Path) -> anyhow::Result<Connection> {
    dove_os::paths::ensure_private_dir(agent_dir).with_context(|| format!("creating {}", agent_dir.display()))?;
    let path = agent_dir.join("auth.db");
    let db = Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
    let _ = dove_os::paths::set_owner_only(&path);
    db.busy_timeout(Duration::from_secs(5))?;
    Ok(db)
}

fn database_has_credentials(db: &Connection) -> anyhow::Result<bool> {
    let table = db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'auth_credentials'")?.exists([])?;
    Ok(table && db.prepare("SELECT 1 FROM auth_credentials LIMIT 1")?.exists([])?)
}

/// The master key of a test instance's store: `auth.key` beside its
/// `auth.db`, created on first use, so a test never reads or writes the
/// user's keyring.
fn file_master_key(agent_dir: &Path) -> anyhow::Result<[u8; 32]> {
    if let Some(key) = read_key_file(agent_dir)? {
        return Ok(key);
    }
    write_key_file(agent_dir, &random_key())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        path::PathBuf,
        sync::{
            Arc, Condvar,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    use serde_json::json;

    use super::*;
    use base64::Engine as _;

    use crate::auth::{
        anthropic,
        oauth::{challenge, parse_query},
    };

    struct TempDir(PathBuf);

    #[test]
    fn masked_keys_keep_their_prefix_and_last_four() {
        assert_eq!(mask_key("sk-or-v1-0123456789abcdef3f2a"), "sk-or-v1-••••3f2a");
        assert_eq!(mask_key("sk-proj-AbCdEfGhIjKlQx7c"), "sk-proj-••••Qx7c");
        assert_eq!(mask_key("AIzaSyD0123456789xyzw"), "••••xyzw");
        assert_eq!(mask_key("short"), "••••");
    }

    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("dove-auth-{name}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One recorded request to the mock token server.
    #[derive(Clone, Debug)]
    struct Request {
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl Request {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
        }
    }

    type Handler = dyn Fn(&Request) -> (u16, String) + Send + Sync;

    /// A local HTTP server answering every request with `handler`.
    fn mock_server(handler: Arc<Handler>) -> (String, Arc<Mutex<Vec<Request>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&log);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut headers = Vec::new();
                let mut length = 0usize;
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
                        headers.push((name.trim().to_owned(), value.trim().to_owned()));
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let request = Request {
                    path: line.split_whitespace().nth(1).unwrap_or("/").to_owned(),
                    headers,
                    body: String::from_utf8(body).unwrap(),
                };
                let (status, reply) = handler(&request);
                seen.lock().unwrap().push(request);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (base, log)
    }

    /// Claude's catalog entry as `mock-oauth`: its oauth-code login and
    /// refresh rule against `base`, client `client-123`, on a free callback
    /// port, without the identity hooks (they would ask Anthropic).
    fn mock_spec(base: &str) -> ProviderSpec {
        let claude = spec::provider(anthropic::PROVIDER).unwrap();
        let client_id = claude
            .auth
            .iter()
            .find_map(|login| match login {
                Login::OauthCode(rule) => rule.client_id.as_ref().and_then(|value| value.value.clone()),
                _ => None,
            })
            .unwrap();
        let json = serde_json::to_string(claude)
            .unwrap()
            .replace("https://claude.ai/oauth/authorize", &format!("{base}/authorize"))
            .replace("https://api.anthropic.com/v1/oauth/token", &format!("{base}/token"))
            .replace(&client_id, &base64::engine::general_purpose::STANDARD.encode("client-123"));
        let mut spec: ProviderSpec = serde_json::from_str(&json).unwrap();
        spec.id = "mock-oauth".into();
        for login in &mut spec.auth {
            if let Login::OauthCode(rule) = login {
                rule.after_exchange = None;
                rule.callback.port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            }
        }
        if let Some(Refresh::Request(rule)) = &mut spec.refresh {
            rule.after_refresh = None;
        }
        spec
    }

    /// What the authorization URL asked for.
    #[derive(Default)]
    struct Authorize {
        challenge: String,
        state: String,
        redirect_uri: String,
    }

    /// A token server that checks the PKCE exchange and serves refreshes.
    fn token_server(authorize: Arc<Mutex<Authorize>>, refreshes: Arc<AtomicUsize>) -> (String, Arc<Mutex<Vec<Request>>>) {
        mock_server(Arc::new(move |request: &Request| {
            if request.path != "/token" {
                return (404, "{}".into());
            }
            let body: Json = serde_json::from_str(&request.body).unwrap();
            match body["grant_type"].as_str() {
                Some("authorization_code") => {
                    let expected = authorize.lock().unwrap();
                    let verifier = body["code_verifier"].as_str().unwrap_or_default();
                    let ok = body["code"] == "the-code"
                        && body["client_id"] == "client-123"
                        && challenge(verifier) == expected.challenge
                        && body["state"] == expected.state.as_str()
                        && body["redirect_uri"] == expected.redirect_uri.as_str();
                    if !ok {
                        return (400, r#"{"error":"invalid_grant"}"#.into());
                    }
                    let tokens = json!({
                        "access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 3600,
                        "account": {"uuid": "acc-1", "email_address": "me@example.com"},
                        "organization": {"uuid": "org-1", "name": "Org"}
                    });
                    (200, tokens.to_string())
                }
                Some("refresh_token") => {
                    if body["refresh_token"] != "refresh-1" {
                        return (400, r#"{"error":"invalid_grant"}"#.into());
                    }
                    let n = refreshes.fetch_add(1, Ordering::SeqCst) + 1;
                    (200, json!({"access_token": format!("access-refreshed-{n}"), "expires_in": 3600}).to_string())
                }
                _ => (400, "{}".into()),
            }
        }))
    }

    /// Plays the browser: on `open_url` it records the request and follows
    /// the redirect to the callback. `prompt_paste` waits to be dismissed,
    /// or answers `paste` when set.
    struct FakeUi {
        authorize: Arc<Mutex<Authorize>>,
        browser: Option<&'static str>,
        paste: Option<String>,
        dismissed: Mutex<bool>,
        wake: Condvar,
    }

    impl FakeUi {
        fn new(authorize: Arc<Mutex<Authorize>>, browser: Option<&'static str>, paste: Option<String>) -> Self {
            Self { authorize, browser, paste, dismissed: Mutex::new(false), wake: Condvar::new() }
        }
    }

    impl LoginUi for FakeUi {
        fn open_url(&self, url: &str) {
            let pairs = parse_query(url.split_once('?').unwrap().1);
            let get = |key: &str| pairs.iter().find(|(name, _)| name == key).map(|(_, value)| value.clone()).unwrap();
            let mut authorize = self.authorize.lock().unwrap();
            *authorize = Authorize { challenge: get("code_challenge"), state: get("state"), redirect_uri: get("redirect_uri") };
            assert_eq!(get("code_challenge_method"), "S256");
            assert_eq!(get("code"), "true");
            if let Some(query) = self.browser {
                let target = format!("{}?{query}&state={}", authorize.redirect_uri.replace("localhost", "127.0.0.1"), authorize.state);
                thread::spawn(move || {
                    let _ = ureq::get(&target).call();
                });
            }
        }

        fn prompt_paste(&self, _message: &str) -> Option<String> {
            if let Some(paste) = &self.paste {
                let state = self.authorize.lock().unwrap().state.clone();
                return Some(paste.replace("{state}", &state));
            }
            let mut dismissed = self.dismissed.lock().unwrap();
            while !*dismissed {
                dismissed = self.wake.wait(dismissed).unwrap();
            }
            None
        }

        fn dismiss_prompt(&self) {
            *self.dismissed.lock().unwrap() = true;
            self.wake.notify_all();
        }
    }

    fn store_with_mock(dir: &Path, base: &str) -> AuthStore {
        let mut store = AuthStore::open_with_key(dir, &random_key()).unwrap();
        store.test_specs.push(mock_spec(base));
        store
    }

    #[test]
    fn pkce_login_through_the_browser_callback() {
        let dir = TempDir::new("pkce-browser");
        let authorize = Arc::new(Mutex::new(Authorize::default()));
        let (base, requests) = token_server(Arc::clone(&authorize), Arc::default());
        let store = store_with_mock(&dir.0, &base);
        let ui = FakeUi::new(Arc::clone(&authorize), Some("code=the-code"), None);
        store.login("mock-oauth", 0, &ui).unwrap();

        let auth = store.resolve("mock-oauth").unwrap().unwrap();
        assert_eq!(auth.kind, AuthKind::OAuth);
        assert_eq!(auth.token, "access-1");
        assert!(auth.credential_id.is_some());
        let row = store.rows("mock-oauth", Some(CredentialType::OAuth), true).unwrap().remove(0);
        let stored: OAuthCredentials = serde_json::from_value(row.data).unwrap();
        assert_eq!(stored.refresh, "refresh-1");
        assert_eq!(stored.email.as_deref(), Some("me@example.com"));
        assert_eq!(stored.org_id.as_deref(), Some("org-1"));
        // `expires_in` minus the rule's 5-minute skew.
        let expected = now_ms() + 3_600_000 - 300_000;
        assert!((stored.expires - expected).abs() < 10_000, "{} vs {expected}", stored.expires);
        // The identity was complete, so no bootstrap call.
        let requests = requests.lock().unwrap();
        assert_eq!(requests.iter().map(|request| request.path.as_str()).collect::<Vec<_>>(), vec!["/token"]);
        assert_eq!(requests[0].header("content-type"), Some("application/json"));

        // Signing in again as the same identity replaces the row.
        drop(requests);
        let ui = FakeUi::new(Arc::clone(&authorize), Some("code=the-code"), None);
        store.login("mock-oauth", 0, &ui).unwrap();
        assert_eq!(store.rows("mock-oauth", None, false).unwrap().len(), 1);
    }

    #[test]
    fn pkce_login_by_pasting_code_and_state() {
        let dir = TempDir::new("pkce-paste");
        let authorize = Arc::new(Mutex::new(Authorize::default()));
        let (base, _) = token_server(Arc::clone(&authorize), Arc::default());
        let store = store_with_mock(&dir.0, &base);
        let ui = FakeUi::new(Arc::clone(&authorize), None, Some("the-code#{state}".into()));
        store.login("mock-oauth", 0, &ui).unwrap();
        assert_eq!(store.resolve("mock-oauth").unwrap().unwrap().token, "access-1");
    }

    #[test]
    fn denied_consent_ends_the_login() {
        let dir = TempDir::new("pkce-denied");
        let authorize = Arc::new(Mutex::new(Authorize::default()));
        let (base, requests) = token_server(Arc::clone(&authorize), Arc::default());
        let store = store_with_mock(&dir.0, &base);
        let ui = FakeUi::new(Arc::clone(&authorize), Some("error=access_denied&error_description=nope"), None);
        let err = store.login("mock-oauth", 0, &ui).unwrap_err();
        assert!(err.to_string().contains("Authorization failed: nope"), "{err}");
        assert!(requests.lock().unwrap().is_empty());
        assert!(store.resolve("mock-oauth").unwrap().is_none());
    }

    fn stored_login(store: &AuthStore, expires_in_ms: i64) -> i64 {
        let credentials = OAuthCredentials {
            access: "access-old".into(),
            refresh: "refresh-1".into(),
            expires: now_ms() + expires_in_ms,
            email: Some("me@example.com".into()),
            account_id: Some("acc-1".into()),
            org_id: Some("org-1".into()),
            ..Default::default()
        };
        store.save_oauth("mock-oauth", &credentials).unwrap()
    }

    #[test]
    fn refreshes_sixty_seconds_before_expiry() {
        let dir = TempDir::new("refresh");
        let refreshes = Arc::new(AtomicUsize::new(0));
        let (base, requests) = token_server(Arc::default(), Arc::clone(&refreshes));
        let store = store_with_mock(&dir.0, &base);

        // Two minutes left: used as is.
        let id = stored_login(&store, 120_000);
        assert_eq!(store.resolve("mock-oauth").unwrap().unwrap().token, "access-old");
        assert_eq!(refreshes.load(Ordering::SeqCst), 0);

        // 30 s left: inside the skew, refreshed once and stored.
        store.logout("mock-oauth").unwrap();
        let id2 = stored_login(&store, 30_000);
        assert_ne!(id, id2);
        let auth = store.resolve("mock-oauth").unwrap().unwrap();
        assert_eq!(auth.token, "access-refreshed-1");
        assert_eq!(auth.credential_id, Some(id2));
        assert_eq!(store.resolve("mock-oauth").unwrap().unwrap().token, "access-refreshed-1");
        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        let refresh = requests.lock().unwrap().last().cloned().unwrap();
        assert_eq!(refresh.header("anthropic-beta"), Some("oauth-2025-04-20"));
        // The unrotated refresh token and the identity were kept.
        let row = store.rows("mock-oauth", Some(CredentialType::OAuth), true).unwrap().remove(0);
        let stored: OAuthCredentials = serde_json::from_value(row.data).unwrap();
        assert_eq!((stored.refresh.as_str(), stored.org_id.as_deref()), ("refresh-1", Some("org-1")));

        // A 401 on a login written just now disables it; resolving says so.
        store.report_failure(id2, ErrorClass::Auth);
        assert!(store.resolve("mock-oauth").unwrap_err().is::<super::super::LoginRevoked>());
        assert_eq!(store.revoked_login("mock-oauth").as_deref(), Some("rejected by the provider"));
        store.logout("mock-oauth").unwrap();
        assert!(store.resolve("mock-oauth").unwrap().is_none());
        assert_eq!(store.revoked_login("mock-oauth"), None);
    }

    #[test]
    fn rejected_refresh_disables_the_login() {
        let dir = TempDir::new("refresh-rejected");
        let (base, _) = mock_server(Arc::new(|_: &Request| (400, r#"{"error":"invalid_grant"}"#.to_owned())));
        let store = store_with_mock(&dir.0, &base);
        stored_login(&store, -1_000);
        assert!(store.resolve("mock-oauth").unwrap_err().is::<super::super::LoginRevoked>());
        assert!(store.revoked_login("mock-oauth").is_some_and(|cause| cause.contains("400")));
        assert!(store.rows("mock-oauth", None, true).unwrap().is_empty());
        assert_eq!(store.rows("mock-oauth", None, false).unwrap().len(), 1);
    }

    /// An expired `mock-oauth` login whose refresh token is `refresh-1`.
    fn expired_login() -> OAuthCredentials {
        OAuthCredentials { access: "access-1".into(), refresh: "refresh-1".into(), expires: 0, ..Default::default() }
    }

    /// Two stores on one folder, as two processes have them: each with its
    /// own connection and its own in-process lock.
    fn two_processes(dir: &Path, base: &str) -> [Arc<AuthStore>; 2] {
        let key = random_key();
        [(); 2].map(|()| {
            let mut store = AuthStore::open_with_key(dir, &key).unwrap();
            store.test_specs.push(mock_spec(base));
            Arc::new(store)
        })
    }

    /// The provider takes a refresh token once: a second process that sent
    /// it too would be rejected, and disable the login the first renewed.
    #[test]
    fn two_processes_refresh_a_login_once() {
        let dir = TempDir::new("two-processes");
        let used = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&used);
        let (base, _) = mock_server(Arc::new(move |_: &Request| {
            if counter.fetch_add(1, Ordering::SeqCst) > 0 {
                return (400, r#"{"error":"invalid_grant"}"#.into());
            }
            // Long enough for the other process to find the login expired.
            thread::sleep(Duration::from_millis(300));
            (200, json!({"access_token": "access-2", "refresh_token": "refresh-2", "expires_in": 3600}).to_string())
        }));
        let stores = two_processes(&dir.0, &base);
        stores[0].save_oauth("mock-oauth", &expired_login()).unwrap();
        let start = Arc::new(std::sync::Barrier::new(2));
        let threads = stores.clone().map(|store| {
            let start = Arc::clone(&start);
            thread::spawn(move || {
                start.wait();
                store.resolve("mock-oauth").unwrap().map(|auth| auth.token)
            })
        });
        for thread in threads {
            assert_eq!(thread.join().unwrap().as_deref(), Some("access-2"));
        }
        assert_eq!(used.load(Ordering::SeqCst), 1);
        assert_eq!(stores[0].revoked_login("mock-oauth"), None);
    }

    /// An older dove doesn't wait for the lock: when it renewed the login
    /// first, this one's rejected refresh uses the new login.
    #[test]
    fn a_rejected_refresh_keeps_a_login_renewed_elsewhere() {
        let dir = TempDir::new("renewed-elsewhere");
        let other: Arc<Mutex<Option<Arc<AuthStore>>>> = Arc::default();
        let renewing = Arc::clone(&other);
        let (base, _) = mock_server(Arc::new(move |_: &Request| {
            let store = renewing.lock().unwrap().clone().unwrap();
            let row = store.rows("mock-oauth", None, true).unwrap().remove(0);
            let renewed = OAuthCredentials {
                access: "access-2".into(),
                refresh: "refresh-2".into(),
                expires: now_ms() + 3_600_000,
                ..Default::default()
            };
            store.update_oauth(row.id, "mock-oauth", &renewed).unwrap();
            (400, r#"{"error":"invalid_grant"}"#.into())
        }));
        let [store, older] = two_processes(&dir.0, &base);
        store.save_oauth("mock-oauth", &expired_login()).unwrap();
        *other.lock().unwrap() = Some(older);
        assert_eq!(store.resolve("mock-oauth").unwrap().map(|auth| auth.token).as_deref(), Some("access-2"));
        assert_eq!(store.revoked_login("mock-oauth"), None);
    }

    #[test]
    fn api_keys_precedence_and_logout() {
        let dir = TempDir::new("api-keys");
        std::fs::write(
            dir.0.join("models.yml"),
            "providers:\n  configured: { apiKey: literal-from-yml }\n  local-box: { auth: none, baseUrl: 'http://127.0.0.1:9/v1', api: openai-completions }\n",
        )
        .unwrap();
        let store = AuthStore::open_with_key(&dir.0, &random_key()).unwrap();
        assert!(store.resolve("dove-test-provider").unwrap().is_none());
        assert!(!store.has_credential("dove-test-provider"));

        store.set_api_key("dove-test-provider", "  sk-first  ").unwrap();
        store.set_api_key("dove-test-provider", "sk-second").unwrap();
        let auth = store.resolve("dove-test-provider").unwrap().unwrap();
        assert_eq!((auth.kind, auth.token.as_str()), (AuthKind::ApiKey, "sk-second"));
        assert_eq!(store.rows("dove-test-provider", None, false).unwrap().len(), 1);
        assert!(store.has_credential("dove-test-provider"));
        assert!(store.set_api_key("dove-test-provider", "   ").is_err());

        // models.yml beats a stored key.
        store.set_api_key("configured", "sk-stored").unwrap();
        assert_eq!(store.resolve("configured").unwrap().unwrap().token, "literal-from-yml");

        // Keyless: local servers and `auth: none`.
        for provider in ["local-box", discovery::LM_STUDIO] {
            let auth = store.resolve(provider).unwrap().unwrap();
            assert_eq!((auth.kind, auth.token.as_str()), (AuthKind::None, ""), "{provider}");
            assert!(store.has_credential(provider));
        }

        // A 401 disables an API key.
        store.report_failure(auth.credential_id.unwrap(), ErrorClass::Auth);
        assert!(store.resolve("dove-test-provider").unwrap().is_none());
        store.report_failure(12_345, ErrorClass::Auth);

        store.set_api_key("dove-test-provider", "sk-third").unwrap();
        store.logout("dove-test-provider").unwrap();
        assert!(store.resolve("dove-test-provider").unwrap().is_none());
    }

    #[test]
    fn data_is_sealed_and_bound_to_the_key() {
        let dir = TempDir::new("sealed");
        let key = random_key();
        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        store.set_api_key("dove-test-provider", "sk-plaintext-marker").unwrap();
        drop(store);
        let raw = std::fs::read(dir.0.join("auth.db")).unwrap();
        let wal = std::fs::read(dir.0.join("auth.db-wal")).unwrap_or_default();
        let marker = b"sk-plaintext-marker";
        assert!(!raw.windows(marker.len()).any(|window| window == marker));
        assert!(!wal.windows(marker.len()).any(|window| window == marker));

        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        assert_eq!(store.resolve("dove-test-provider").unwrap().unwrap().token, "sk-plaintext-marker");
        drop(store);
        let other = AuthStore::open_with_key(&dir.0, &random_key()).unwrap();
        assert!(other.resolve("dove-test-provider").unwrap().is_none());
    }

    /// A master key stored in the native OS keyring can still open its database.
    #[cfg(not(target_os = "linux"))]
    #[test]
    #[cfg_attr(not(windows), ignore = "needs an unlocked OS keyring")]
    fn encrypted_round_trip_through_the_keyring() {
        let dir = TempDir::new("keyring");
        let service = format!("dove-test-{}-{}", std::process::id(), now_ms());
        let entry = keyring::Entry::new(&service, KEYRING_USER).unwrap();
        let key = random_key();
        entry.set_secret(&key).unwrap();
        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        store.set_api_key("dove-test-provider", "sk-keyring-round-trip").unwrap();
        drop(store);

        let recovered = master_key(&service, KEYRING_USER);
        entry.delete_credential().unwrap();
        let store = AuthStore::open_with_key(&dir.0, &recovered.unwrap()).unwrap();
        assert_eq!(store.resolve("dove-test-provider").unwrap().unwrap().token, "sk-keyring-round-trip");
    }

    /// Run in a separate kernel session keyring (`keyctl session - cargo test ...`).
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs kernel keyutils access"]
    fn linux_recovers_the_real_keyutils_entry() {
        let dir = TempDir::new("kernel-keyring");
        let service = format!("dove-test-{}-{}", std::process::id(), now_ms());
        let entry = keyring::Entry::new(&service, KEYRING_USER).unwrap();
        let key = random_key();
        entry.set_secret(&key).unwrap();
        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        store.set_api_key("dove-test-provider", "sk-keyutils").unwrap();
        drop(store);

        let recovered = AuthStore::open_with_key_file(&dir.0, || legacy_master_key(&service, KEYRING_USER));
        entry.delete_credential().unwrap();
        let store = recovered.unwrap();
        assert_eq!(store.resolve("dove-test-provider").unwrap().unwrap().token, "sk-keyutils");

        drop(store);
        let store = AuthStore::open(&dir.0).unwrap();
        assert_eq!(store.resolve("dove-test-provider").unwrap().unwrap().token, "sk-keyutils");
    }

    #[test]
    fn a_key_file_store_migrates_the_matching_key_in_a_mixed_key_database() {
        let dir = TempDir::new("mixed-key");
        let older = AuthStore::open_with_key(&dir.0, &random_key()).unwrap();
        older.set_api_key("old-test-provider", "sk-old").unwrap();
        drop(older);

        let key = random_key();
        let newer = AuthStore::open_with_key(&dir.0, &key).unwrap();
        newer.set_api_key("new-test-provider", "sk-new").unwrap();
        drop(newer);

        let migrated = AuthStore::open_with_key_file(&dir.0, || Ok(Some(key))).unwrap();
        assert!(migrated.recovery_notice().is_none());
        drop(migrated);

        let reopened = AuthStore::open_with_key_file(&dir.0, || panic!("migration should only run once")).unwrap();
        assert_eq!(reopened.resolve("new-test-provider").unwrap().unwrap().token, "sk-new");
        assert!(reopened.resolve("old-test-provider").unwrap().is_none());
    }

    #[test]
    fn a_key_file_store_archives_unreadable_credentials_and_keeps_sign_in_working() {
        for candidate in [Ok(None), Ok(Some(random_key())), Err(anyhow!("keyring unavailable"))] {
            let dir = TempDir::new("lost-key");
            let legacy = AuthStore::open_with_key(&dir.0, &random_key()).unwrap();
            legacy.set_api_key("dove-test-provider", "sk-lost").unwrap();
            let sealed = |db: &Connection, table: &str| -> Vec<u8> {
                db.query_row(&format!("SELECT data FROM {table}"), [], |row| row.get(0)).unwrap()
            };
            let original = sealed(&legacy.lock_db(), "auth_credentials");
            std::fs::write(dir.0.join(".env"), "ANTHROPIC_API_KEY=sk-external\n").unwrap();

            // Keep the legacy connection open so the archive also covers committed WAL data.
            let store = AuthStore::open_with_key_file(&dir.0, || candidate).unwrap();
            assert!(store.recovery_notice().unwrap().contains("Sign in again"));
            assert!(store.resolve("dove-test-provider").unwrap().is_none());
            assert_eq!(store.resolve("anthropic-api").unwrap().unwrap().token, "sk-external");
            {
                let db = store.lock_db();
                let table: String = db
                    .query_row("SELECT name FROM sqlite_master WHERE name GLOB 'auth_credentials_unreadable_*'", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(sealed(&db, &table), original);
            }
            store.set_api_key("dove-test-provider", "sk-new-login").unwrap();
            drop(store);
            drop(legacy);

            let reopened = AuthStore::open_with_key_file(&dir.0, || panic!("archival should only run once")).unwrap();
            assert!(reopened.recovery_notice().is_none());
            assert_eq!(reopened.resolve("dove-test-provider").unwrap().unwrap().token, "sk-new-login");
        }
    }

    #[test]
    fn a_fresh_key_file_profile_keeps_sign_ins_without_a_keyring() {
        let dir = TempDir::new("headless-key");
        let store = AuthStore::open_with_key_file(&dir.0, || panic!("a fresh profile has no older key to look for")).unwrap();
        store.set_api_key("dove-test-provider", "sk-headless").unwrap();
        drop(store);

        let store = AuthStore::open_with_key_file(&dir.0, || panic!("a fresh profile has no older key to look for")).unwrap();
        assert_eq!(store.resolve("dove-test-provider").unwrap().unwrap().token, "sk-headless");
    }

    #[test]
    fn a_keyring_store_migrates_an_existing_key_file() {
        let dir = TempDir::new("file-to-keyring");
        let file_store = AuthStore::open_with_key_file(&dir.0, || panic!("fresh key file")).unwrap();
        file_store.set_api_key("dove-test-provider", "sk-from-self-signed").unwrap();
        drop(file_store);
        let original_key = read_key_file(&dir.0).unwrap().unwrap();

        let stored = Mutex::new(None::<[u8; 32]>);
        let migrated = AuthStore::open_with_keyring(
            &dir.0,
            || Ok(*stored.lock().unwrap()),
            |key| {
                *stored.lock().unwrap() = Some(*key);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(migrated.resolve("dove-test-provider").unwrap().unwrap().token, "sk-from-self-signed");
        assert_eq!(*stored.lock().unwrap(), Some(original_key));
        assert!(read_key_file(&dir.0).unwrap().is_none(), "migrated auth.key is removed");
        drop(migrated);

        let reopened = AuthStore::open_with_keyring(&dir.0, || Ok(*stored.lock().unwrap()), |_| panic!("key already in keyring")).unwrap();
        assert_eq!(reopened.resolve("dove-test-provider").unwrap().unwrap().token, "sk-from-self-signed");
    }

    #[test]
    fn a_keyring_store_replaces_stale_keyring_entry_when_key_file_unlocks_db() {
        let dir = TempDir::new("file-beats-stale-keyring");
        let file_store = AuthStore::open_with_key_file(&dir.0, || panic!("fresh key file")).unwrap();
        file_store.set_api_key("dove-test-provider", "sk-active-file").unwrap();
        drop(file_store);
        let file_key = read_key_file(&dir.0).unwrap().unwrap();

        let stored = Mutex::new(Some(random_key()));
        let migrated = AuthStore::open_with_keyring(
            &dir.0,
            || Ok(*stored.lock().unwrap()),
            |key| {
                *stored.lock().unwrap() = Some(*key);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(migrated.resolve("dove-test-provider").unwrap().unwrap().token, "sk-active-file");
        assert_eq!(*stored.lock().unwrap(), Some(file_key));
        assert!(read_key_file(&dir.0).unwrap().is_none());
    }

    #[test]
    fn a_keyring_store_keeps_active_keyring_key_over_stale_key_file() {
        let dir = TempDir::new("keyring-beats-stale-file");
        let keyring_key = random_key();
        let store = AuthStore::open_with_key(&dir.0, &keyring_key).unwrap();
        store.set_api_key("dove-test-provider", "sk-active-keyring").unwrap();
        drop(store);
        write_key_file(&dir.0, &random_key()).unwrap();

        let opened =
            AuthStore::open_with_keyring(&dir.0, || Ok(Some(keyring_key)), |_| panic!("active keyring key must not be overwritten"))
                .unwrap();
        assert_eq!(opened.resolve("dove-test-provider").unwrap().unwrap().token, "sk-active-keyring");
        assert!(read_key_file(&dir.0).unwrap().is_none(), "stale auth.key is removed");
    }

    #[test]
    fn a_keyring_store_preserves_key_file_when_keyring_write_fails() {
        let dir = TempDir::new("keyring-write-fail");
        let file_store = AuthStore::open_with_key_file(&dir.0, || panic!("fresh key file")).unwrap();
        file_store.set_api_key("dove-test-provider", "sk-must-survive").unwrap();
        drop(file_store);
        let original_key = read_key_file(&dir.0).unwrap().unwrap();

        let err = AuthStore::open_with_keyring(&dir.0, || Ok(None), |_| Err(anyhow!("keychain locked"))).err().unwrap();
        assert!(err.to_string().contains("keychain locked"));
        assert_eq!(read_key_file(&dir.0).unwrap(), Some(original_key), "auth.key stays intact on write failure");
    }

    #[test]
    fn a_keyring_store_without_key_file_creates_and_reuses_keyring_key() {
        let dir = TempDir::new("fresh-keyring");
        let stored = Mutex::new(None::<[u8; 32]>);
        let first = AuthStore::open_with_keyring(
            &dir.0,
            || Ok(*stored.lock().unwrap()),
            |key| {
                *stored.lock().unwrap() = Some(*key);
                Ok(())
            },
        )
        .unwrap();
        first.set_api_key("dove-test-provider", "sk-fresh-keyring").unwrap();
        drop(first);
        assert!(stored.lock().unwrap().is_some());
        assert!(read_key_file(&dir.0).unwrap().is_none());

        let second = AuthStore::open_with_keyring(&dir.0, || Ok(*stored.lock().unwrap()), |_| panic!("key already exists")).unwrap();
        assert_eq!(second.resolve("dove-test-provider").unwrap().unwrap().token, "sk-fresh-keyring");
    }

    /// The file beside `auth.db` is owner-only.
    #[cfg(unix)]
    #[test]
    fn the_key_file_is_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new("key-mode");
        write_key_file(&dir.0, &random_key()).unwrap();
        let mode = std::fs::metadata(dir.0.join("auth.key")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn a_second_key_publisher_uses_the_first_key() {
        let dir = TempDir::new("key-race");
        let first = write_key_file(&dir.0, &random_key()).unwrap();
        let store = AuthStore::open_with_key(&dir.0, &first).unwrap();
        store.set_api_key("dove-test-provider", "sk-first").unwrap();
        drop(store);

        let second = write_key_file(&dir.0, &random_key()).unwrap();
        let store = AuthStore::open_with_key(&dir.0, &second).unwrap();
        assert_eq!(store.resolve("dove-test-provider").unwrap().unwrap().token, "sk-first");
    }

    /// A test instance's store keeps its key in a file beside it.
    #[test]
    fn an_isolated_store_keys_itself_from_a_file() {
        let dir = TempDir::new("isolated");
        let key = file_master_key(&dir.0).unwrap();
        let store = AuthStore::open_isolated(&dir.0).unwrap();
        store.set_api_key("dove-test-provider", "sk-isolated-round-trip").unwrap();
        drop(store);
        assert_eq!(std::fs::read(dir.0.join("auth.key")).unwrap().len(), 32);
        let again = file_master_key(&dir.0).unwrap();
        assert_eq!(key, again, "the file keeps the key");
        let store = AuthStore::open_with_key(&dir.0, &again).unwrap();
        assert_eq!(store.resolve("dove-test-provider").unwrap().unwrap().token, "sk-isolated-round-trip");
    }

    /// A run with a home of its own uses the logins of another without
    /// copying them, and can renew but not change them.
    #[test]
    fn saved_logins_are_used_where_they_are() {
        let (saved, own) = (TempDir::new("saved"), TempDir::new("saved-own"));
        let main = AuthStore::open_isolated(&saved.0).unwrap();
        let id = claude_login(&main, "sk-ant-oat-saved");

        let store = AuthStore::open_saved_with(&own.0, &saved.0, || panic!("the key is in its file")).unwrap();
        assert_eq!(store.resolve(anthropic::PROVIDER).unwrap().unwrap().token, "sk-ant-oat-saved");
        assert_eq!(std::fs::read_dir(&own.0).unwrap().count(), 0, "nothing is copied");

        assert!(store.set_api_key("dove-test-provider", "sk-new").is_err());
        assert!(store.logout(anthropic::PROVIDER).is_err());
        // Written just now, so a store of its own would disable it.
        store.report_failure(id, ErrorClass::Auth);
        assert_eq!(main.resolve(anthropic::PROVIDER).unwrap().unwrap().token, "sk-ant-oat-saved");

        let renewed = OAuthCredentials { access: "sk-ant-oat-renewed".into(), expires: now_ms() + 3_600_000, ..Default::default() };
        store.update_oauth(id, anthropic::PROVIDER, &renewed).unwrap();
        assert_eq!(main.resolve(anthropic::PROVIDER).unwrap().unwrap().token, "sk-ant-oat-renewed");
    }

    #[test]
    fn saved_logins_that_cannot_be_read_stay_untouched() {
        let (saved, own) = (TempDir::new("saved-none"), TempDir::new("saved-none-own"));
        let open = |key: Option<[u8; 32]>| AuthStore::open_saved_with(&own.0, &saved.0, || Ok(key)).err().unwrap().to_string();
        assert!(open(None).contains("no saved sign-ins"));
        assert_eq!(std::fs::read_dir(&saved.0).unwrap().count(), 0, "no store is created");

        let key = random_key();
        let main = AuthStore::open_with_key(&saved.0, &key).unwrap();
        claude_login(&main, "sk-ant-oat-saved");
        assert!(open(None).contains("isn't on this computer"));
        assert!(open(Some(random_key())).contains("can't read"));
        assert!(!saved.0.join("auth.key").exists());
        assert_eq!(main.resolve(anthropic::PROVIDER).unwrap().unwrap().token, "sk-ant-oat-saved");
    }

    /// Why only the key is in the keyring: Credential Manager rejects
    /// secrets over 2 560 bytes.
    #[cfg(windows)]
    #[test]
    fn credential_manager_caps_secrets_at_2560_bytes() {
        let service = format!("dove-test-limit-{}-{}", std::process::id(), now_ms());
        let entry = keyring::Entry::new(&service, "blob").unwrap();
        entry.set_secret(&[7u8; 2560]).unwrap();
        assert_eq!(entry.get_secret().unwrap().len(), 2560);
        assert!(matches!(entry.set_secret(&[7u8; 2561]), Err(keyring::Error::TooLong(..))));
        entry.delete_credential().unwrap();
    }

    fn claude_login(store: &AuthStore, access: &str) -> i64 {
        let credentials = OAuthCredentials {
            access: access.into(),
            refresh: "refresh-1".into(),
            expires: now_ms() + 86_400_000,
            email: Some("me@example.com".into()),
            account_id: Some("acc-1".into()),
            org_id: Some("org-1".into()),
            ..Default::default()
        };
        store.save_oauth(anthropic::PROVIDER, &credentials).unwrap()
    }

    /// `ANTHROPIC_API_KEY` alone (here from the agent directory's `.env`)
    /// serves both: `anthropic` falls back to it without a subscription
    /// credential, as before the split; a sign-in then wins on `anthropic`.
    #[test]
    fn an_env_only_anthropic_key_still_serves_the_subscription_provider() {
        if std::env::var_os("ANTHROPIC_API_KEY").is_some() || std::env::var_os("ANTHROPIC_OAUTH_TOKEN").is_some() {
            return;
        }
        let dir = TempDir::new("claude-env-only");
        std::fs::write(dir.0.join(".env"), "ANTHROPIC_API_KEY=sk-ant-from-env\n").unwrap();
        let store = AuthStore::open_with_key(&dir.0, &random_key()).unwrap();
        for provider in [anthropic::PROVIDER, anthropic::API_PROVIDER] {
            let auth = store.resolve(provider).unwrap().unwrap();
            assert_eq!((auth.kind, auth.token.as_str()), (AuthKind::ApiKey, "sk-ant-from-env"), "{provider}");
            assert!(store.has_credential(provider), "{provider}");
        }
        claude_login(&store, "sk-ant-oat-subscription");
        assert_eq!(store.resolve(anthropic::PROVIDER).unwrap().unwrap().kind, AuthKind::OAuth);
        assert_eq!(store.resolve(anthropic::API_PROVIDER).unwrap().unwrap().token, "sk-ant-from-env");
    }

    #[test]
    fn the_claude_subscription_and_the_anthropic_api_each_resolve_their_own() {
        let dir = TempDir::new("claude-both");
        let store = AuthStore::open_with_key(&dir.0, &random_key()).unwrap();
        claude_login(&store, "sk-ant-oat-subscription");
        store.set_api_key(anthropic::API_PROVIDER, "sk-ant-api-key").unwrap();

        let subscription = store.resolve(anthropic::PROVIDER).unwrap().unwrap();
        assert_eq!((subscription.kind, subscription.token.as_str()), (AuthKind::OAuth, "sk-ant-oat-subscription"));
        // The sign-in no longer shadows the key: it's another provider's.
        let api = store.resolve(anthropic::API_PROVIDER).unwrap().unwrap();
        assert_eq!((api.kind, api.token.as_str()), (AuthKind::ApiKey, "sk-ant-api-key"));
        assert!(store.has_credential(anthropic::PROVIDER) && store.has_credential(anthropic::API_PROVIDER));
        assert_eq!(store.key_hint(anthropic::PROVIDER).unwrap(), None);

        // Signing out of one leaves the other.
        store.logout(anthropic::PROVIDER).unwrap();
        assert_eq!(store.resolve(anthropic::API_PROVIDER).unwrap().unwrap().token, "sk-ant-api-key");
    }

    /// A store as dove wrote it before `anthropic-api`: Console keys under
    /// `anthropic`, and no migration recorded.
    fn pre_split_store(dir: &Path, key: &[u8; 32], fill: impl FnOnce(&AuthStore)) {
        let store = AuthStore::open_with_key(dir, key).unwrap();
        fill(&store);
        store.lock_db().pragma_update(None, "user_version", 0).unwrap();
    }

    #[test]
    fn a_key_beside_the_subscription_moves_to_the_anthropic_api() {
        let dir = TempDir::new("claude-split-move");
        let key = random_key();
        pre_split_store(&dir.0, &key, |store| {
            claude_login(store, "sk-ant-oat-subscription");
            store.set_api_key(anthropic::PROVIDER, "sk-ant-console").unwrap();
        });
        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        assert!(store.rows(anthropic::PROVIDER, Some(CredentialType::ApiKey), false).unwrap().is_empty(), "moved");
        let moved = store.rows(anthropic::API_PROVIDER, Some(CredentialType::ApiKey), false).unwrap();
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].data, json!({ "key": "sk-ant-console", "source": "login" }));
        assert_eq!(store.resolve(anthropic::PROVIDER).unwrap().unwrap().kind, AuthKind::OAuth);
        let api = store.resolve(anthropic::API_PROVIDER).unwrap().unwrap();
        assert_eq!((api.kind, api.token.as_str()), (AuthKind::ApiKey, "sk-ant-console"));
        drop(store);
        // Once: opening again changes nothing.
        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        assert_eq!(store.rows(anthropic::API_PROVIDER, None, false).unwrap().len(), 1);
    }

    #[test]
    fn a_key_that_was_the_only_claude_credential_keeps_working_for_both() {
        let dir = TempDir::new("claude-split-keep");
        let key = random_key();
        pre_split_store(&dir.0, &key, |store| store.set_api_key(anthropic::PROVIDER, "sk-ant-console").unwrap());
        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        // `anthropic/…` roles and models keep running on it...
        let kept = store.resolve(anthropic::PROVIDER).unwrap().unwrap();
        assert_eq!((kept.kind, kept.token.as_str()), (AuthKind::ApiKey, "sk-ant-console"));
        // ...and the API provider has it too.
        assert_eq!(store.resolve(anthropic::API_PROVIDER).unwrap().unwrap().token, "sk-ant-console");
        assert_eq!(store.key_hint(anthropic::API_PROVIDER).unwrap().as_deref(), Some("sk-ant-••••sole"));
        drop(store);

        // Once: a later sign-in doesn't move anything again, and the
        // subscription wins on `anthropic` while the API keeps the key.
        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        store.logout(anthropic::API_PROVIDER).unwrap();
        claude_login(&store, "sk-ant-oat-later");
        drop(store);
        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        assert!(store.rows(anthropic::API_PROVIDER, None, false).unwrap().is_empty(), "a removed key stays removed");
        assert_eq!(store.resolve(anthropic::PROVIDER).unwrap().unwrap().token, "sk-ant-oat-later");
    }

    #[test]
    fn a_key_the_anthropic_api_already_has_is_not_doubled() {
        let dir = TempDir::new("claude-split-same");
        let key = random_key();
        pre_split_store(&dir.0, &key, |store| {
            store.set_api_key(anthropic::PROVIDER, "sk-ant-console").unwrap();
            store.set_api_key(anthropic::API_PROVIDER, "sk-ant-console").unwrap();
        });
        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        assert_eq!(store.rows(anthropic::API_PROVIDER, None, false).unwrap().len(), 1);
        assert_eq!(store.rows(anthropic::PROVIDER, None, false).unwrap().len(), 1, "the only Claude credential stays");
    }

    /// A request through `anthropic-api`: the catalog's row, the stored
    /// key, and Anthropic's `x-api-key` on the wire (to a scripted server
    /// standing in for the API); the subscription's beside it goes out as
    /// its OAuth bearer.
    #[test]
    fn a_request_through_the_anthropic_api_sends_its_key_as_x_api_key() {
        use crate::{
            catalog::bundled,
            providers::{
                anthropic::AnthropicProvider,
                test_support::{collect, serve, sse, text_of, user},
            },
            types::{Context, StreamOptions},
        };
        const PONG: &str = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"usage\":{\"input_tokens\":3}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"pong\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        let dir = TempDir::new("claude-wire");
        let store = AuthStore::open_with_key(&dir.0, &random_key()).unwrap();
        claude_login(&store, "sk-ant-oat-subscription");
        store.set_api_key(anthropic::API_PROVIDER, "sk-ant-api-key").unwrap();
        let models = bundled::models();
        let row = |provider: &str| {
            models.iter().find(|model| model.provider.as_ref() == provider && model.id.as_ref() == "claude-opus-5-5").cloned().unwrap()
        };
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("ping")], tools: vec![] };
        let send = |provider: &str| {
            let mut model = row(provider);
            assert_eq!(model.base_url.as_ref(), "https://api.anthropic.com");
            let (base, requests) = serve(vec![sse(PONG)]);
            model.base_url = base.into();
            model.thinking = None;
            let auth = store.resolve(provider).unwrap().unwrap();
            let (events, done) = collect(&AnthropicProvider, &model, &ctx, &StreamOptions::default(), &auth);
            assert_eq!(text_of(&events), "pong", "{provider}: {:?}", done.error_message);
            assert!(done.usage.cost.total > 0.0, "{provider}: usage is priced");
            requests.recv().unwrap()
        };
        let api = send(anthropic::API_PROVIDER);
        assert_eq!(api.header("x-api-key"), Some("sk-ant-api-key"));
        assert!(api.header("authorization").is_none());
        assert!(api.header("anthropic-beta").is_none_or(|betas| !betas.contains("oauth")), "not a subscription request");
        let subscription = send(anthropic::PROVIDER);
        assert_eq!(subscription.header("authorization"), Some("Bearer sk-ant-oat-subscription"));
        assert!(subscription.header("x-api-key").is_none());
    }

    #[test]
    fn mcp_tokens_refresh_and_rejected_logins_drop() {
        let dir = TempDir::new("mcp");
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&refreshes);
        let (base, requests) = mock_server(Arc::new(move |request: &Request| {
            let form = parse_query(&request.body);
            let get = |key: &str| form.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).unwrap_or_default();
            if request.path != "/token" || get("refresh_token") != "r1" {
                return (400, r#"{"error":"invalid_grant"}"#.into());
            }
            let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
            (200, json!({"access_token": format!("mcp-{n}"), "expires_in": 3600}).to_string())
        }));
        let store = AuthStore::open_with_key(&dir.0, &random_key()).unwrap();
        let url = "https://mcp.example/mcp";
        assert!(!store.mcp_signed_in(url));
        assert_eq!(store.mcp_token(url).unwrap(), None);
        let mut expired = OAuthCredentials { access: "mcp-0".into(), refresh: "r1".into(), expires: 0, ..Default::default() };
        for (key, value) in [("tokenUrl", format!("{base}/token")), ("clientId", "cid".into()), ("resource", url.into())] {
            expired.extra.insert(key.into(), value.into());
        }
        store.save_oauth(&mcp::credential_key(url), &expired).unwrap();
        assert!(store.mcp_signed_in(url));

        assert_eq!(store.mcp_token(url).unwrap().as_deref(), Some("mcp-1"), "expired: refreshed");
        assert_eq!(store.mcp_token(url).unwrap().as_deref(), Some("mcp-1"), "fresh: reused");
        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        let form = parse_query(&requests.lock().unwrap()[0].body);
        assert!(form.contains(&("resource".to_owned(), url.to_owned())) && form.contains(&("client_id".to_owned(), "cid".to_owned())));

        // The server rejected the token: the next lookup refreshes.
        store.mcp_token_rejected(url).unwrap();
        assert_eq!(store.mcp_token(url).unwrap().as_deref(), Some("mcp-2"));

        // A refresh the token endpoint rejects drops the login.
        let key = mcp::credential_key(url);
        let row = store.rows(&key, None, true).unwrap().remove(0);
        let mut stale: OAuthCredentials = serde_json::from_value(row.data).unwrap();
        stale.refresh = "revoked".into();
        stale.expires = 0;
        store.update_oauth(row.id, &key, &stale).unwrap();
        assert_eq!(store.mcp_token(url).unwrap(), None);
        assert!(!store.mcp_signed_in(url));
    }

    /// Rows another app's logins were copied into are dropped on open;
    /// dove's own logins and keys stay.
    #[test]
    fn copied_logins_are_dropped_on_open() {
        let dir = TempDir::new("copied");
        let key = random_key();
        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        let own = claude_login(&store, "sk-ant-oat-own");
        let mut copied = OAuthCredentials { access: "copied-access".into(), expires: now_ms() + 3_600_000, ..Default::default() };
        copied.email = Some("other@example.com".into());
        let copied = store.save_oauth(anthropic::PROVIDER, &copied).unwrap();
        store.set_api_key("dove-test-provider", "sk-kept").unwrap();
        {
            let db = store.lock_db();
            db.execute("UPDATE auth_credentials SET source = 'dove' WHERE id = ?1", [own]).unwrap();
            db.execute("UPDATE auth_credentials SET source = 'elsewhere', source_key = 'anthropic' WHERE id = ?1", [copied]).unwrap();
        }
        drop(store);

        let store = AuthStore::open_with_key(&dir.0, &key).unwrap();
        let rows = store.rows(anthropic::PROVIDER, None, false).unwrap();
        assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), [own]);
        assert_eq!(store.resolve(anthropic::PROVIDER).unwrap().unwrap().token, "sk-ant-oat-own");
        assert_eq!(store.resolve("dove-test-provider").unwrap().unwrap().token, "sk-kept");
    }

    /// Answers every login question with `0`; `None` cancels.
    struct KeyUi(Option<&'static str>);

    impl LoginUi for KeyUi {
        fn open_url(&self, _url: &str) {}
        fn prompt_paste(&self, _message: &str) -> Option<String> {
            None
        }
        fn prompt(&self, _prompt: &crate::auth::LoginPrompt) -> Option<String> {
            self.0.map(str::to_owned)
        }
    }

    #[test]
    fn catalog_key_logins_store_under_the_credential_provider() {
        let dir = TempDir::new("catalog-keys");
        let store = AuthStore::open_with_key(&dir.0, &random_key()).unwrap();
        // A key login without a probe (a web-search key, kept for later).
        store.login("tavily", 0, &KeyUi(Some(" tvly-key "))).unwrap();
        assert_eq!(store.resolve("tavily").unwrap().unwrap().token, "tvly-key");
        // A keyless local engine: an empty answer stores its fallback.
        store.login("vllm", 0, &KeyUi(Some(""))).unwrap();
        assert_eq!(store.key_hint("vllm").unwrap().as_deref(), Some(mask_key("vllm-local").as_str()));
        // store_as: the Z.AI sign-in's credentials are the zai provider's.
        store.set_api_key("zai-coding-plan", "zai-key").unwrap();
        assert_eq!(store.resolve("zai").unwrap().unwrap().token, "zai-key");
        assert!(store.has_credential("zai-coding-plan"));
        assert_eq!(store.rows("zai-coding-plan", None, false).unwrap().len(), 0);
        // Cancelled, unknown method, unknown provider.
        assert!(store.login("tavily", 0, &KeyUi(None)).unwrap_err().to_string().contains("cancelled"));
        assert!(store.login("tavily", 7, &KeyUi(Some("x"))).is_err());
        assert!(store.login("no-such-provider", 0, &KeyUi(Some("x"))).is_err());
    }

    #[test]
    fn checked_keys_run_the_providers_probe_and_header_hooks_apply() {
        let dir = TempDir::new("checked-keys");
        let (base, requests) = mock_server(Arc::new(|request: &Request| {
            if request.header("authorization") == Some("Bearer ms-good") {
                (200, r#"{"data":[{"id":"kimi-k2"}]}"#.to_owned())
            } else {
                (401, r#"{"error":{"message":"invalid key"}}"#.to_owned())
            }
        }));
        std::fs::write(dir.0.join(".env"), format!("MOONSHOT_BASE_URL={base}/v1\nCOREWEAVE_PROJECT=team/proj\nDEEPSEEK_API_KEY=ds-env\n"))
            .unwrap();
        let store = AuthStore::open_with_key(&dir.0, &random_key()).unwrap();
        // Moonshot's probe lists `{MOONSHOT_BASE_URL}/models` with the key.
        let refused = store.save_api_key_checked("moonshot", "ms-bad").unwrap_err();
        assert!(refused.to_string().contains("refused (401)"), "{refused}");
        assert!(store.key_hint("moonshot").unwrap().is_none());
        assert_eq!(store.save_api_key_checked("moonshot", " ms-good ").unwrap(), Some(1));
        assert_eq!(store.resolve("moonshot").unwrap().unwrap().token, "ms-good");
        assert!(requests.lock().unwrap().iter().all(|request| request.path == "/v1/models"));

        // CoreWeave's project header rides every credential it resolves.
        store.set_api_key("coreweave", "cw-key").unwrap();
        let auth = store.resolve("coreweave").unwrap().unwrap();
        assert!(auth.headers.iter().any(|(name, _)| name == "OpenAI-Project"), "{:?}", auth.headers);

        // A provider's key from `.env`, by the catalog's variable names.
        if std::env::var_os("DEEPSEEK_API_KEY").is_none() {
            let auth = store.resolve("deepseek").unwrap().unwrap();
            assert_eq!((auth.kind, auth.token.as_str(), auth.credential_id), (AuthKind::ApiKey, "ds-env", None));
        }
    }

    /// Removing a key saved by hand leaves the provider's sign-in.
    #[test]
    fn removing_a_saved_key_keeps_the_sign_in() {
        let dir = TempDir::new("remove-key");
        let store = AuthStore::open_isolated(&dir.0).unwrap();
        store.set_api_key("dove-test-provider", "sk-remove-me").unwrap();
        claude_login(&store, "access-1");
        store.remove_api_key("dove-test-provider").unwrap();
        store.remove_api_key(anthropic::PROVIDER).unwrap();
        assert_eq!(store.api_key("dove-test-provider").unwrap(), None);
        assert!(store.stored().unwrap().iter().any(|(_, kind)| *kind == CredentialType::OAuth), "the sign-in stays");
    }
}
