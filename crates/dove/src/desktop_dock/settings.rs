//! The desktop dock's settings (`Settings · Desktop dock`, frame 19138),
//! stored in `settings.json` under `desktop_dock`, and where the dock was
//! left on each monitor.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

use super::{model::DockEvent, snap::Placement};

/// When the dock is on the desktop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShowDock {
    /// Always, even while Dove's window is open.
    Always,
    /// While Dove is minimized and agents are running.
    #[default]
    WhileAgentsRun,
    Off,
}

/// What a double-click on the dock opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DoubleClick {
    /// Dove's window at the size it had.
    #[default]
    LastSize,
    Maximized,
    /// Dove's window with the agents manager open.
    AgentsManager,
}

/// How big the dock is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DockSize {
    /// The frames' sizes.
    #[default]
    Compact,
    /// Everything 15% larger.
    Comfortable,
}

impl DockSize {
    /// The factor every length of the dock is multiplied by.
    pub fn factor(self) -> f32 {
        match self {
            DockSize::Compact => 1.,
            DockSize::Comfortable => 1.15,
        }
    }
}

/// Which agents the dock shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DockAgents {
    /// Every session and every Flock worker, finished ones too.
    #[default]
    All,
    /// Only agents still at work or waiting on you.
    Running,
    /// Sessions only, without their workers.
    Leads,
}

/// What the dock announces with a toast (and a Windows notification), or,
/// where there is no dock, with a system notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyOn {
    pub needs_you: bool,
    pub done: bool,
    pub failed: bool,
    pub every_edit: bool,
}

impl Default for NotifyOn {
    fn default() -> Self {
        Self { needs_you: true, done: true, failed: true, every_edit: false }
    }
}

impl NotifyOn {
    /// Whether `event` is one to announce.
    pub fn wants(&self, event: &DockEvent) -> bool {
        match event {
            DockEvent::NeedsYou { .. } => self.needs_you,
            DockEvent::Done(_) => self.done,
            DockEvent::Failed(_) => self.failed,
            DockEvent::Edited { .. } => self.every_edit,
        }
    }
}

/// The lowest and highest glass opacity, in percent, and the stepper's step.
pub const OPACITY_MIN: u8 = 40;
pub const OPACITY_MAX: u8 = 100;
pub const OPACITY_STEP: u8 = 5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockSettings {
    #[serde(deserialize_with = "lenient")]
    pub show: ShowDock,
    /// Magnet to corners and edge centres.
    #[serde(deserialize_with = "lenient_true")]
    pub snap: bool,
    /// Above other windows (except full-screen apps).
    #[serde(deserialize_with = "lenient_true")]
    pub on_top: bool,
    #[serde(deserialize_with = "lenient")]
    pub double_click: DoubleClick,
    #[serde(deserialize_with = "lenient")]
    pub agents: DockAgents,
    /// Answer approvals from the dock.
    #[serde(deserialize_with = "lenient_true")]
    pub approvals: bool,
    #[serde(deserialize_with = "lenient")]
    pub notify: NotifyOn,
    /// Also post a system notification while a full-screen app
    /// hides the dock.
    #[serde(deserialize_with = "lenient")]
    pub windows_notifications: bool,
    #[serde(deserialize_with = "lenient")]
    pub size: DockSize,
    /// The glass's opacity, in percent.
    #[serde(deserialize_with = "lenient_opacity")]
    pub opacity: u8,
    /// The monitor the dock was last on, by [`super::snap::Monitor::id`].
    /// Persisted in `state.json`, never written to `settings.json`.
    #[serde(deserialize_with = "lenient", skip_serializing)]
    pub monitor: Option<String>,
    /// Where the dock was left on each monitor, by id.
    /// Persisted in `state.json`, never written to `settings.json`.
    #[serde(deserialize_with = "lenient", skip_serializing)]
    pub positions: BTreeMap<String, Placement>,
}

impl Default for DockSettings {
    fn default() -> Self {
        Self {
            show: ShowDock::default(),
            snap: true,
            on_top: true,
            double_click: DoubleClick::default(),
            agents: DockAgents::default(),
            approvals: true,
            notify: NotifyOn::default(),
            windows_notifications: false,
            size: DockSize::default(),
            opacity: 80,
            monitor: None,
            positions: BTreeMap::new(),
        }
    }
}

impl DockSettings {
    /// Where the dock goes on monitor `id`: where it was left there, else
    /// the bottom right corner.
    pub fn placement(&self, id: &str) -> Placement {
        self.positions.get(id).copied().unwrap_or_default()
    }

    /// `opacity` as a fraction, clamped to the stepper's range.
    pub fn opacity(&self) -> f32 {
        f32::from(self.opacity.clamp(OPACITY_MIN, OPACITY_MAX)) / 100.
    }

    /// The opacity one step up (`up`) or down, within range.
    pub fn stepped_opacity(&self, up: bool) -> u8 {
        let value = self.opacity.clamp(OPACITY_MIN, OPACITY_MAX);
        if up { value.saturating_add(OPACITY_STEP).min(OPACITY_MAX) } else { value.saturating_sub(OPACITY_STEP).max(OPACITY_MIN) }
    }
}

/// A field that fails to read (wrong type, unknown variant) takes its
/// default, so a hand-edited file never loses the other settings.
fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(T::deserialize(value).unwrap_or_default())
}

fn lenient_true<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_bool().unwrap_or(true))
}

fn lenient_opacity<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_u64().map_or(80, |value| value.clamp(u64::from(OPACITY_MIN), u64::from(OPACITY_MAX)) as u8))
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use crate::desktop_dock::snap::SnapPoint;
    use core::prelude::v1::test;

    #[test]
    fn unknown_values_fall_back_without_losing_the_rest() {
        let json = r#"{"show":"Sometimes","snap":false,"opacity":7,"positions":{"\\\\.\\DISPLAY1":{"Snapped":"Right"}}}"#;
        let settings: DockSettings = serde_json::from_str(json).unwrap();
        assert_eq!(settings.show, ShowDock::WhileAgentsRun);
        assert!(!settings.snap);
        assert_eq!(settings.opacity, OPACITY_MIN);
        assert_eq!(settings.placement("\\\\.\\DISPLAY1"), Placement::Snapped(SnapPoint::Right));
        assert_eq!(settings.placement("elsewhere"), Placement::Snapped(SnapPoint::BottomRight));
    }

    #[test]
    fn opacity_steps_by_five_within_range() {
        let mut settings = DockSettings::default();
        assert_eq!(settings.stepped_opacity(true), 85);
        settings.opacity = 100;
        assert_eq!(settings.stepped_opacity(true), 100);
        settings.opacity = OPACITY_MIN;
        assert_eq!(settings.stepped_opacity(false), OPACITY_MIN);
        assert!((DockSettings::default().opacity() - 0.8).abs() < f32::EPSILON);
    }
}
