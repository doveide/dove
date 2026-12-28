//! Dove's canonical UI kit (`kit/`): semantic design tokens ([`Color`],
//! [`ElevationIndex`], [`UiDensity`], [`DynamicSpacing`], [`RadiusScale`],
//! [`TextScale`]), shared interactive controls, layout surfaces, and the in-app
//! Component Preview ([`preview`]).

pub(crate) mod agent;
mod badge;
mod banner;
pub(crate) mod bounds;
pub(crate) mod brand;
mod button;
mod card;
mod checkbox;
mod dialog;
mod focus;
mod link;
mod menu;
pub(crate) mod panel;
pub mod preview;
mod ring;
mod role;
mod scrollbar;
mod segmented;
mod select;
mod selectable;
mod spinner;
mod status_item;
mod stepper;
mod surface;
mod tabs;
mod text_field;
mod toggle;
mod tokens;

pub use badge::{Tone, count, dot, kbd, keys, tag};
pub use banner::Banner;
pub use brand::{Ground, dove_mark, dove_tile};
pub use button::{Btn, IconBtn, outline_button, primary_button};
pub use card::{Card, Section, SettingRow, card, description, label, note, plain_row, popup_card, row, section};
pub use checkbox::{CheckState, Checkbox, checkbox};
pub use dialog::{Dialog, scrim};
pub use focus::{Control, focus_ring};
pub use link::{Link, link};
pub use menu::{Menu, MenuEvent, MenuItem, menu_overlay};
pub use ring::ring;
pub use role::{Role, role_icon};
pub use scrollbar::scrollbar;
pub use segmented::{Segmented, segmented_choices};
pub use select::{OnPick, Popup, Select, SelectOption, choice_hue, drop_down, select};
pub use selectable::{
    SelectableStyledText, SelectionToolbarAction, flatten_code_lines, markdown_fenced_code, selection_summary, selection_toolbar,
    selection_toolbar_origin,
};
pub use spinner::{icon_or_spinner, spinner};
pub use status_item::status_item;
pub use stepper::{Stepper, stepper, stepper_field};
pub use surface::{StepState, avatar, field, popover, section_label, skeleton, skeleton_veiled, steps, vertical_divider};
pub use tabs::Tabs;
pub use text_field::{chips, text_field, text_field_box};
pub use toggle::{Toggle, toggle};
pub use tokens::{Color, DynamicSpacing, ElevationIndex, RadiusScale, TextScale, UiDensity};
