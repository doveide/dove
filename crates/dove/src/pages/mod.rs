//! The Agents, Changes, Run and Settings views. Each is one page that
//! fills its view's dock and lays out its own columns, so the dock skin
//! draws a page with no chrome of its own ([`is_page`]).

pub mod agents;
pub mod binary;
pub mod changes;
pub mod flows;
pub mod run;
pub mod settings;

/// Whether a pane of this panel name is a page: the dock draws it bare,
/// with no tab bar or frame.
pub fn is_page(panel_name: &str) -> bool {
    [agents::PANEL_NAME, binary::PANEL_NAME, changes::PANEL_NAME, run::PANEL_NAME, settings::PANEL_NAME].contains(&panel_name)
}
