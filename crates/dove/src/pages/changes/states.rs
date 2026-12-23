//! What the view says when there is no repository ("dove isn't using Git
//! yet", with Start using Git), and the question "Undo changes…" asks beside
//! a file before it throws your work away.

use gpui_kit::assets::IconName;
use gpui_kit::*;

use super::{ChangesPage, Dialog, Undone, files::empty_note, side::report};
use crate::{
    kit::{Btn, Control as _},
    theme::{Tokens, tokens},
};

impl ChangesPage {
    pub(super) fn render_no_git(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let folder = self.deps.project.read(cx).root().to_path_buf();
        let home = dove_os::paths::home_dir()
            .and_then(|home| folder.strip_prefix(&home).ok().map(|rest| format!("~/{}", rest.to_string_lossy().replace('\\', "/"))));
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
                empty_note(
                    IconName::GitBranch,
                    t.surface_subtle,
                    t.text_secondary,
                    "dove isn't using Git yet",
                    "Git keeps a history of your changes, so you can go back to any point and work with others. Agents work either way.",
                    360.,
                    &t,
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .pt(px(4.))
                        .child(Btn::new("changes-git-init", "Start using Git").primary().large().on_click(cx.listener(
                            move |_, _, window, cx| {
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
                            },
                        )))
                        .child(
                            Btn::new("changes-git-clone", "Clone a project instead")
                                .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::OpenFolder), cx)),
                        ),
                )
                .child(div().text_size(px(11.5)).text_color(t.text_faint).child(format!("Runs git init in {shown}. Nothing is uploaded."))),
            )
            .into_any_element()
    }

    pub(super) fn render_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        type Confirm = std::rc::Rc<dyn Fn(&mut ChangesPage, &mut Window, &mut Context<ChangesPage>)>;
        let (id, at, title, counts, note, label, confirm): (&str, Point<Pixels>, String, Option<Div>, SharedString, &str, Confirm) =
            match self.dialog.as_ref()? {
                Dialog::UndoMine { path, added, removed, at } => {
                    let (name, _) = super::model::name_and_folder(path);
                    let path = path.clone();
                    let counts = div()
                        .flex()
                        .gap(px(6.))
                        .text_size(px(12.))
                        .child(div().text_color(t.green).child(format!("+{added}")))
                        .child(div().text_color(t.red).child(format!("\u{2212}{removed}")))
                        .child(div().text_color(t.text_muted).child("· not committed"));
                    let confirm: Confirm = std::rc::Rc::new(move |this, window, cx| this.undo_mine(path.clone(), window, cx));
                    (
                        "changes-undo",
                        *at,
                        format!("Undo your changes to {name}?"),
                        Some(counts),
                        "You can bring them back from History for 30 minutes.".into(),
                        "Undo changes",
                        confirm,
                    )
                }
                Dialog::DeleteBranch { name, at, note } => {
                    let branch = name.clone();
                    let confirm: Confirm = std::rc::Rc::new(move |this, window, cx| this.force_delete_branch(branch.clone(), window, cx));
                    ("changes-delete-branch", *at, format!("Delete {name}?"), None, note.clone().into(), "Delete branch", confirm)
                }
            };
        Some(
            deferred(
                anchored().position(at).snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id(SharedString::from(format!("{id}-dialog")))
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
                        .border_color(t.border_default)
                        .shadow(vec![Tokens::drop_shadow(&t, 14., 36., 0xb0)])
                        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                        .children(counts)
                        .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(note))
                        .child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .child(div().flex_1())
                                .child(Btn::new(SharedString::from(format!("{id}-cancel")), "Cancel").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    },
                                )))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("{id}-confirm")))
                                        .control(accesskit::Role::Button, label, &t)
                                        .flex()
                                        .items_center()
                                        .h(px(21.))
                                        .px(px(10.))
                                        .rounded(px(6.))
                                        .bg(t.danger)
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.on_danger)
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, window, cx| confirm(this, window, cx)))
                                        .child(label),
                                ),
                        ),
                ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// Delete asked for branch `name` (at `at`): read what deleting it
    /// loses, then delete it at once when nothing, or ask, naming what goes
    /// (its commits not in the trunk, its worktree and the files left
    /// uncommitted there).
    pub(super) fn ask_delete_branch(&mut self, name: String, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let job = cx.background_executor().spawn({
            let name = name.clone();
            async move { dove_git::sync::branch_loss(&root, &name) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let loss = job.await;
            let _ = this.update_in(cx, |this, window, cx| match loss {
                Ok(loss) if loss.nothing() => {
                    this.run_git("Deleting the branch", move |root| dove_git::sync::delete_branch(&root, &name), report, window, cx)
                }
                Ok(loss) => {
                    this.dialog = Some(Dialog::DeleteBranch { name, at, note: loss.question() });
                    cx.notify();
                }
                Err(error) => Self::fail(window, cx, format!("{error:#}")),
            });
        })
        .detach();
    }

    /// Delete the branch whose work is merged nowhere, as asked; the toast
    /// names the commit it pointed to.
    fn force_delete_branch(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        let deleted = name.clone();
        self.run_git(
            "Deleting the branch",
            move |root| dove_git::sync::force_delete_branch(&root, &name),
            move |_, result, window, cx| match result {
                Ok(tip) => crate::workspace::notify(
                    window,
                    cx,
                    crate::project::NoticeLevel::Success,
                    format!("Deleted {deleted} (it was at {})", &tip[..tip.len().min(7)]),
                ),
                Err(error) => Self::fail(window, cx, format!("{error:#}")),
            },
            window,
            cx,
        );
    }

    /// Put your file back as the last commit has it (removing it when the
    /// commit doesn't), keeping what it held to bring back.
    fn undo_mine(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        let tracked =
            self.deps
                .project
                .read(cx)
                .git()
                .and_then(|git| {
                    git.files.iter().find(|file| file.path == path).map(|file| {
                        file.unstaged != Some(dove_git::ChangeKind::Untracked) && file.staged != Some(dove_git::ChangeKind::Added)
                    })
                })
                .unwrap_or(true);
        let keep = path.clone();
        self.run_git(
            "Undoing",
            move |root| {
                let file = root.join(&path);
                let one = std::slice::from_ref(&path);
                // A staged rename goes back under its old name: that file changes too.
                let mut touched = vec![file.clone()];
                if tracked {
                    touched.extend(dove_git::staged_renames_from(&root, one)?.iter().map(|old| root.join(old)));
                }
                let (files, undone) = crate::changes::snapshotted(&touched, || -> anyhow::Result<()> {
                    if tracked {
                        dove_git::restore(&root, "HEAD", one)?;
                    } else {
                        let _ = dove_git::unstage(&root, one);
                        std::fs::remove_file(&file)?;
                    }
                    Ok(())
                });
                undone.map(|()| files)
            },
            move |this, result, window, cx| match result {
                Ok(files) => this.undone.push(Undone { path: keep.clone(), files, at: std::time::Instant::now() }),
                Err(error) => Self::fail(window, cx, format!("{error:#}")),
            },
            window,
            cx,
        );
    }
}
