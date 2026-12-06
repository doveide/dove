//! Navigation chrome around the dock: the top strip and its path popover,
//! the floating flight bar with its dock menu, the nest overview, and the
//! agent chrome (the dock's agent stack, its popover, the agents manager,
//! the composer's model picker and the models' provider logos), and the
//! editor's quick-fix popover, hover card, references popover, rename
//! popover and signature help, and the bar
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
pub mod floating;
pub mod hover_card;
pub mod menu_hold;
pub mod model_picker;
pub mod nest;
pub mod path_popover;
pub mod provider_logo;
pub mod quick_fix;
pub mod references;
pub mod rename;
pub mod server_bar;
pub mod signature_help;
pub mod top_strip;
pub mod workers;
