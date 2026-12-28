//! The window's frame: the top bar above every view and the status bar
//! below it, and the popups their items open. Between the bars the shown
//! view fills the window, its regions 1px apart so the window's own colour
//! draws the lines between them.

pub mod branches;
pub mod indent;
pub mod popups;
pub mod status_bar;
pub mod suggestions;
pub mod task_start;
pub mod text_size;
pub mod top_bar;
pub mod updates;
pub(crate) mod window_chrome;

pub use popups::{Popup, ShellPopups};
pub use status_bar::{StatusBar, StatusInfo};
pub use top_bar::{TopBar, TopBarInfo, ViewTab};
