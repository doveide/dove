//! A package's own page, the first a package opens on: what it is (an
//! Android app's package, version, SDK levels and components; an update's
//! device, version and build) and what it holds. Its parts open from the
//! sidebar's CONTENTS tree.

use std::rc::Rc;

use dove_binary::wire::{apk::ComponentKind, units::size_label};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Contents, Kind, contents::Container, parts};
use crate::{
    binary::session::{BinaryKey, BinarySession, Page, Shown, Stop},
    pages::binary::document::{Crumb, Document, DocumentId, DocumentView, Kind as DocumentKind},
    theme::{Tokens, tokens},
};

pub const KIND: DocumentKind = DocumentKind { name: Kind::Overview.name(), open };

fn open(id: &DocumentId, session: &Entity<BinarySession>, _: &mut Window, cx: &mut App) -> Option<Rc<dyn DocumentView>> {
    let contents = super::contents(session, id.binary, cx)?;
    let doc = cx.new(|cx| PackageDocument::new(session.clone(), id.binary, contents, cx));
    Some(Rc::new(doc))
}

pub struct PackageDocument {
    session: Entity<BinarySession>,
    key: BinaryKey,
    contents: Entity<Contents>,
    focus_handle: FocusHandle,
    _subscription: Subscription,
}

impl PackageDocument {
    fn new(session: Entity<BinarySession>, key: BinaryKey, contents: Entity<Contents>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&contents, |_, _, cx| cx.notify());
        Self { session, key, contents, focus_handle: cx.focus_handle(), _subscription: subscription }
    }

    fn name(&self, cx: &App) -> SharedString {
        self.session.read(cx).get(self.key).map(|binary| binary.name.clone()).unwrap_or_default()
    }

    fn render_body(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let mut lines: Vec<(SharedString, SharedString)> = Vec::new();
        let container = self.contents.read(cx).container();
        let manifest = match container {
            Container::Apk => self.contents.update(cx, |contents, cx| contents.manifest(cx)),
            _ => None,
        };
        let contents = self.contents.read(cx);
        lines.push(("Contains".into(), contents.summary()));
        if let Some(parts) = contents.components() {
            if !parts.product_types.is_empty() {
                lines.push(("Device".into(), parts.product_types.join(", ").into()));
            }
            if let Some(version) = &parts.version {
                lines.push((
                    "Version".into(),
                    format!("{version}{}", parts.build.as_ref().map(|build| format!(" ({build})")).unwrap_or_default()).into(),
                ));
            }
            lines.push(("Parts".into(), format!("{} files", parts.total).into()));
        }
        let mut components = Vec::new();
        match manifest {
            Some(Ok(manifest)) => {
                lines.push(("Package".into(), manifest.package.clone().into()));
                if let Some(version) = &manifest.version_name {
                    lines.push((
                        "Version".into(),
                        format!("{version}{}", manifest.version_code.as_ref().map(|code| format!(" ({code})")).unwrap_or_default()).into(),
                    ));
                }
                if let Some(min) = &manifest.min_sdk {
                    lines.push((
                        "Android".into(),
                        format!(
                            "API {min}{}",
                            manifest.target_sdk.as_ref().map(|target| format!(", targets API {target}")).unwrap_or_default()
                        )
                        .into(),
                    ));
                }
                lines.push(("Permissions".into(), manifest.permissions.len().to_string().into()));
                components = manifest.components.clone();
            }
            Some(Err(message)) => lines.push(("Manifest".into(), message)),
            None => {}
        }
        let label = |text: SharedString| div().w(px(110.)).flex_none().text_size(px(12.)).text_color(t.text_muted).child(text);
        v_flex()
            .id("binary-package-body")
            .size_full()
            .overflow_y_scroll()
            .gap(px(6.))
            .py(px(16.))
            .px(px(20.))
            .children(lines.into_iter().map(|(name, value)| {
                h_flex().gap(px(12.)).child(label(name)).child(div().text_size(px(12.)).text_color(t.text).child(value))
            }))
            .when(!components.is_empty(), |body| {
                body.child(div().pt(px(12.)).text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Components"))
                    .children(components.into_iter().map(|component| {
                        let kind = match component.kind {
                            ComponentKind::Activity => "activity",
                            ComponentKind::Service => "service",
                            ComponentKind::Receiver => "receiver",
                            ComponentKind::Provider => "provider",
                        };
                        h_flex()
                            .gap(px(12.))
                            .child(label(kind.into()))
                            .child(
                                div()
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(11.5))
                                    .text_color(t.text)
                                    .child(component.class.clone()),
                            )
                            .when_some(component.exposure(), |row, warning| {
                                row.child(div().text_size(px(11.5)).text_color(t.yellow).child(warning))
                            })
                    }))
            })
            .into_any_element()
    }
}

impl Focusable for PackageDocument {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Document for PackageDocument {
    fn id(&self, _: &App) -> DocumentId {
        DocumentId { binary: self.key, kind: KIND.name, key: SharedString::default() }
    }

    fn icon(&self, _: &App) -> IconName {
        IconName::PackageOpen
    }

    fn title(&self, cx: &App) -> SharedString {
        self.name(cx)
    }

    fn crumbs(&self, _: &App) -> Vec<Crumb> {
        vec![Crumb::text("Contents")]
    }

    fn stop(&self, _: &App) -> Stop {
        Stop::Page(Page::new(KIND.name))
    }

    fn shown(&self, cx: &App) -> Shown {
        Shown {
            binary: Some(self.key),
            kind: KIND.name,
            title: self.name(cx),
            status: vec![self.contents.read(cx).kind_label().into()],
            ..Shown::default()
        }
    }

    fn header(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let size = self.session.read(cx).get(self.key).and_then(|binary| binary.facts.as_ref()?.size).map(size_label);
        let kind = self.contents.read(cx).kind_label();
        Some(
            parts::header("binary-package-header", &t)
                .child(parts::title(self.name(cx), &t))
                .child(parts::chip(kind, t.text_secondary))
                .when_some(size, |row, size| row.child(parts::facts(size, &t)))
                .into_any_element(),
        )
    }
}

impl Render for PackageDocument {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        div().id("binary-package").track_focus(&self.focus_handle).size_full().child(self.render_body(&t, cx))
    }
}
