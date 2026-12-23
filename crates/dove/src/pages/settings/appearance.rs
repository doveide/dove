//! Settings › Appearance (frame "Dove IDE · Settings · Appearance"): the
//! theme and accent, the interface and code text, the window's density and
//! labels, and what the old sheet's Appearance and Navigation pages held:
//! the panes overview, motion and its pace, and the lean look.

pub(super) mod controls;

use gpui_kit::{App, assets::IconName};

use crate::settings::registry::{Choice, Control, Def, Page, PageDef, Setting};

pub const PAGE: PageDef = PageDef {
    id: Page::Appearance,
    title: "Appearance",
    subtitle: "Theme, text, and how dense the window feels.",
    icon: IconName::SlidersHorizontal,
    settings: SETTINGS,
};

const LINE_HEIGHTS: &[Choice] = &[
    Choice::new(Def::Float(1.2), "1.2"),
    Choice::new(Def::Float(1.4), "1.4"),
    Choice::new(Def::Float(1.5), "1.5"),
    Choice::new(Def::Float(1.6), "1.6"),
    Choice::new(Def::Float(1.8), "1.8"),
    Choice::new(Def::Float(2.0), "2.0"),
];

const DENSITIES: &[Choice] = &[
    Choice::new(Def::Str("compact"), "Compact"),
    Choice::new(Def::Str("default"), "Default"),
    Choice::new(Def::Str("comfortable"), "Comfortable"),
];

const OPENS_AS: &[Choice] = &[
    Choice::new(Def::Str("Hold"), "Hold").desc("Shows while Ctrl is held; let go to jump to the pane you picked."),
    Choice::new(Def::Str("Toggle"), "Toggle").desc("Stays open until you pick a pane or press Esc."),
];

const PACES: &[Choice] = &[
    Choice::new(Def::Str("Calm"), "Calm").desc("Every animation a little slower and softer."),
    Choice::new(Def::Str("Balanced"), "Balanced").desc("The designed timings."),
    Choice::new(Def::Str("Fast"), "Fast").desc("Animations cut to 80 ms at most."),
];

const READ_OUT: &[Choice] = &[
    Choice::new(Def::Str("everything"), "Everything"),
    Choice::new(Def::Str("needs"), "Only what needs me"),
    Choice::new(Def::Str("nothing"), "Nothing"),
];

/// Whether a software adapter draws dove (the lean look matters only there).
fn software_adapter(cx: &App) -> bool {
    crate::lean::graphics(cx).is_some_and(|graphics| graphics.software)
}

/// Registry id for the Code view's layout preferences (`CodeLayout`).
pub const CODE_LAYOUT_ID: &str = "appearance.code_layout";

/// Registry id for collapsing long user messages in agent chat.
pub const COLLAPSE_LONG_MESSAGES: &str = "appearance.collapse_long_messages";

fn never_shown(_: &gpui_kit::App) -> bool {
    false
}

