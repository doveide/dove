use gpui::{
    Action, AsKeystroke, FocusHandle, Half, InteractiveElement as _, IntoElement, KeyBinding,
    KeyContext, Keystroke, ParentElement as _, RenderOnce, SharedString, StyleRefinement, Styled,
    Window, div, prelude::FluentBuilder as _, relative,
};
use smallvec::SmallVec;

use gpui_base::TestTextExt as _;

use crate::{ActiveTheme, StyledExt};

/// A tag for displaying keyboard keybindings.
#[derive(IntoElement, Clone, Debug)]
pub struct Kbd {
    style: StyleRefinement,
    stroke: Keystroke,
    appearance: bool,
    outline: bool,
}

impl From<Keystroke> for Kbd {
    fn from(stroke: Keystroke) -> Self {
        Self {
            style: StyleRefinement::default(),
            stroke,
            appearance: true,
            outline: false,
        }
    }
}

impl Kbd {
    /// Create a new Kbd element with the given [`Keystroke`].
    pub fn new(stroke: Keystroke) -> Self {
        Self {
            style: StyleRefinement::default(),
            stroke,
            appearance: true,
            outline: false,
        }
    }

    /// The keystroke this tag shows.
    pub(crate) fn keystroke(&self) -> &Keystroke {
        &self.stroke
    }

    /// Set the appearance of the keybinding, default is `true`.
    pub fn appearance(mut self, appearance: bool) -> Self {
        self.appearance = appearance;
        self
    }

    /// Use outline style for the keybinding, default is `false`.
    pub fn outline(mut self) -> Self {
        self.outline = true;
        self
    }

    /// Return the first keybinding for the given action and context.
    pub fn binding_for_action(
        action: &dyn Action,
        context: Option<&str>,
        window: &Window,
    ) -> Option<Self> {
        let key_context = context.and_then(|context| KeyContext::parse(context).ok());
        let binding = match key_context {
            Some(context) => {
                window.highest_precedence_binding_for_action_in_context(action, context)
            }
            None => window.highest_precedence_binding_for_action(action),
        }?;

        Self::from_binding(&binding)
    }

    /// Return the first keybinding for the given action and focus handle.
    ///
    /// GPUI resolves the handle in the previously rendered frame, so this
    /// finds nothing for a handle whose element is drawn for the first time
    /// in the current frame.
    pub fn binding_for_action_in(
        action: &dyn Action,
        focus_handle: &FocusHandle,
        window: &Window,
    ) -> Option<Self> {
        let binding = window.highest_precedence_binding_for_action_in(action, focus_handle)?;
        Self::from_binding(&binding)
    }

    /// Return the first keybinding for the given action that was registered
    /// without a key context, so it applies wherever focus is.
    pub fn global_binding_for_action(action: &dyn Action, window: &Window) -> Option<Self> {
        let binding = window
            .highest_precedence_binding_for_action_in_context(action, KeyContext::default())?;
        Self::from_binding(&binding)
    }

    fn from_binding(binding: &KeyBinding) -> Option<Self> {
        let key = binding.keystrokes().first()?;
        Some(Self::new(key.as_keystroke().clone()))
    }

    /// Return the Platform specific keybinding string by KeyStroke
    ///
    /// macOS: https://support.apple.com/en-us/HT201236
    /// Windows: https://support.microsoft.com/en-us/windows/keyboard-shortcuts-in-windows-dcc61a57-8ff0-cffe-9796-cb9706c75eec
    pub fn format(key: &Keystroke) -> String {
        #[cfg(target_os = "macos")]
        const SEPARATOR: &str = "";
        #[cfg(not(target_os = "macos"))]
        const SEPARATOR: &str = "+";

        let parts = Self::parts(key);
        let mut text = String::new();
        for (ix, part) in parts.iter().enumerate() {
            if ix > 0 {
                text.push_str(SEPARATOR);
            }
            text.push_str(part);
        }
        text
    }

