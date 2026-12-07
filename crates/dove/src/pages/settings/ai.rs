//! Settings › AI and models (frame "Dove IDE · Settings · AI and models",
//! and 122167): your providers ([`crate::ai::providers`], Add a provider in
//! [`crate::ai::dialog`]), the starred models, which model does what (model
//! selects open the model picker, [`crate::ai::picker`]), effort, what gets
//! sent, this month's spend and the budget, and the agent runtime's routing,
//! the lead's effort and the computer heads-up. The runtime settings are
//! written to its config at once (`crate::ai::sync_agent_config`).

use gpui_kit::assets::IconName;

use crate::{
    ai::{ids, providers, sync_agent_config, ui},
    settings::registry::{Choice, Control, Def, Page, PageDef, Setting},
};

pub const PAGE: PageDef = PageDef {
    id: Page::Ai,
    title: "AI and models",
    subtitle: "Connect providers, choose which model does what, and control what is sent.",
    icon: IconName::Sparkles,
    settings: SETTINGS,
};

const EFFORT: &[Choice] = &[
    Choice::new(Def::Str("low"), "Low"),
    Choice::new(Def::Str("medium"), "Medium"),
    Choice::new(Def::Str("high"), "High"),
];

const BUDGET_REACHED: &[Choice] = &[
    Choice::new(Def::Str("pause"), "Pause and ask me")
        .desc("Agents on paid models stop until you raise the budget, pick a local model, or the month ends."),
    Choice::new(Def::Str("tell"), "Just tell me").desc("A notice says the budget is reached; agents go on."),
];

const ROUTING: &[Choice] = &[
    Choice::new(Def::Str("inherit"), "Same model").desc("Agents an agent starts run on its model unless their role has one."),
    Choice::new(Def::Str("mixed"), "Mixed by task").desc("Roles without a model get one that fits their work, from the same provider."),
];

const LEAD_EFFORT: &[Choice] = &[
    Choice::new(Def::Str("off"), "As the task's").desc("The lead keeps the task's effort while it leads."),
    Choice::new(Def::Str("low"), "Low"),
    Choice::new(Def::Str("medium"), "Medium"),
    Choice::new(Def::Str("high"), "High"),
];

/// Rows the page doesn't draw: values other code reads and writes.
fn never_shown(_: &gpui_kit::App) -> bool {
    false
}

const PROVIDERS: &str = "Your providers";
const WHO: &str = "Which model does what";
const SPENDING: &str = "Spending";

pub const SETTINGS: &[Setting] = &[
    Setting::new("ai.providers.header", Page::Ai, PROVIDERS, "Your providers", Def::Null, Control::Header(providers::header))
        .words("add a provider connect api key"),
    Setting::new("ai.providers", Page::Ai, PROVIDERS, "Providers", Def::Null, Control::Block(providers::card))
        .words("anthropic openai google gemini openrouter ollama groq mistral api key sign in login disconnect environment"),
    Setting::new("ai.providers.note", Page::Ai, PROVIDERS, "", Def::Null, Control::NoteWith(providers::note)),
    Setting::new(ids::STARRED, Page::Ai, "Starred models", "Shown first in every model picker", Def::Strs(&[]), Control::Custom(ui::starred_chips))
        .desc("Star a model from any picker to add it here.")
        .words("favourite favorite star models"),
    Setting::new("ai.model.chat", Page::Ai, WHO, "Chat and new tasks", Def::Null, Control::Custom(ui::chat_model))
        .desc("Used when you ask AI or start a task.")
        .words("model lead default"),
    Setting::new("ai.model.agents", Page::Ai, WHO, "Agents", Def::Null, Control::Custom(ui::agents_model))
        .desc("Worker, Reviewer, and Tester. Each can be changed in Agents.")
        .words("model worker reviewer tester"),
    Setting::new(ids::SUGGESTIONS_MODEL, Page::Ai, WHO, "Suggestions while typing", Def::Str(""), Control::Custom(ui::setting_model))
        .desc("Runs on every pause in typing, so a fast model works best.")
        .words("completion inline ghost text model")
        .on_change(sync_agent_config),
    Setting::new(ids::TITLES_MODEL, Page::Ai, WHO, "Titles and summaries", Def::Str(""), Control::Custom(ui::setting_model))
        .desc("Small jobs like naming tasks and writing commit messages.")
        .words("title summary commit message model")
        .on_change(sync_agent_config),
    Setting::new(ids::EFFORT, Page::Ai, WHO, "Effort", Def::Str("medium"), Control::Segmented(EFFORT))
        .desc("Higher effort thinks longer before answering. Costs more.")
        .words("thinking reasoning effort")
        .on_change(sync_agent_config),
    Setting::new(ids::NEVER_SEND, Page::Ai, "What gets sent", "Never send these files", Def::Strs(&[".env", "*.pem", "secrets/"]), Control::Chips { add: "*.key" })
        .desc("Matched files are never read by AI, even if you add them.")
        .words("privacy secrets ignore exclude")
        .on_change(sync_agent_config),
    Setting::new(ids::FILE_LIST, Page::Ai, "What gets sent", "Send the project's file list", Def::Bool(true), Control::Toggle)
        .desc("Helps AI find things. Only names, not contents.")
        .words("privacy digest files tree")
        .on_change(sync_agent_config),
    Setting::new(
        "ai.sent.note",
        Page::Ai,
        "What gets sent",
        "",
        Def::Null,
        Control::Note("Code goes only to the provider of the model in use, and only when you ask or an agent works."),
    ),
    Setting::new("ai.spend", Page::Ai, SPENDING, "This month", Def::Null, Control::Custom(ui::spend_meter))
        .desc("Estimated from what your keys used through Dove. Providers bill you directly.")
        .words("money cost spend usage"),
    Setting::new(ids::BUDGET, Page::Ai, SPENDING, "Monthly budget", Def::Null, Control::Custom(ui::budget_field))
        .words("money cost spend limit"),
    Setting::new(ids::BUDGET_REACHED, Page::Ai, SPENDING, "When the budget is reached", Def::Str("pause"), Control::Select(BUDGET_REACHED))
        .words("money cost spend limit pause"),
    Setting::new(ids::PROVIDER_BUDGETS, Page::Ai, SPENDING, "Budgets per provider", Def::Null, Control::Note("")).when(never_shown),
    Setting::new(ids::DISCONNECTED, Page::Ai, PROVIDERS, "Disconnected providers", Def::Strs(&[]), Control::Note("")).when(never_shown),
    Setting::new(ids::ENV_CONNECTED, Page::Ai, PROVIDERS, "Providers connected from the environment", Def::Strs(&[]), Control::Note("")).when(never_shown),
    Setting::new(ids::SHOWN, Page::Ai, PROVIDERS, "Models shown in pickers", Def::Null, Control::Note("")).when(never_shown),
    Setting::new(ids::ROUTING, Page::Ai, "Advanced", "Roles without a model", Def::Str("inherit"), Control::Segmented(ROUTING))
        .words("routing mixed inherit roles")
        .on_change(sync_agent_config),
    Setting::new(ids::LEAD_EFFORT, Page::Ai, "Advanced", "The lead's effort while it hands work out", Def::Str("medium"), Control::Select(LEAD_EFFORT))
        .words("thinking lead effort")
        .on_change(sync_agent_config),
    Setting::new(ids::HEADS_UP, Page::Ai, "Advanced", "Heads-up before using the computer", Def::Bool(true), Control::Toggle)
        .desc("Before an agent first clicks or types in a window, it says so and waits a moment.")
        .words("computer use mouse keyboard")
        .on_change(sync_agent_config),
];
