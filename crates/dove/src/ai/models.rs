//! Which models pickers offer and which model each job runs on.
//!
//! A picker lists the connected providers' models: a provider whose only
//! key is in the environment shows once connected (Connect both), a
//! disconnected one (its key kept) not at all, and a gateway shows the
//! models picked in "Choose which models show" (the rest only in a search,
//! as hidden). The roles (lead, worker, reviewer, tester) are the agent
//! runtime's (`roles` in its `config.json`), read off the UI thread and
//! kept in [`Roles`].

use std::{collections::HashSet, sync::Arc};

use dove_agent::RoleInfo;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::ids;
use crate::{
    settings::store::{self, Scope},
    tasks::{self, ModelChoice},
};

/// How many recently picked models settings keep.
const RECENT_LIMIT: usize = 5;

/// Whether `provider`'s models show in pickers.
pub fn is_connected(provider: &str, cx: &App) -> bool {
    let disconnected: Vec<String> = store::get(ids::DISCONNECTED, None);
    if disconnected.iter().any(|id| id == provider) {
        return false;
    }
    let env_only = tasks::env_only_providers(cx);
    !env_only.iter().any(|id| **id == *provider) || store::get::<Vec<String>>(ids::ENV_CONNECTED, None).iter().any(|id| id == provider)
}

/// The models a gateway shows in pickers; `None`: all of them.
pub fn shown_models(provider: &str) -> Option<HashSet<String>> {
    let shown: Map<String, Value> = store::get(ids::SHOWN, None);
    shown.get(provider).and_then(Value::as_array).map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect())
}

/// Show only `models` of `provider` in pickers (`None`: all of them).
pub fn set_shown_models(provider: &str, models: Option<Vec<String>>, cx: &mut App) {
    let mut shown: Map<String, Value> = store::get(ids::SHOWN, None);
    match models {
        Some(models) => {
            shown.insert(provider.to_owned(), json!(models));
        }
        None => {
            shown.remove(provider);
        }
    }
    store::set(ids::SHOWN, &Scope::User, (!shown.is_empty()).then(|| Value::Object(shown)), cx);
}

/// Every connected model, with whether pickers show it.
pub fn picker_models(cx: &App) -> Vec<(ModelChoice, bool)> {
    let choices = tasks::model_choices(cx);
    let mut shown_of: Vec<(Arc<str>, Option<HashSet<String>>)> = Vec::new();
    let mut out = Vec::with_capacity(choices.len());
    for choice in choices {
        if !is_connected(&choice.provider, cx) {
            continue;
        }
        let shown = match shown_of.iter().find(|(provider, _)| *provider == choice.provider) {
            Some((_, shown)) => shown.as_ref().is_none_or(|ids| ids.contains(&*choice.id)),
            None => {
                let set = shown_models(&choice.provider);
                let shown = set.as_ref().is_none_or(|ids| ids.contains(&*choice.id));
                shown_of.push((choice.provider.clone(), set));
                shown
            }
        };
        out.push((choice, shown));
    }
    out
}

fn push_recent(recent: &mut Vec<String>, previous: Option<&str>, picked: &str) {
    if let Some(previous) = previous.filter(|previous| *previous != picked) {
        recent.retain(|known| known != previous);
        recent.insert(0, previous.to_owned());
    }
    recent.retain(|known| known != picked);
    recent.insert(0, picked.to_owned());
    recent.truncate(RECENT_LIMIT);
}

/// Remember `picked` as picked last (settings' `recent_models`), keeping the
/// `previous` model behind it so switching back takes one click.
pub fn note_recent(previous: Option<&str>, picked: &str) {
    let previous = previous.map(str::to_owned);
    let picked = picked.to_owned();
    crate::settings::state::update(|stored| {
        push_recent(&mut stored.recent_models, previous.as_deref(), &picked);
    });
}

/// The model `id` (`provider/id`) as pickers know it.
pub fn choice(id: &str, cx: &App) -> Option<ModelChoice> {
    tasks::model_choices(cx).into_iter().find(|choice| &*choice.id == id)
}

/// The agent runtime's roles with the model each resolves to.
#[derive(Default)]
pub struct Roles {
    pub list: Vec<RoleInfo>,
    /// `roles` as the config sets them, any name (`ask` too).
    pub configured: std::collections::HashMap<String, String>,
    loading: Option<Task<()>>,
}

impl Global for Roles {}

