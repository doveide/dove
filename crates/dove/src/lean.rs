//! The lean look: what dove gives up by itself where no graphics card draws
//! it.
//!
//! On a virtual desktop or a remote session without a GPU, Windows hands dove
//! the software adapter (Microsoft Basic Render Driver) and every pixel is
//! computed on the processor. The renderer then repaints only what changed
//! (vendor/README.md, "partial repaint"), and dove stops spending pixels on
//! looks: the window is opaque ([`Material::Solid`]) whatever the Material
//! setting says, nothing animates (`App::set_reduce_motion`, and the caret,
//! scroll and typing motion off) and the caret does not blink, so a window at
//! rest draws nothing.
//!
//! Which adapter draws is known once a window has its renderer, so [`detect`]
//! runs as the first window opens, before its first frame. The saved Material
//! and motion settings are not touched. Settings shows the adapter and, on a
//! software one, a switch (`Settings::lean_look`) read at launch, as Material
//! is.
//!
//! Motion is also off when Windows has "Animation effects" switched off
//! (`SPI_GETCLIENTAREAANIMATION`), with any adapter: `gpui_kit::init` reads
//! that into `App::reduce_motion` at launch (gpui-base, `reduce_motion.rs`).

use gpui_kit::{
    base::input::{CursorBlink, InputMotion},
    component::Theme,
    *,
};

use crate::{settings::Material, theme};

/// The graphics adapter dove draws on.
#[derive(Clone, Debug, PartialEq)]
pub struct Graphics {
    /// Its name as the system reports it ("NVIDIA RTX A3000 Laptop GPU",
    /// "Microsoft Basic Render Driver").
    pub adapter: SharedString,
    /// Whether it is a software one, drawing on the processor.
    pub software: bool,
}

#[derive(Default)]
struct Lean {
    /// The stored switch: whether dove may take the lean look.
    allowed: bool,
    /// `None` until the first window opened.
    graphics: Option<Graphics>,
    on: bool,
}

impl Global for Lean {}

impl Lean {
    /// Notes the adapter; whether the lean look is on with it.
    fn adopt(&mut self, graphics: Graphics) -> bool {
        self.on = graphics.software && self.allowed;
        self.graphics = Some(graphics);
        self.on
    }

    fn material(&self, stored: Material) -> Material {
        if self.on { Material::Solid } else { stored }
    }
}

/// At launch, before any window. `allowed` is `Settings::lean_look`.
pub fn init(allowed: bool, cx: &mut App) {
    cx.set_global(Lean {
        allowed,
        ..Default::default()
    });
}

/// The adapter dove draws on; `None` before the first window opened.
pub fn graphics(cx: &App) -> Option<&Graphics> {
    cx.try_global::<Lean>()?.graphics.as_ref()
}

/// Whether the lean look is on.
pub fn is_on(cx: &App) -> bool {
    cx.try_global::<Lean>().is_some_and(|lean| lean.on)
}

/// The material dove's windows and tokens are made of: `stored` (the
/// setting), or Solid on Windows 10 ([`Material::on_this_system`]) and under
/// the lean look.
pub fn material(stored: Material, cx: &App) -> Material {
    let stored = stored.on_this_system();
    cx.try_global::<Lean>()
        .map_or(stored, |lean| lean.material(stored))
}

/// As the first window opens: asks its renderer which adapter draws, and on
/// a software one (unless the setting forbids it) turns the lean look on, for
/// this window and everything opened after it. Later windows change nothing.
pub fn detect(window: &mut Window, cx: &mut App) {
    if graphics(cx).is_some() {
        return;
    }
    let Some(specs) = window.gpu_specs() else {
        return;
    };
    let graphics = Graphics {
        adapter: specs.device_name.into(),
        software: specs.is_software_emulated,
    };
    log::info!(
        "drawing on {}{}",
        graphics.adapter,
        if graphics.software { " (a software adapter)" } else { "" }
    );
    if !cx.default_global::<Lean>().adopt(graphics) {
        return;
    }
    log::info!("no graphics card: the lean look is on");
    cx.set_reduce_motion(true);
    cx.set_global(InputMotion {
        smooth_caret: false,
        smooth_scroll: false,
        typing_animation: false,
    });
    cx.set_global(ScrollMotion { smooth: false });
    Theme::update(cx, |theme| theme.cursor_blink = CursorBlink::steady());
    theme::set_material(Material::Solid, cx);
    window.set_background_appearance(WindowBackgroundAppearance::Opaque);
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn lean(allowed: bool, software: bool) -> Lean {
        let mut lean = Lean {
            allowed,
            ..Default::default()
        };
        lean.adopt(Graphics {
            adapter: "Microsoft Basic Render Driver".into(),
            software,
        });
        lean
    }

    #[test]
    fn a_software_adapter_turns_the_lean_look_on() {
        let lean = lean(true, true);
        assert!(lean.on);
        assert_eq!(lean.material(Material::Glass), Material::Solid);
        assert_eq!(lean.material(Material::Clear), Material::Solid);
    }

    #[test]
    fn a_graphics_card_keeps_the_settings() {
        let lean = lean(true, false);
        assert!(!lean.on);
        assert_eq!(lean.material(Material::Glass), Material::Glass);
    }

    #[test]
    fn the_switch_keeps_the_settings_on_a_software_adapter() {
        let lean = lean(false, true);
        assert!(!lean.on);
        assert_eq!(lean.material(Material::Clear), Material::Clear);
        assert_eq!(lean.graphics.map(|graphics| graphics.software), Some(true));
    }

    #[test]
    fn before_a_window_opened_the_settings_stand() {
        let lean = Lean {
            allowed: true,
            ..Default::default()
        };
        assert_eq!(lean.material(Material::Glass), Material::Glass);
    }
}