pub const SETTINGS: &[Setting] = &[
    Setting::new("appearance.theme", Page::Appearance, "Theme", "Theme", Def::Str("dark"), Control::Block(controls::themes))
        .words("dark light system auto match windows mode gruvbox ayu nord catppuccin custom")
        .legacy("/theme")
        .on_change(crate::theme::apply_preference),
    Setting::new("appearance.theme.mode", Page::Appearance, "Theme", "Theme mode", Def::Null, Control::Note(""))
        .desc("Optional flat override for appearance.theme mode (system, dark, or light).")
        .words("theme mode dark light system auto")
        .on_change(crate::theme::apply_preference)
        .when(never_shown),
    Setting::new("appearance.theme.dark", Page::Appearance, "Theme", "Dark theme slot", Def::Null, Control::Note(""))
        .desc("Optional flat override for the theme used in dark mode.")
        .words("theme dark slot")
        .on_change(crate::theme::apply_preference)
        .when(never_shown),
    Setting::new("appearance.theme.light", Page::Appearance, "Theme", "Light theme slot", Def::Null, Control::Note(""))
        .desc("Optional flat override for the theme used in light mode.")
        .words("theme light slot")
        .on_change(crate::theme::apply_preference)
        .when(never_shown),
    Setting::new("appearance.theme_overrides", Page::Appearance, "Theme", "Theme overrides", Def::Null, Control::Note(""))
        .desc("Partial palette or syntax overrides layered over the active theme (global or keyed by theme ID).")
        .words("theme override colors syntax palette custom")
        .on_change(crate::theme::apply_preference)
        .when(never_shown),
    Setting::new("appearance.accent", Page::Appearance, "Theme", "Accent colour", Def::Str("blue"), Control::Custom(controls::accents))
        .words("color colour highlight blue purple pink yellow green graphite")
        .on_change(crate::theme::apply_look),
    Setting::new(
        "appearance.ui_text_size",
        Page::Appearance,
        "Text",
        "Interface text size",
        Def::Int(13),
        Control::Number { min: 10., max: 20., step: 1., unit: "pt" },
    )
    .words("font size zoom bigger smaller ui"),
    Setting::new(
        "appearance.code_font",
        Page::Appearance,
        "Text",
        "Code font",
        Def::Str(crate::theme::MONO_FONT),
        Control::Custom(controls::code_font),
    )
    .words("monospace typeface family editor")
    .on_change(crate::theme::apply_look),
    Setting::new(
        "appearance.code_size",
        Page::Appearance,
        "Text",
        "Code text size",
        Def::Float(12.5),
        Control::Number { min: 8., max: 32., step: 0.5, unit: "pt" },
    )
    .words("font size editor terminal")
    .on_change(crate::theme::apply_look),
    Setting::new("appearance.line_height", Page::Appearance, "Text", "Line height", Def::Float(1.6), Control::Select(LINE_HEIGHTS))
        .words("spacing rows leading editor")
        .on_change(crate::theme::apply_look),
    Setting::new("appearance.ligatures", Page::Appearance, "Text", "Combine symbols like => and !=", Def::Bool(true), Control::Toggle)
        .desc("Font ligatures.")
        .words("ligatures arrows")
        .on_change(crate::theme::apply_look),
    Setting::new("appearance.density", Page::Appearance, "Window", "Density", Def::Str("default"), Control::Segmented(DENSITIES))
        .desc("Compact fits more on small screens; Comfortable adds extra breathing room.")
        .words("compact default comfortable spacing rows small screen density")
        .on_change(crate::theme::apply_look),
    Setting::new(
        "appearance.component_preview",
        Page::Appearance,
        "Window",
        "Component Preview",
        Def::Null,
        Control::Custom(controls::component_preview_button),
    )
    .desc("Inspect Dove's UI kit primitives live across themes and densities.")
    .words("component preview storybook design system kit tokens"),
    Setting::new("appearance.file_icons", Page::Appearance, "Window", "File type icons", Def::Bool(true), Control::Toggle)
        .words("icons files tabs tree")
        .on_change(crate::theme::apply_look),
    Setting::new(
        "appearance.agent_labels",
        Page::Appearance,
        "Window",
        "Show which agent touched a file",
        Def::Bool(true),
        Control::Toggle,
    )
    .desc("Coloured labels in Files and tabs.")
    .words("worker reviewer tester badge tag")
    .on_change(crate::theme::apply_look),
    Setting::new("appearance.panes_overview", Page::Appearance, "Window", "All panes overview", Def::Bool(true), Control::Toggle)
        .desc("Ctrl Tab zooms out to every open pane as cards, to jump to one fast.")
        .words("nest overview ctrl tab navigation switch panes")
        .legacy("/nest_enabled"),
    Setting::new(
        "appearance.panes_overview_opens",
        Page::Appearance,
        "Window",
        "The overview opens",
        Def::Str("Hold"),
        Control::Segmented(OPENS_AS),
    )
    .desc("Hold: while Ctrl is down, let go to jump. Toggle: until you pick a pane or press Esc.")
    .words("nest overview hold toggle navigation")
    .legacy("/nest_opens_as"),
    Setting::new(COLLAPSE_LONG_MESSAGES, Page::Appearance, "Chat", "Collapse long messages you send", Def::Bool(true), Control::Toggle)
        .desc("Long messages start collapsed to a few lines. Click Show more to open one, or turn off to show in full.")
        .words("chat message bubble collapse fold expand long paste prompt show more")
        .on_change(|cx| cx.refresh_windows()),
    Setting::new("appearance.smooth_caret", Page::Appearance, "Motion", "Smooth caret", Def::Bool(true), Control::Toggle)
        .desc("The caret glides to where it moves instead of jumping.")
        .words("animation cursor")
        .legacy("/smooth_caret")
        .on_change(crate::motion::apply_motion),
    Setting::new("appearance.smooth_scroll", Page::Appearance, "Motion", "Smooth scrolling", Def::Bool(true), Control::Toggle)
        .desc("Wheel and keyboard scrolling ease to a stop instead of stepping.")
        .words("animation scroll")
        .legacy("/smooth_scroll")
        .on_change(crate::motion::apply_motion),
    Setting::new("appearance.typing_animation", Page::Appearance, "Motion", "Typing animation", Def::Bool(true), Control::Toggle)
        .desc("Characters you type ease in as they appear.")
        .words("animation fade")
        .legacy("/typing_animation")
        .on_change(crate::motion::apply_motion),
    Setting::new("appearance.pace", Page::Appearance, "Motion", "Pace", Def::Str("Balanced"), Control::Segmented(PACES))
        .desc("How fast motion runs. Calm slows every animation down, Fast cuts them to 80 ms.")
        .words("animation speed motion")
        .legacy("/pace")
        .on_change(crate::motion::apply_pace),
    Setting::new("appearance.less_motion", Page::Appearance, "Accessibility", "Less motion", Def::Bool(false), Control::Toggle)
        .desc("No sliding panels or moving wires.")
        .words("animation reduce motion accessibility")
        .on_change(crate::motion::apply_motion),
    Setting::new("appearance.strong_focus", Page::Appearance, "Accessibility", "Stronger focus rings", Def::Bool(false), Control::Toggle)
        .desc("3 px and higher contrast.")
        .words("keyboard focus ring outline contrast accessibility")
        .on_change(|cx| cx.refresh_windows()),
    Setting::new(
        "appearance.color_blind_mode",
        Page::Appearance,
        "Accessibility",
        "Colour-blind diff palette",
        Def::Bool(false),
        Control::Toggle,
    )
    .desc("Shifts added diff green toward cyan-blue in OKLCH for red-green colour vision.")
    .words("color blind colour blind deuteranopia protanopia diff green blue accessibility")
    .on_change(crate::theme::apply_look),
    Setting::new(
        "appearance.a11y_code_size",
        Page::Appearance,
        "Accessibility",
        "Code text size",
        Def::Null,
        Control::Custom(controls::code_size),
    )
    .desc("The same as Text › Code text size.")
    .words("font size bigger larger editor accessibility"),
    Setting::new(
        "appearance.read_progress",
        Page::Appearance,
        "Accessibility",
        "Read agents' progress",
        Def::Str("needs"),
        Control::Select(READ_OUT),
    )
    .desc(if cfg!(target_os = "macos") {
        "What VoiceOver reads out as agents work."
    } else if cfg!(windows) {
        "What Narrator or NVDA reads out as agents work."
    } else {
        "What Orca reads out as agents work."
    })
    .words("screen reader narrator nvda announce accessibility"),
    Setting::new("appearance.graphics", Page::Appearance, "Graphics", "Graphics adapter", Def::Null, Control::Block(controls::graphics))
        .words("gpu graphics card adapter software rendering lean")
        .when(|cx| crate::lean::graphics(cx).is_some()),
    Setting::new("appearance.lean_look", Page::Appearance, "Graphics", "Lean look", Def::Bool(true), Control::Toggle)
        .desc("Without a graphics card: no motion and a caret that does not blink, whatever Motion says.")
        .words("performance slow software gpu")
        .legacy("/lean_look")
        .restart()
        .when(software_adapter),
    Setting::new(CODE_LAYOUT_ID, Page::Appearance, "Layout", "Code layout", Def::Null, Control::Note(""))
        .legacy("/code_layout")
        .when(never_shown),
];