/// The roles as last read; read them first when nothing was yet.
pub fn roles(cx: &mut App) -> Vec<RoleInfo> {
    if cx.try_global::<Roles>().is_none() {
        reload_roles(cx);
    }
    cx.global::<Roles>().list.clone()
}

/// Read the roles again (a role was set, a provider connected).
pub fn reload_roles(cx: &mut App) {
    let read = cx.background_executor().spawn(async {
        // Flush pending async `settings.jsonc` writes before reading roles from disk.
        store::flush();
        (dove_agents::native::roles().unwrap_or_default(), read_configured())
    });
    let task = cx.spawn(async move |cx| {
        let (list, configured) = read.await;
        cx.update(|cx| {
            let roles = cx.default_global::<Roles>();
            roles.list = list;
            roles.configured = configured;
            roles.loading = None;
            cx.refresh_windows();
        });
    });
    cx.default_global::<Roles>().loading = Some(task);
}

/// The model `role` runs on now (`provider/id`).
pub fn role_model(role: &str, cx: &mut App) -> Option<Arc<str>> {
    roles(cx)
        .into_iter()
        .find(|info| info.role == role)
        .and_then(|info| info.model)
        .map(|model| Arc::from(format!("{}/{}", model.provider, model.id)))
}

/// The model set for a role the runtime doesn't list itself (`ask`, Ask
/// AI's), as `roles.<role>` in its config holds it.
pub fn configured_role(role: &str, cx: &mut App) -> Option<String> {
    roles(cx);
    cx.global::<Roles>().configured.get(role).cloned()
}

/// `ai.roles` of the unified `settings.jsonc`: every role's selector.
pub(crate) fn read_configured() -> std::collections::HashMap<String, String> {
    let Some(dir) = dove_agents::native::agent_dir() else { return Default::default() };
    let (resolved, _) = dove_config::agent::load_resolved_agent_values(&dir);
    let mut out: std::collections::HashMap<String, String> = resolved
        .get(dove_config::agent::keys::ROLES)
        .and_then(Value::as_object)
        .map(|roles| roles.iter().filter_map(|(role, model)| Some((role.clone(), model.as_str()?.to_string()))).collect())
        .unwrap_or_default();
    if let Some(sel) = resolved.get(dove_config::agent::keys::SUGGESTIONS_MODEL).and_then(Value::as_str).filter(|s| !s.is_empty()) {
        out.insert("suggestions".to_owned(), sel.to_owned());
    }
    if let Some(sel) = resolved.get(dove_config::agent::keys::TITLES_MODEL).and_then(Value::as_str).filter(|s| !s.is_empty()) {
        out.insert("titles".to_owned(), sel.to_owned());
    }
    out
}

/// Run `roles` on `model` (`None`: back to their default), then read the
/// roles and models again.
pub fn set_roles(roles: &'static [&'static str], model: Option<Arc<str>>, cx: &mut App) {
    let Some(dir) = dove_agents::native::agent_dir() else { return };
    let saved = cx.background_executor().spawn(async move {
        for role in roles {
            dove_agent::save_role(&dir, role, model.as_deref())?;
        }
        anyhow::Ok(())
    });
    cx.spawn(async move |cx| {
        if let Err(error) = saved.await {
            log::warn!("saving the team's models: {error:#}");
        }
        cx.update(|cx| {
            reload_roles(cx);
            tasks::load_models(cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::push_recent;

    #[test]
    fn switching_models_keeps_the_previous_model_in_recent() {
        let mut recent = Vec::new();
        push_recent(&mut recent, Some("venice/deepseek-v4-1-flash-1017"), "venice/qwen-3-8-flash");
        assert_eq!(recent, ["venice/qwen-3-8-flash", "venice/deepseek-v4-1-flash-1017"]);

        // Picking the same model again does not duplicate it.
        push_recent(&mut recent, Some("venice/qwen-3-8-flash"), "venice/qwen-3-8-flash");
        assert_eq!(recent, ["venice/qwen-3-8-flash", "venice/deepseek-v4-1-flash-1017"]);

        // Switching back puts the old model first and keeps the other right behind it.
        push_recent(&mut recent, Some("venice/qwen-3-8-flash"), "venice/deepseek-v4-1-flash-1017");
        assert_eq!(recent, ["venice/deepseek-v4-1-flash-1017", "venice/qwen-3-8-flash"]);
    }
}
