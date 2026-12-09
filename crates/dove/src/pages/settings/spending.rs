//! Settings › Spending (frame 155504): on the left today, this week and
//! this month, the last 30 days against the daily limit and where this
//! month went; on the right the limits, prices, the privacy note, Export
//! as CSV and Clear history. The pieces are [`crate::spending::page`]'s;
//! the limits are kept by [`crate::spending`] and [`crate::tasks::budget`].

use gpui_kit::assets::IconName;

use crate::{
    settings::registry::{Choice, Control, Def, Page, PageDef, Setting},
    spending::{ids, page},
};

pub const PAGE: PageDef = PageDef {
    id: Page::Spending,
    title: "Spending",
    subtitle: "What agents cost you, worked out from each provider's published prices. It's all kept on this computer.",
    icon: IconName::Wallet,
    settings: SETTINGS,
};

/// Rows the page doesn't draw: values the page's own controls keep.
fn never_shown(_: &gpui_kit::App) -> bool {
    false
}

/// Re-read and re-check after a limit or a price changes.
fn changed(cx: &mut gpui_kit::App) {
    crate::spending::refresh(cx);
}

const REACHED: &[Choice] = &[
    Choice::new(Def::Str("pause"), "Pause and ask me")
        .desc("Agents on paid models stop before their next step until you raise it or let them go on."),
    Choice::new(Def::Str("tell"), "Just tell me").desc("A notification says so; agents go on."),
];

const PRICE_LIST: &[Choice] = &[
    Choice::new(Def::Str("default"), "Default")
        .desc("Each provider's published prices, updated with Dove. Yours count where Dove has none."),
    Choice::new(Def::Str("mine"), "Mine first").desc("A price you set replaces the provider's for that model."),
];

const LIMITS: &str = "Limits";
const PRICES: &str = "Prices";

/// Settings drawn in the left column have an empty section; the right
/// column's own blocks end in `.side` (see the page shell's two columns).
pub const SETTINGS: &[Setting] = &[
    Setting::new("spend.summary", Page::Spending, "", "Today, this week and this month", Def::Null, Control::Block(page::summary))
        .words("money cost spend usage today week month"),
    Setting::new("spend.chart", Page::Spending, "", "Last 30 days", Def::Null, Control::Block(page::chart))
        .words("money cost chart days weeks history"),
    Setting::new("spend.breakdown", Page::Spending, "", "Where it went this month", Def::Null, Control::Block(page::breakdown))
        .words("money cost models flows projects tokens"),
    Setting::new(ids::DAILY, Page::Spending, LIMITS, "Daily limit", Def::Float(0.), Control::Custom(page::daily_stepper))
        .desc("Across all tasks and projects")
        .below(page::daily_unpriced)
        .words("money cost budget limit day")
        .on_change(changed),
    Setting::new(ids::TASK, Page::Spending, LIMITS, "Per task", Def::Float(0.), Control::Custom(page::task_stepper))
        .desc("One task can't spend more")
        .words("money cost budget limit task")
        .on_change(changed),
    Setting::new(ids::REACHED, Page::Spending, LIMITS, "When one is reached", Def::Str("pause"), Control::Select(REACHED))
        .words("money cost budget limit pause")
        // An older dove's monthly budget had the same choice.
        .legacy("/ai.budget_reached")
        .on_change(changed),
    Setting::new(
        ids::WARN,
        Page::Spending,
        LIMITS,
        "Warn me at",
        Def::Int(80),
        Control::Number { min: 10., max: 100., step: 5., unit: "%" },
    )
    .words("money cost budget heads-up warning"),
    Setting::new(
        "spend.limits.note",
        Page::Spending,
        LIMITS,
        "",
        Def::Null,
        Control::Note("Each flow can also have a limit per run, in its Flow tab."),
    ),
    Setting::new(ids::PRICE_LIST, Page::Spending, PRICES, "Provider prices", Def::Str("default"), Control::Select(PRICE_LIST))
        .desc(env!("DOVE_PRICES_UPDATED"))
        .words("money cost price list")
        .on_change(changed),
    Setting::new("spend.custom", Page::Spending, PRICES, "Custom models", Def::Null, Control::Custom(page::set_prices_button))
        .desc("Set a price for anything Dove doesn't know")
        .words("money cost price unknown model local free"),
    Setting::new("spend.prices.side", Page::Spending, "", "Prices you set", Def::Null, Control::Block(page::prices_block))
        .when(page::pricing),
    Setting::new("spend.privacy.side", Page::Spending, "", "Nobody else sees this", Def::Null, Control::Block(page::privacy))
        .words("privacy account estimate bill"),
    Setting::new("spend.actions.side", Page::Spending, "", "Export as CSV", Def::Null, Control::Block(page::actions))
        .words("export csv clear history"),
    Setting::new(ids::PRICES, Page::Spending, PRICES, "", Def::Null, Control::Note("")).when(never_shown),
    Setting::new(ids::RAISED, Page::Spending, LIMITS, "", Def::Null, Control::Note("")).when(never_shown),
    Setting::new(ids::SINCE, Page::Spending, LIMITS, "", Def::Int(0), Control::Note("")).when(never_shown),
];
