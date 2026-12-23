//! "Start from a template" (frame "Dove IDE · Agents · Flows · templates"):
//! the nine templates that come with Dove, or the community's (GitHub
//! repositories with the `dove-flow` topic, by stars), filtered by kind and
//! searched; the chosen one previewed on the right (its graph, how it
//! works step by step, the models it would use of yours, what a run costs)
//! with Use this template (your own copy, saved) and Change it first (your
//! copy opened in the editor).

use dove_flow::{
    Flow,
    gallery::{CATEGORIES, GALLERY, Gallery},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{FlowsPage, Look, Route, add, button, data, search_field, tile};
use crate::{
    kit::{Role, role_icon},
    theme::{Tokens, tokens, with_alpha},
};

/// What the preview shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chosen {
    Dove(&'static str),
    Community(usize),
}

/// One community repository.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Repo {
    /// `sam-re/dove-flows`.
    pub full_name: String,
    pub owner: String,
    /// What it is called, from its slug: `Ghidra-to-Rust` → "Ghidra to Rust".
    pub name: String,
    pub description: String,
    pub stars: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Community {
    #[default]
    NotRead,
    Reading,
    Read(Vec<Repo>),
    Failed(String),
}

pub(crate) struct GalleryState {
    search: Entity<InputState>,
    query: SharedString,
    /// 0: All, then [`CATEGORIES`].
    category: usize,
    community_shown: bool,
    pub(crate) chosen: Chosen,
    community: Community,
}

impl GalleryState {
    pub fn new(window: &mut Window, cx: &mut Context<FlowsPage>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search templates"));
        Self {
            search,
            query: SharedString::default(),
            category: 0,
            community_shown: false,
            chosen: Chosen::Dove(GALLERY[0].id),
            community: Community::NotRead,
        }
    }

    pub fn subscriptions(&self, _: &mut Window, cx: &mut Context<FlowsPage>) -> Vec<Subscription> {
        vec![cx.subscribe(&self.search, |page, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                page.gallery.query = input.read(cx).value();
                cx.notify();
            }
        })]
    }
}

/// The templates shown for a category (0: all) and a search.
pub(crate) fn shown(category: usize, query: &str) -> Vec<&'static Gallery> {
    let query = query.trim().to_lowercase();
    GALLERY
        .iter()
        .filter(|entry| category == 0 || CATEGORIES.get(category - 1) == Some(&entry.category))
        .filter(|entry| query.is_empty() || entry.name.to_lowercase().contains(&query) || entry.blurb.to_lowercase().contains(&query))
        .collect()
}

/// The repositories GitHub's search returned, most stars first.
pub(crate) fn parse_repos(json: &str) -> Result<Vec<Repo>, String> {
    let value: serde_json::Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let items = value.get("items").and_then(|items| items.as_array()).ok_or("GitHub's answer had no repositories")?;
    let mut repos: Vec<Repo> = items
        .iter()
        .filter_map(|item| {
            Some(Repo {
                full_name: item.get("full_name")?.as_str()?.to_owned(),
                owner: item.get("owner")?.get("login")?.as_str()?.to_owned(),
                name: repo_title(item.get("name")?.as_str()?),
                description: item.get("description").and_then(|text| text.as_str()).unwrap_or_default().to_owned(),
                stars: item.get("stargazers_count").and_then(serde_json::Value::as_u64).unwrap_or(0),
            })
        })
        .collect();
    repos.sort_by_key(|repo| std::cmp::Reverse(repo.stars));
    Ok(repos)
}