    /// dove patch (popup style): the modifiers and the key of `key`, one
    /// entry each, in the platform's order and names (`Ctrl`, `Shift`, `P`),
    /// for drawing one keycap per part. [`Self::format`] joins them.
    pub fn parts(key: &Keystroke) -> SmallVec<[SharedString; 4]> {
        let mut parts: SmallVec<[SharedString; 4]> = SmallVec::new();

        // The key map order in macOS is: ⌃⌥⇧⌘
        // And in Windows is: Ctrl+Alt+Shift+Win

        if key.modifiers.control {
            #[cfg(target_os = "macos")]
            parts.push("⌃".into());

            #[cfg(not(target_os = "macos"))]
            parts.push("Ctrl".into());
        }

        if key.modifiers.alt {
            #[cfg(target_os = "macos")]
            parts.push("⌥".into());

            #[cfg(not(target_os = "macos"))]
            parts.push("Alt".into());
        }

        if key.modifiers.shift {
            #[cfg(target_os = "macos")]
            parts.push("⇧".into());

            #[cfg(not(target_os = "macos"))]
            parts.push("Shift".into());
        }

        if key.modifiers.platform {
            #[cfg(target_os = "macos")]
            parts.push("⌘".into());

            #[cfg(not(target_os = "macos"))]
            parts.push("Win".into());
        }

        let key_str = key.key.as_str();
        let named: Option<&'static str> = match key_str {
            #[cfg(target_os = "macos")]
            "ctrl" => Some("⌃"),
            #[cfg(not(target_os = "macos"))]
            "ctrl" => Some("Ctrl"),
            #[cfg(target_os = "macos")]
            "alt" => Some("⌥"),
            #[cfg(not(target_os = "macos"))]
            "alt" => Some("Alt"),
            #[cfg(target_os = "macos")]
            "shift" => Some("⇧"),
            #[cfg(not(target_os = "macos"))]
            "shift" => Some("Shift"),
            #[cfg(target_os = "macos")]
            "cmd" => Some("⌘"),
            #[cfg(not(target_os = "macos"))]
            "cmd" => Some("Win"),
            #[cfg(target_os = "macos")]
            "space" => Some("Space"),
            #[cfg(target_os = "macos")]
            "backspace" => Some("⌫"),
            #[cfg(not(target_os = "macos"))]
            "backspace" => Some("Backspace"),
            #[cfg(target_os = "macos")]
            "delete" => Some("⌫"),
            #[cfg(not(target_os = "macos"))]
            "delete" => Some("Delete"),
            #[cfg(target_os = "macos")]
            "escape" => Some("⎋"),
            #[cfg(not(target_os = "macos"))]
            "escape" => Some("Esc"),
            #[cfg(target_os = "macos")]
            "enter" => Some("⏎"),
            #[cfg(not(target_os = "macos"))]
            "enter" => Some("Enter"),
            "pagedown" => Some("Page Down"),
            "pageup" => Some("Page Up"),
            #[cfg(target_os = "macos")]
            "left" => Some("←"),
            #[cfg(not(target_os = "macos"))]
            "left" => Some("Left"),
            #[cfg(target_os = "macos")]
            "right" => Some("→"),
            #[cfg(not(target_os = "macos"))]
            "right" => Some("Right"),
            #[cfg(target_os = "macos")]
            "up" => Some("↑"),
            #[cfg(not(target_os = "macos"))]
            "up" => Some("Up"),
            #[cfg(target_os = "macos")]
            "down" => Some("↓"),
            #[cfg(not(target_os = "macos"))]
            "down" => Some("Down"),
            _ => None,
        };
        let key_label: SharedString = match named {
            Some(named) => named.into(),
            None if key_str.len() == 1 => key_str.to_uppercase().into(),
            None => {
                let mut chars = key_str.chars();
                match chars.next() {
                    Some(first_char) => {
                        format!("{}{}", first_char.to_uppercase(), chars.as_str()).into()
                    }
                    None => SharedString::default(),
                }
            }
        };
        parts.push(key_label);
        parts
    }
}

impl Styled for Kbd {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for Kbd {
    fn render(self, _: &mut gpui::Window, cx: &mut gpui::App) -> impl gpui::IntoElement {
        if !self.appearance {
            return Self::format(&self.stroke).into_any_element();
        }

        div()
            // Lets a test ask whether a given shortcut hint was painted this
            // frame; a no-op outside test-support builds.
            .debug_selector(|| format!("kbd:{}", self.stroke.unparse(cx.platform_info().os)))
            .text_color(cx.theme().muted_foreground)
            .bg(cx.theme().tokens.muted)
            .when(self.outline, |this| {
                this.border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().tokens.background)
            })
            .py_0p5()
            .px_1()
            .min_w_5()
            .text_center()
            .rounded(cx.theme().radius.half())
            .line_height(relative(1.))
            .text_xs()
            .whitespace_normal()
            .flex_shrink_0()
            .refine_style(&self.style)
            .child(Self::format(&self.stroke))
            .test_text(Self::format(&self.stroke))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_format() {
        use super::Kbd;
        use gpui::Keystroke;

        if cfg!(target_os = "macos") {
            assert_eq!(Kbd::format(&Keystroke::parse("cmd-a").unwrap()), "⌘A");
            assert_eq!(Kbd::format(&Keystroke::parse("cmd--").unwrap()), "⌘-");
            assert_eq!(Kbd::format(&Keystroke::parse("cmd-+").unwrap()), "⌘+");
            assert_eq!(Kbd::format(&Keystroke::parse("cmd-enter").unwrap()), "⌘⏎");
            assert_eq!(Kbd::format(&Keystroke::parse("cmd-f12").unwrap()), "⌘F12");
            assert_eq!(
                Kbd::format(&Keystroke::parse("shift-pagedown").unwrap()),
                "⇧Page Down"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("shift-pageup").unwrap()),
                "⇧Page Up"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("shift-space").unwrap()),
                "⇧Space"
            );
            assert_eq!(Kbd::format(&Keystroke::parse("cmd-ctrl-a").unwrap()), "⌃⌘A");
            assert_eq!(
                Kbd::format(&Keystroke::parse("cmd-alt-backspace").unwrap()),
                "⌥⌘⌫"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("shift-delete").unwrap()),
                "⇧⌫"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("cmd-ctrl-shift-a").unwrap()),
                "⌃⇧⌘A"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("cmd-ctrl-shift-alt-a").unwrap()),
                "⌃⌥⇧⌘A"
            );
        } else {
            assert_eq!(Kbd::format(&Keystroke::parse("a").unwrap()), "A");
            assert_eq!(Kbd::format(&Keystroke::parse("ctrl-a").unwrap()), "Ctrl+A");
            assert_eq!(
                Kbd::format(&Keystroke::parse("shift-space").unwrap()),
                "Shift+Space"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("ctrl-alt-a").unwrap()),
                "Ctrl+Alt+A"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("ctrl-alt-shift-a").unwrap()),
                "Ctrl+Alt+Shift+A"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("ctrl-alt-shift-win-a").unwrap()),
                "Ctrl+Alt+Shift+Win+A"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("ctrl-shift-backspace").unwrap()),
                "Ctrl+Shift+Backspace"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("alt-delete").unwrap()),
                "Alt+Delete"
            );
            assert_eq!(
                Kbd::format(&Keystroke::parse("alt-tab").unwrap()),
                "Alt+Tab"
            );
        }
    }
}
