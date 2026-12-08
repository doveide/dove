//! What the view says when there is no repository ("dove isn't using Git
//! yet", with Start using Git), and the question "Undo changes…" asks beside
//! a file before it throws your work away.

use gpui_kit::assets::IconName;
use gpui_kit::*;

use super::{ChangesPage, Dialog, Undone, files::empty_note, side::report};
use crate::{kit::{Btn, Control as _}, theme::{Tokens, tokens}};

impl ChangesPage {
    pub(super) fn render_no_git(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let folder = self.deps.project.read(cx).root().to_path_buf();
        let home = dirs_home().and_then(|home| folder.strip_prefix(&home).ok().map(|rest| format!("~/{}", rest.to_string_lossy().replace('\\', "/"))));
        let shown = home.unwrap_or_else(|| folder.to_string_lossy().into_owned());
        let init = folder.clone();
        div()
            .flex()
            .flex_1()
            .size_full()
            .items_center()
            .justify_center()
            .bg(t.panel_bg)
            .child(
                empty_note(IconName::GitBranch, t.veil(0x0f), t.text_secondary, "dove isn't using Git yet", "Git keeps a history of your changes, so you can go back to any point and work with others. Agents work either way.", 360., &t)
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .pt(px(4.))
                            .child(Btn::new("changes-git-init", "Start using Git").primary().large().on_click(cx.listener(move |_, _, window, cx| {
                                let root = init.clone();
                                let job = cx.background_executor().spawn(async move { dove_git::sync::init(&root) });
                                cx.spawn_in(window, async move |this, cx| {
                                    let result = job.await;
                                    let _ = this.update_in(cx, |this, window, cx| {
                                        report(this, result, window, cx);
                                        this.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                                    });
                                })
                                .detach();
                            })))
                            .child(Btn::new("changes-git-clone", "Clone a project instead").on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::OpenFolder), cx))),
                    )
                    .child(div().text_size(px(11.5)).text_color(t.text_faint).child(format!("Runs git init in {shown}. Nothing is uploaded."))),
            )
            .into_any_element()
    }

    pub(super) fn render_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Dialog::UndoMine { path, added, removed, at } = self.dialog.as_ref()?;
        let t = tokens(cx);
        let (name, _) = super::model::name_and_folder(path);
        let path = path.clone();
        Some(
            deferred(
                anchored().position(*at).snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id("changes-undo-dialog")
                        .occlude()
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.dialog = None;
                            cx.notify();
                        }))
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .w(px(300.))
                        .py(px(12.))
                        .px(px(14.))
                        .rounded(px(10.))
                        .bg(t.raised_bg)
                        .border_1()
                        .border_color(t.veil(0x1f))
                        .shadow(vec![Tokens::drop_shadow(&t, 14., 36., 0xb0)])
                        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(format!("Undo your changes to {name}?")))
                        .child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .text_size(px(12.))
                                .child(div().text_color(t.green).child(format!("+{added}")))
                                .child(div().text_color(t.red).child(format!("\u{2212}{removed}")))
                                .child(div().text_color(t.text_muted).child("· not committed")),
                        )
                        .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child("You can bring them back from History for 30 minutes."))
                        .child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .child(div().flex_1())
                                .child(Btn::new("changes-undo-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                })))
                                .child(
                                    div()
                                        .id("changes-undo-confirm")
                                        .control(accesskit::Role::Button, "Undo changes", &t)
                                        .flex()
                                        .items_center()
                                        .h(px(21.))
                                        .px(px(10.))
                                        .rounded(px(6.))
                                        .bg(t.red)
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(white())
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, window, cx| this.undo_mine(path.clone(), window, cx)))
                                        .child("Undo changes"),
                                ),
                        ),
                ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// Put your file back as the last commit has it (removing it when the
    /// commit doesn't), keeping what it held to bring back.
    fn undo_mine(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        let tracked = self.deps.project.read(cx).git().and_then(|git| git.files.iter().find(|file| file.path == path).map(|file| file.unstaged != Some(dove_git::ChangeKind::Untracked) && file.staged != Some(dove_git::ChangeKind::Added))).unwrap_or(true);
        let keep = path.clone();
        self.run_git(
            "Undoing",
            move |root| {
                let file = root.join(&path);
                let bytes = std::fs::read(&file).ok();
                if tracked {
                    dove_git::restore(&root, "HEAD", std::slice::from_ref(&path))?;
                } else {
                    let _ = dove_git::unstage(&root, std::slice::from_ref(&path));
                    std::fs::remove_file(&file)?;
                }
                Ok(bytes)
            },
            move |this, result, window, cx| match result {
                Ok(bytes) => this.undone.push(Undone { path: keep.clone(), bytes, at: std::time::Instant::now() }),
                Err(error) => Self::fail(window, cx, format!("{error:#}")),
            },
            window,
            cx,
        );
    }
}

fn dirs_home() -> Option<std::path::PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(Into::into)
}
