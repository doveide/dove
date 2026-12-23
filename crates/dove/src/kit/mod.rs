//! The redesign's shared pieces ("new dove.figcraft"): the buttons, badges,
//! keys, segmented controls, rings, step bars, role marks and surfaces every
//! screen is built from, so each looks the same wherever it appears.
//!
//! Colours come from [`Tokens`](crate::theme::Tokens) (`t.border_subtle` for the
//! design's `#ffffff14`, `with_alpha(t.green, 0x14)` for `#30d15814`); sizes,
//! paddings and radii are the design's own numbers, written as they are.

mod badge;
mod brand;
mod button;
mod focus;
mod menu;
mod ring;
mod role;
mod segmented;
mod selectable;
mod spinner;
mod status_item;
mod surface;

pub use badge::{Tone, count, dot, kbd, keys, tag};
pub use brand::{Ground, dove_mark, dove_tile};
pub use button::{Btn, IconBtn};
pub use focus::{Control, focus_ring};
pub use menu::{Menu, MenuEvent, MenuItem, menu_overlay};
pub use ring::ring;
pub use role::{Role, role_icon};
pub use segmented::Segmented;
pub use selectable::{
    SelectableStyledText, SelectionToolbarAction, flatten_code_lines, markdown_fenced_code, selection_summary, selection_toolbar,
    selection_toolbar_origin,
};
pub use spinner::{icon_or_spinner, spinner};
pub use status_item::status_item;
pub use surface::{StepState, avatar, field, popover, section_label, skeleton, skeleton_veiled, steps, vertical_divider};