/// A repository's slug read as words: dashes and underscores are spaces,
/// the first letter a capital (`flaky-test-hunter` → "Flaky test hunter").
fn repo_title(slug: &str) -> String {
    let words = slug.replace(['-', '_'], " ");
    let words = words.trim();
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// "1.1K", "214".
pub(crate) fn stars(n: u64) -> String {
    if n >= 1000 { format!("{:.1}K", n as f64 / 1000.).replace(".0K", "K") } else { n.to_string() }
}

/// The agents of a template and its cost before it ran: "2 agents · about $0.35".
fn meta(flow: &Flow) -> String {
    let agents: usize = std::iter::once(&flow.graph)
        .chain(flow.swarms.values().map(|swarm| &swarm.graph))
        .flat_map(|graph| &graph.nodes)
        .filter(|node| node.kind.agent().is_some())
        .map(|node| usize::from(data::copies(flow, node)))
        .sum();
    format!("{agents} {} · about {}", if agents == 1 { "agent" } else { "agents" }, data::money(crate::flow_editor::models::run_cost(flow)))
}

/// The role icon of a template's agent: by the role its model follows.
fn role_of(selector: &str) -> Role {
    match selector.split(':').next().unwrap_or_default() {
        "@worker" => Role::Worker,
        "@reviewer" => Role::Reviewer,
        "@runner" => Role::Tester,
        _ => Role::Ai,
    }
}

/// A provider's logo for a `provider/id`, else a globe.
pub(crate) fn brand(model: &str, t: &Tokens) -> Icon {
    match crate::chrome::provider_logo::logo(model, None) {
        Some(logo) => Icon::default().path(logo).size(px(12.)).text_color(t.text),
        None => Icon::new(IconName::Globe).size(px(12.)).text_color(t.text_secondary),
    }
}

impl FlowsPage {
    fn read_community(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.gallery.community, Community::NotRead | Community::Failed(_)) {
            return;
        }
        self.gallery.community = Community::Reading;
        let read = cx.background_executor().spawn(async move {
            add::fetch_text(&format!("{}/search/repositories?q=topic:dove-flow&sort=stars&per_page=30", add::github_api()))
                .and_then(|json| parse_repos(&json))
        });
        cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                this.gallery.community = match result {
                    Ok(repos) => Community::Read(repos),
                    Err(error) => Community::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Use the chosen template: saved as the user's own copy and opened.
    fn use_template(&mut self, change_first: bool, window: &mut Window, cx: &mut Context<Self>) {
        match self.gallery.chosen {
            Chosen::Dove(id) => {
                let Some(flow) = dove_flow::gallery::gallery(id) else { return };
                if change_first {
                    // Your own unsaved copy in the editor.
                    let Some(workspace) = super::workspace(cx) else { return };
                    let name = flow.name.clone();
                    window.defer(cx, move |window, cx| {
                        workspace.update(cx, |workspace, cx| workspace.open_unsaved_flow(flow, Some(name), window, cx))
                    });
                } else {
                    self.create(flow, window, cx);
                    self.go(Route::List, cx);
                }
            }
            Chosen::Community(ix) => {
                let Community::Read(repos) = &self.gallery.community else { return };
                let Some(repo) = repos.get(ix) else { return };
                add::open(Some(format!("https://github.com/{}", repo.full_name)), window, cx);
            }
        }
    }

    pub(crate) fn render_templates(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let state = &self.gallery;
        let options = std::iter::once("All").chain(CATEGORIES.iter().copied());
        let head = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(32.))
                    .child(
                        div()
                            .id("templates-back")
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .h(px(23.))
                            .pl(px(6.))
                            .pr(px(8.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(t.border_strong)
                            .cursor_pointer()
                            .hover(|this| this.bg(t.surface_hover))
                            .child(Icon::new(IconName::ChevronLeft).size(px(12.)).text_color(t.text))
                            .child(div().text_size(px(12.)).text_color(t.text).child("Flows"))
                            .on_click(cx.listener(|this, _, _, cx| this.go(Route::List, cx))),
                    )
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Start from a template"))
                    .child(div().flex_1())
                    .child(search_field(&state.search, 280., 32., &t)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(segmented(
                        "template-filter",
                        options.enumerate().map(|(ix, label)| (label.to_owned(), ix == state.category)).collect(),
                        cx.listener(|this, ix: &usize, _, cx| {
                            this.gallery.category = *ix;
                            this.gallery.community_shown = false;
                            cx.notify();
                        }),
                        &t,
                    ))
                    .child(div().flex_1())
                    .child(segmented(
                        "template-source",
                        vec![
                            (format!("From Dove {}", GALLERY.len()), !state.community_shown),
                            ("Community".to_owned(), state.community_shown),
                        ],
                        cx.listener(|this, ix: &usize, _, cx| {
                            this.gallery.community_shown = *ix == 1;
                            if this.gallery.community_shown {
                                this.read_community(cx);
                                this.gallery.chosen = Chosen::Community(0);
                            } else {
                                this.gallery.chosen = Chosen::Dove(GALLERY[0].id);
                            }
                            cx.notify();
                        }),
                        &t,
                    )),
            );
        let grid = if state.community_shown { self.render_community(cx) } else { self.render_grid(cx) };
        div()
            .flex()
            .size_full()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(16.))
                    .py(px(16.))
                    .px(px(20.))
                    .child(head)
                    .child(div().id("templates-grid").flex_1().min_h_0().overflow_y_scroll().child(grid)),
            )
            .child(self.render_preview(cx))
            .into_any_element()
    }

    fn render_grid(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let templates = shown(self.gallery.category, &self.gallery.query);
        if templates.is_empty() {
            return div().text_size(px(12.5)).text_color(t.text_muted).child("No template matches.").into_any_element();
        }
        let cards: Vec<AnyElement> = templates.iter().map(|entry| self.render_template_card(entry, cx)).collect();
        let mut rows = Vec::new();
        let mut cards = cards.into_iter().peekable();
        while cards.peek().is_some() {
            rows.push(div().flex().gap(px(14.)).children(cards.by_ref().take(3)).into_any_element());
        }
        div().flex().flex_col().gap(px(14.)).children(rows).into_any_element()
    }

    fn render_template_card(&self, entry: &'static Gallery, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(flow) = dove_flow::gallery::gallery(entry.id) else { return div().into_any_element() };
        let chosen = self.gallery.chosen == Chosen::Dove(entry.id);
        let (icon, hue) = data::template_look(entry.id);
        div()
            .id(SharedString::from(format!("template-{}", entry.id)))
            .flex()
            .flex_col()
            .flex_none()
            .w(px(336.))
            .h(px(214.))
            .gap(px(8.))
            .pt(px(10.))
            .px(px(10.))
            .pb(px(12.))
            .rounded(px(12.))
            .when(chosen, |this| this.bg(with_alpha(t.blue, 0x12)).border(px(1.5)).border_color(t.blue))
            .when(!chosen, |this| {
                this.bg(t.raised_bg).border_1().border_color(t.border_subtle).hover(|this| this.border_color(t.border_strong))
            })
            .cursor_pointer()
            .child(super::thumb::thumbnail(&flow, 316., 92., &self.models, &Default::default(), false, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .pt(px(2.))
                    .px(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(Icon::new(icon).size(px(15.)).text_color(hue.color(&t)))
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(entry.name)),
                    )
                    .child(
                        div().h(px(34.)).line_clamp(2).text_size(px(12.)).line_height(px(17.)).text_color(t.text_muted).child(entry.blurb),
                    ),
            )
            .child(div().flex_1())
            .child(div().px(px(4.)).text_size(px(11.5)).text_color(t.text_muted).child(meta(&flow)))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.gallery.chosen = Chosen::Dove(entry.id);
                if event.click_count() == 2 {
                    this.use_template(false, window, cx);
                }
                cx.notify();
            }))
            .into_any_element()
    }

    fn render_community(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let banner = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .py(px(8.))
            .px(px(10.))
            .rounded(px(8.))
            .bg(with_alpha(t.yellow, 0x0f))
            .border_1()
            .border_color(with_alpha(t.yellow, 0x40))
            .child(Icon::new(IconName::ShieldCheck).size(px(15.)).text_color(t.yellow))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .child("Made by other people, not by Dove. You'll see what each one runs before it's added."),
            );
        let body = match &self.gallery.community {
            Community::NotRead | Community::Reading => {
                div().text_size(px(12.5)).text_color(t.text_muted).child("Reading github.com/topics/dove-flow…").into_any_element()
            }
            Community::Failed(error) => div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(div().text_size(px(12.5)).text_color(t.text_muted).child(format!("GitHub didn't answer: {error}")))
                .child(
                    button("community-retry", "Try again", Look::Outline, &t)
                        .on_click(cx.listener(|this, _, _, cx| this.read_community(cx))),
                )
                .into_any_element(),
            Community::Read(repos) if repos.is_empty() => div()
                .text_size(px(12.5))
                .text_color(t.text_muted)
                .child("Nobody has shared a flow with the dove-flow topic yet.")
                .into_any_element(),
            Community::Read(repos) => div()
                .flex()
                .flex_col()
                .rounded(px(9.))
                .bg(t.raised_bg)
                .overflow_hidden()
                .border_1()
                .border_color(t.border_subtle)
                .children(repos.iter().enumerate().map(|(ix, repo)| {
                    let chosen = self.gallery.chosen == Chosen::Community(ix);
                    div()
                        .id(("community", ix))
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .py(px(10.))
                        .px(px(12.))
                        .when(ix > 0, |this| this.border_t_1().border_color(t.border_subtle))
                        .when(chosen, |this| this.bg(with_alpha(t.blue, 0x12)))
                        .cursor_pointer()
                        .child(Icon::new(IconName::Github).size(px(14.)).text_color(t.text_secondary))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(t.text)
                                                .child(repo.name.clone()),
                                        )
                                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("by {}", repo.owner))),
                                )
                                .child(div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(repo.description.clone())),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(4.))
                                .child(Icon::new(IconName::StarFill).size(px(14.)).text_color(t.text_muted))
                                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(stars(repo.stars))),
                        )
                        .child(button(("community-preview", ix), "Preview", Look::Outline, &t).on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.gallery.chosen = Chosen::Community(ix);
                                this.use_template(false, window, cx);
                            },
                        )))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.gallery.chosen = Chosen::Community(ix);
                            cx.notify();
                        }))
                }))
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("from github.com/topics/dove-flow")),
            )
            .child(banner)
            .child(body)
            .into_any_element()
    }

    fn render_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let section = || div().flex().flex_col().flex_none().border_b_1().border_color(t.border_subtle);
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(53.))
            .px(px(16.))
            .bg(t.chrome_bg)
            .border_b_1()
            .border_color(t.border_subtle)
            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Preview"));
        let mut body = div().flex().flex_col().flex_1().min_h_0().bg(t.chrome_bg).border_l_1().border_color(t.border_subtle);
        match self.gallery.chosen {
            Chosen::Dove(id) => {
                let (Some(entry), Some(flow)) = (GALLERY.iter().find(|entry| entry.id == id), dove_flow::gallery::gallery(id)) else {
                    return div().into_any_element();
                };
                let (icon, hue) = data::template_look(id);
                let models: Vec<(String, String, Role)> = data::agents(&flow)
                    .map(|agent| (dove_flow::diff::role_title(&agent.role), agent.model.clone(), role_of(&agent.model)))
                    .collect();
                let roles_only = flow.graph.nodes.iter().filter_map(|node| node.kind.agent()).all(|agent| agent.model.starts_with('@'));
                body = body
                    .child(
                        section()
                            .gap(px(10.))
                            .pt(px(16.))
                            .px(px(16.))
                            .pb(px(14.))
                            .child(super::thumb::thumbnail(&flow, 348., 110., &self.models, &Default::default(), false, cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(Icon::new(icon).size(px(15.)).text_color(hue.color(&t)))
                                    .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(entry.name)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .size(px(14.))
                                            .rounded(px(3.))
                                            .bg(t.mark_bg)
                                            .child(crate::kit::dove_mark(9.35, crate::kit::Ground::Light, &t)),
                                    )
                                    .child(div().text_size(px(12.)).text_color(t.text_muted).child("Comes with Dove")),
                            ),
                    )
                    .child(
                        section()
                            .gap(px(10.))
                            .py(px(14.))
                            .px(px(16.))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text_secondary)
                                    .child("How it works"),
                            )
                            .child(div().flex().flex_col().gap(px(8.)).children(entry.steps.iter().enumerate().map(|(ix, step)| {
                                div()
                                    .flex()
                                    .items_start()
                                    .gap(px(9.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_none()
                                            .items_center()
                                            .justify_center()
                                            .size(px(18.))
                                            .rounded(px(9.))
                                            .bg(t.surface_active)
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text_secondary)
                                            .child((ix + 1).to_string()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(12.5))
                                            .line_height(px(18.))
                                            .text_color(t.text_secondary)
                                            .child(*step),
                                    )
                            }))),
                    )
                    .child(
                        section()
                            .gap(px(6.))
                            .py(px(14.))
                            .px(px(16.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.text_secondary)
                                            .child("Uses your models"),
                                    )
                                    .child(div().flex_1())
                                    .when(roles_only, |this| {
                                        this.child(div().text_size(px(11.)).text_color(t.text_muted).child("from Who does what"))
                                    }),
                            )
                            .children(models.into_iter().map(|(role, model, kind)| {
                                let resolved = self.models.resolve(&model).map(|id| id.to_string()).unwrap_or_default();
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .child(role_icon(kind, 13., &t))
                                    .child(div().text_size(px(12.5)).text_color(t.text).child(role))
                                    .child(div().flex_1())
                                    .child(brand(&resolved, &t))
                                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child(self.models.name(&model)))
                            })),
                    )
                    .child(
                        section()
                            .flex_row()
                            .items_center()
                            .gap(px(7.))
                            .py(px(12.))
                            .px(px(16.))
                            .child(Icon::new(IconName::Wallet).size(px(15.)).text_color(t.text_muted))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(t.text_secondary)
                                    .child(data::range(crate::flow_editor::models::run_cost(&flow))),
                            ),
                    );
            }
            Chosen::Community(ix) => {
                let repo = match &self.gallery.community {
                    Community::Read(repos) => repos.get(ix).cloned(),
                    _ => None,
                };
                if let Some(repo) = repo {
                    body = body.child(
                        section()
                            .gap(px(10.))
                            .pt(px(16.))
                            .px(px(16.))
                            .pb(px(14.))
                            .child(
                                div().flex().items_center().gap(px(8.)).child(tile(IconName::Github, data::Hue::Grey, 26., 8., &t)).child(
                                    div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(repo.name.clone()),
                                ),
                            )
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child(format!(
                                "{} · {} stars",
                                repo.owner,
                                stars(repo.stars)
                            )))
                            .child(
                                div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(repo.description.clone()),
                            ),
                    );
                } else {
                    body = body.child(
                        div().pt(px(16.)).px(px(16.)).text_size(px(12.5)).text_color(t.text_muted).child("Pick one to see what it does."),
                    );
                }
            }
        }
        let community = matches!(self.gallery.chosen, Chosen::Community(_));
        // Nothing picked (the community list is empty or still loading): nothing to use.
        let nothing = match self.gallery.chosen {
            Chosen::Community(ix) => !matches!(&self.gallery.community, Community::Read(repos) if ix < repos.len()),
            Chosen::Dove(_) => false,
        };
        let actions = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(8.))
            .pt(px(12.))
            .px(px(16.))
            .pb(px(14.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(
                div().flex().child(
                    button("template-use", if community { "Look at it before adding" } else { "Use this template" }, Look::Blue, &t)
                        .on_click(cx.listener(|this, _, window, cx| this.use_template(false, window, cx))),
                ),
            )
            .when(!community, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            button("template-change", "Change it first", Look::Outline, &t)
                                .on_click(cx.listener(|this, _, window, cx| this.use_template(true, window, cx))),
                        )
                        .child(div().flex_1())
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Makes your own copy")),
                )
            });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(380.))
            .h_full()
            .child(header)
            .child(body.child(div().flex_1()).when(!nothing, |this| this.child(actions)))
            .into_any_element()
    }
}

