//! An older dove's Settings › Agents › Telling you, carried over once into
//! Settings › Notifications' table: the corner notice it offered is now the
//! Windows notification (Dove's banner while Dove is in front), its sound
//! the sound. The older keys stay in settings.json (an older dove still
//! reads them); a marker keeps the carry-over to one time.

use gpui_kit::App;
use serde_json::{Map, Value, json};

use super::{Kind, ids};
use crate::settings::{
    Settings,
    store::{self, Scope},
};

/// The older dove's settings, and the kinds they told.
const OLDER: [(&str, Kind); 2] = [("agents.tell.needs_you", Kind::NeedsYou), ("agents.tell.ready", Kind::Ready)];

/// What the table takes from the older settings in `user` (the user's
/// settings.json), the marker last; nothing when there is nothing to carry
/// or it was carried before. A channel the table already sets keeps its
/// value.
pub fn carried(user: &Map<String, Value>) -> Vec<(String, Value)> {
    if user.get(ids::CARRIED).and_then(Value::as_bool) == Some(true) {
        return Vec::new();
    }
    let mut values = Vec::new();
    for (key, kind) in OLDER {
        let Some(told) = user.get(key).and_then(Value::as_str) else { continue };
        // Anything else was "Nothing" to the older dove.
        let (notice, sound) = match told {
            "notice_sound" => (true, true),
            "notice" => (true, false),
            "sound" => (false, true),
            _ => (false, false),
        };
        let mut take = |channel: &str, on: bool| {
            let id = kind.setting(channel);
            if !user.contains_key(&id) {
                values.push((id, json!(on)));
            }
        };
        take("windows", notice);
        if kind.has_sound() {
            take("sound", sound);
        }
    }
    if user.keys().any(|key| OLDER.iter().any(|(older, _)| key == older)) {
        values.push((ids::CARRIED.to_owned(), json!(true)));
    }
    values
}

/// Carry the older settings over, the first time this dove starts on them.
pub fn carry_over(cx: &mut App) {
    for (id, value) in carried(&Settings::load().values) {
        store::set(&id, &Scope::User, Some(value), cx);
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;
    use crate::settings::registry;

    /// A settings.json as the dove before Notifications and Spending wrote
    /// it: "Telling you" set away from its defaults, a monthly budget that
    /// only tells, a provider's own budget.
    const BEFORE: &str = r#"{
        "theme": "Light",
        "first_run_done": true,
        "agents.tell.needs_you": "sound",
        "agents.tell.ready": "off",
        "ai.budget": 50.0,
        "ai.budget_reached": "tell",
        "ai.provider_budgets": {"anthropic": 20.0}
    }"#;

    fn resolved(id: &str, user: &Map<String, Value>) -> Value {
        store::resolve(registry::find(id).unwrap_or_else(|| panic!("no setting {id}")), user, None)
    }

    #[test]
    fn a_settings_file_from_before_keeps_working() {
        let old: Value = serde_json::from_str(BEFORE).unwrap();
        let mut file = Settings::from_json(old.clone());
        let carried = carried(&file.values);
        file.values.extend(carried);
        let user = &file.values;

        // "When a task needs you: Sound only" and "ready to review: Nothing".
        assert_eq!(resolved(&Kind::NeedsYou.setting("windows"), user), json!(false));
        assert_eq!(resolved(&Kind::NeedsYou.setting("sound"), user), json!(true));
        assert_eq!(resolved(&Kind::Ready.setting("windows"), user), json!(false));
        assert_eq!(resolved(&Kind::Ready.setting("sound"), user), json!(false));
        // The bell's list isn't an interruption: it keeps its default.
        assert_eq!(resolved(&Kind::Ready.setting("dove"), user), json!(true));
        // Kinds the older dove didn't have start at their defaults.
        assert_eq!(resolved(&Kind::Failed.setting("windows"), user), json!(true));

        // The monthly budget's "When it's reached" is the limits' now.
        assert_eq!(resolved(crate::spending::ids::REACHED, user), json!("tell"));
        assert_eq!(resolved(crate::ai::ids::PROVIDER_BUDGETS, user), json!({"anthropic": 20.0}));

        // Once: a table changed afterwards isn't overwritten again.
        let mut changed = user.clone();
        changed.insert(Kind::NeedsYou.setting("windows"), json!(true));
        assert!(super::carried(&changed).is_empty());

        // Saved, the file keeps what an older dove reads, the unused
        // monthly budget too.
        let saved = serde_json::to_value(&file).unwrap();
        for key in ["theme", "agents.tell.needs_you", "agents.tell.ready", "ai.budget", "ai.budget_reached"] {
            assert_eq!(saved[key], old[key], "the file lost {key}");
        }
    }

    #[test]
    fn a_profile_without_the_older_settings_carries_nothing() {
        let fresh = Settings::from_json(serde_json::from_str(r#"{"theme": "Dark", "notify.ready.windows": false}"#).unwrap());
        assert!(carried(&fresh.values).is_empty());
        // The table's own value wins over the older one.
        let both = Settings::from_json(serde_json::from_str(r#"{"agents.tell.ready": "notice", "notify.ready.windows": false}"#).unwrap());
        assert_eq!(carried(&both.values), vec![(Kind::Ready.setting("sound"), json!(false)), (ids::CARRIED.to_owned(), json!(true))]);
    }
}
