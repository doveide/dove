//! Navigation chrome around the dock: the top strip and its path popover,
//! the floating flight bar with its dock menu, the Compact layout's status
//! bar, the nest overview, and the
//! agent chrome (the dock's agent stack, its popover, the agents manager,
//! the composer's model picker and the models' provider logos), and the
//! editor's quick-fix popover, hover card, references popover and the bar
//! offering to install a file's missing language server; and the
//! confirmation card every window asks its questions with.
//!
//! Chrome is kept apart from the panes and is driven only by plain data and
//! actions, so the navigation model can change without touching the panes.

pub mod agent_stack;
pub mod agents_manager;
pub mod agents_popover;
pub mod confirm;
pub mod dock_menu;
pub mod flight_bar;
pub mod hover_card;
pub mod menu_hold;
pub mod model_picker;
pub mod nest;
pub mod path_popover;
pub mod provider_logo;
pub mod quick_fix;
pub mod references;
pub mod server_bar;
pub mod status;
pub mod top_strip;
pub mod workers;

use gpui_kit::*;

use crate::theme::Tokens;

/// Space between a sheet and the bar or strip its input is in.
pub const SHEET_GAP: Pixels = px(8.);

/// The layer a sheet whose input is in the chrome lies in (the flight
/// sheet, the Projects sheet), centred: over the floating bar, or in the
/// Compact layout under the top strip's search box.
pub fn sheet_layer(t: &Tokens) -> Div {
    let layer = div().absolute().left_0().right_0().flex().justify_center();
    if t.compact {
        layer.top(t.top_strip_height + SHEET_GAP)
    } else {
        layer.bottom(t.dock_bar_bottom + t.dock_bar_height + SHEET_GAP)
    }
}