/// A row of options, one on: the gallery's filters.
fn segmented(
    id: &'static str,
    options: Vec<(String, bool)>,
    on_pick: impl Fn(&usize, &mut Window, &mut App) + 'static,
    t: &Tokens,
) -> AnyElement {
    let on_pick = std::rc::Rc::new(on_pick);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(7.))
        .bg(t.surface_subtle)
        .children(options.into_iter().enumerate().map(|(ix, (label, on))| {
            let on_pick = on_pick.clone();
            div()
                .id((id, ix))
                .flex()
                .items_center()
                .h(px(21.))
                .px(px(10.))
                .rounded(px(5.))
                .text_size(px(12.))
                .when(on, |this| this.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!on, |this| this.text_color(t.text_secondary).cursor_pointer().hover(|this| this.bg(t.surface_hover)))
                .child(label)
                .on_click(move |_, window, cx| on_pick(&ix, window, cx))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn filters_and_search_narrow_the_templates() {
        assert_eq!(shown(0, "").len(), GALLERY.len());
        let review: Vec<&str> = shown(2, "").iter().map(|entry| entry.id).collect();
        assert_eq!(review, ["review-a-pull-request", "second-opinion"]);
        let found: Vec<&str> = shown(0, "TESTS").iter().map(|entry| entry.id).collect();
        assert!(found.contains(&"fix-failing-tests") && found.contains(&"port-a-file"), "{found:?}");
        assert!(shown(5, "nothing like this").is_empty());
    }

    #[test]
    fn community_repos_read_by_stars() {
        let json = r#"{"items":[
            {"full_name":"orbit-labs/flaky","name":"flaky-test-hunter","owner":{"login":"orbit-labs"},"description":"Runs a test 50 times","stargazers_count":380},
            {"full_name":"lena-k/notes","name":"Release_notes_from_PRs","owner":{"login":"lena-k"},"description":null,"stargazers_count":1100}
        ]}"#;
        let repos = parse_repos(json).unwrap();
        assert_eq!(repos.iter().map(|repo| repo.owner.as_str()).collect::<Vec<_>>(), ["lena-k", "orbit-labs"]);
        assert_eq!(repos.iter().map(|repo| repo.name.as_str()).collect::<Vec<_>>(), ["Release notes from PRs", "Flaky test hunter"]);
        assert_eq!(repos[0].description, "");
        assert_eq!(stars(1100), "1.1K");
        assert_eq!(stars(1000), "1K");
        assert_eq!(stars(214), "214");
        assert!(parse_repos("{}").is_err());
    }
}
