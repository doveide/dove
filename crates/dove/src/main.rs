//! dove: a native Rust IDE built on GPUI.
//!
//! `dove [FOLDER]` reopens the projects open last time (none, when the
//! last one was closed) and shows FOLDER among them (default: the project
//! shown last, then the current directory). While dove runs, a launch
//! hands FOLDER to it and exits
//! (`projects::instance`); `dove --new-instance FOLDER` (implied by
//! `DOVE_AUTOMATION=1`) runs apart with FOLDER alone.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// With this many test modules `#[test]` expansion needs extra macro depth.
#![recursion_limit = "1024"]

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod actions;
mod agents;
mod ai;
mod app_menu;
mod approvals;
mod assets;
mod automation;
mod bookmarks;
mod browser_live;
mod capture;
mod changes;
mod chrome;
mod cli;
// Command registry and keymap dispatcher bridge onto GPUI actions (#485);
// dispatch/resolution helpers are consumed incrementally by #489/#30/#567.
#[allow(dead_code)]
mod commands;
mod crash;
mod desktop_dock;
mod diagram;
mod display_fmt;
mod driving;
mod elevate;
mod first_run;
mod flow_editor;
mod flow_runs;
mod flow_triggers;
mod fuzzy;
mod github;
mod guards;
mod history;
mod http_client;
mod image_cache;
mod keys;
mod kit;
// Bidirectional DockAreaState <-> dove_layout::LayoutTree adapter (#485);
// layout projection helpers are consumed incrementally as views migrate.
#[allow(dead_code)]
mod layout_compat;
mod lean;
mod live_share;
mod lsp;
mod markdown_links;
pub mod motion;
mod narrow;
mod notify;
mod pages;
mod palette;
mod panes;
mod pr_flock;
mod project;
mod projects;
mod remote;
mod servers;
mod settings;
mod shell;
mod spending;
mod system_permissions;
mod task_runner;
mod tasks;
mod theme;
mod tool_watch;
mod toolchains;
#[allow(dead_code)] // Foundation GPUI <-> dove-types adapters used incrementally as domain crates migrate (#480).
mod types_compat;
mod user;
mod viewport_math;
mod views;
// GPUI adapter for GPUI-free `dove-vim` (#494); some helpers (`set_vim_enabled`,
// `send_keys_editor`, `last_yank_highlight`) are wired up incrementally by #30.
#[allow(dead_code)]
mod vim;
mod win_icon;
mod workspace;

use std::path::PathBuf;
use std::time::Instant;

use gpui_kit::*;

/// Lightweight milestone timer gated on `DOVE_STARTUP_TIMINGS=1` (#498).
#[derive(Clone, Copy)]
struct StartupTimer {
    start: Instant,
    enabled: bool,
}

impl StartupTimer {
    fn new() -> Self {
        let enabled = std::env::var_os("DOVE_STARTUP_TIMINGS").is_some_and(|v| !v.is_empty() && v != "0");
        Self { start: Instant::now(), enabled }
    }

    fn mark(&self, milestone: &str) {
        if self.enabled {
            let ms = self.start.elapsed().as_secs_f64() * 1000.0;
            eprintln!("[dove:startup] +{ms:7.2}ms {milestone}");
        }
    }
}

/// dove's version (`dove --version`).
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn usage_text() -> String {
    format!(
        "dove {VERSION}\n\nUsage: dove [--new-instance] [--foreground] [--profile NAME] [--config FILE]... [FOLDER]\n       dove update [--check] [--release] [--source [DIR]] [--relaunch]\n\nOpens FOLDER in the running dove, or starts dove and returns.\n\n  --new-instance  run apart from the running dove: open only FOLDER, and leave its open and recent projects as they are\n  --foreground    start dove in this terminal and wait for it\n  --profile NAME  use an isolated profile (config, state, sessions, and credentials under profiles/NAME)\n  --config FILE   apply a one-shot JSONC settings overlay (repeatable; never persisted to disk)\n\nCommands:\n  update          check for and install a newer Dove release (or rebuild a `make install` source checkout)"
    )
}

fn usage() -> ! {
    dove_os::process::attach_parent_console();
    println!("{}", usage_text());
    std::process::exit(0);
}

/// The folder argument `path` (a file stands for its folder), canonical; a
/// path that is no folder ends the launch.
fn folder_argument(path: PathBuf) -> PathBuf {
    let path = if path.is_file() { path.parent().map(PathBuf::from).unwrap_or(path) } else { path };
    if path.is_dir() {
        return workspace::dunce_canonical(&path);
    }
    dove_os::process::attach_parent_console();
    eprintln!("dove: {} is not a folder", path.display());
    std::process::exit(2);
}

fn main() {
    env_logger_init();
    // "Restart now": wait for the dove that started this one to be gone.
    pages::settings::restart::wait_for_previous();
    // A short-lived copy launched by the desktop forwards the sign-in redirect
    // to the dove waiting for it and exits, without opening a second window.
    if dove_os::ipc::scheme::relay_if_asked() {
        return;
    }
    // Every panic goes to a crash log; one of the terminal daemon's doesn't
    // count as dove closing.
    crash::install(!std::env::args_os().skip(1).any(|arg| arg == "--daemon"));
    // `dove --daemon`: the persistence daemon that keeps terminals running.
    if remote::run_daemon_if_asked() {
        return;
    }
    // Before anything is started: a tool that can't load a DLL exits instead
    // of putting Windows' "System Error" box on the screen. After the daemon
    // has branched off, which keeps Windows' own mode for the terminals.
    dove_os::process::silence_error_boxes();
    // An AppImage's runtime variables are dove's alone: terminals, tasks
    // and agents don't get them. Before the login shell runs, and before
    // any thread starts.
    dove_os::process::leave_appimage_env();
    let startup = StartupTimer::new();
    let mut args = match projects::instance::parse_args(std::env::args_os().skip(1)) {
        Ok(args) => args,
        Err(err) => {
            dove_os::process::attach_parent_console();
            eprintln!("dove: {err}");
            std::process::exit(2);
        }
    };
    if args.help {
        usage();
    }
    if args.version {
        dove_os::process::attach_parent_console();
        println!("dove {VERSION}");
        std::process::exit(0);
    }
    if let Some(update_args) = args.update {
        std::process::exit(shell::updates::cli::run(update_args));
    }
    if let Some(profile) = &args.profile {
        if let Err(err) = dove_home::set_profile(profile) {
            dove_os::process::attach_parent_console();
            eprintln!("dove: {err}");
            std::process::exit(2);
        }
    } else if let Err(err) = dove_home::validate_env_profile() {
        dove_os::process::attach_parent_console();
        eprintln!("dove: {err}");
        std::process::exit(2);
    }
    // Opened from Finder or the Dock: the login shell's PATH and the rest,
    // before any thread starts (stale caches refresh only once the GUI starts).
    dove_os::shells::adopt_login_env();
    startup.mark("adopt_login_env");
    args.folder = args.folder.take().map(folder_argument);
    let automation = std::env::var_os("DOVE_AUTOMATION").is_some_and(|value| value == "1");
    if automation {
        // A test instance must not read the user's files: say where it looks.
        let home = dove_home::home_dir();
        log::info!("automation: home folder {:?} (DOVE_HOME {})", home, if dove_home::overridden().is_some() { "set" } else { "not set" },);
    }
    // The directory the launch came from: an elevated relaunch passes it as
    // `--cwd=`, since it starts in another one.
    let launched_in = args.cwd.clone().filter(|path| path.is_dir()).or_else(|| std::env::current_dir().ok());
    let fallback = launched_in.as_deref().map(workspace::dunce_canonical).unwrap_or_else(|| PathBuf::from("."));
    // Resolve relative `--config` overlay paths against the caller's working
    // directory before `set_cli_overlays`, elevation, or CLI detach so relaunched
    // processes (macOS LaunchServices CWD `/`, Windows UAC CWD `System32`) still
    // find them.
    if !args.configs.is_empty() {
        for cfg in &mut args.configs {
            if cfg.is_relative() {
                let joined = launched_in.as_deref().map_or_else(|| cfg.clone(), |base| base.join(&*cfg));
                *cfg = std::path::absolute(&joined).unwrap_or(joined);
            }
        }
        if let Err(err) = dove_config::set_cli_overlays(args.configs.clone()) {
            dove_os::process::attach_parent_console();
            eprintln!("dove: {err:#}");
            std::process::exit(2);
        }
    }
    // With Settings › General › Run Dove as administrator on (Windows; off by
    // default), a launch without the rights relaunches through UAC and exits.
    elevate::ensure(&args, &fallback, automation);
    // One dove per user: a launch while dove runs hands its folder over and
    // exits. Otherwise the projects open last time (or the last folder of
    // settings from before projects), with the argument's folder shown; the
    // current directory when there is nothing else. `--new-instance` (and
    // the automation harness) opens only its folder and saves nothing over
    // the main instance's projects.
    let (set, main_instance, just_updated) = match projects::instance::decide(&args, automation) {
        projects::instance::Launch::Shared { folder } => {
            let request = match &folder {
                Some(folder) => projects::instance::Request::Open(folder.clone()),
                None => projects::instance::Request::Show,
            };
            if projects::instance::hand_off(&request) {
                return;
            }
            // Nothing to hand to: started in a terminal, dove leaves it.
            if !automation && cli::detach(&args, &fallback) {
                return;
            }
            // Migrate any legacy `agent/config.json` before warming `settings::store`
            // so `store::CACHE` immediately includes the migrated keys.
            if let Some(dir) = dove_agents::native::agent_dir()
                && let Err(err) = dove_config::agent::migrate_legacy_agent_config(&dir)
            {
                log::warn!("migrating legacy agent/config.json: {err:#}");
            }
            // Warm up user settings and ephemeral state once we know this process will run.
            let _ = settings::store::user_raw_values();
            let (set, just_updated) = settings::state::update(|state| {
                let just_updated = shell::updates::detect_update(state);
                let set = projects::launch_set(state, folder, fallback.clone());
                (set, just_updated)
            });
            startup.mark("settings_load");
            (set, true, just_updated)
        }
        projects::instance::Launch::Isolated { folder } => {
            if !automation && cli::detach(&args, &fallback) {
                return;
            }
            // Migrate any legacy `agent/config.json` before warming `settings::store`
            // so `store::CACHE` immediately includes the migrated keys.
            if let Some(dir) = dove_agents::native::agent_dir()
                && let Err(err) = dove_config::agent::migrate_legacy_agent_config(&dir)
            {
                log::warn!("migrating legacy agent/config.json: {err:#}");
            }
            // Warm up user settings and read ephemeral state without auto-persisting migrations.
            let _ = settings::store::user_raw_values();
            let initial_state = settings::state::read_without_persist(|state| state.clone());
            startup.mark("settings_load");
            let mut probe = initial_state.clone();
            let just_updated = shell::updates::detect_update(&mut probe);
            // The very first launch with no folder given opens none: the
            // first launch picks one.
            let set = match folder {
                Some(folder) => projects::model::OpenSet::new(folder),
                None if !initial_state.first_run_done => projects::model::OpenSet::empty(),
                None => projects::model::OpenSet::new(fallback.clone()),
            };
            (set, false, just_updated)
        }
    };
    // The crash that ended dove last time, said once in the first window.
    let last_crash = crash::take_last();
    // A settings.json dove can't read, said in the first window too.
    let settings_error = crate::settings::user_file_error();

    // Now that `--help`, `--version`, single-instance handoff, and CLI detach
    // are past, refresh any stale login-env cache in the background.
    dove_os::shells::refresh_login_env_if_stale();
    let app =
        gpui_kit::application().with_assets(assets::DoveAssets).with_http_client(std::sync::Arc::new(http_client::DoveHttpClient::new()));
    // macOS: a click on the Dock icon while no window is open opens one
    // (and takes the menu bar's item away, as the tray's Open Dove does).
    app.on_reopen(move |cx| {
        if main_instance && !has_project_window(cx) {
            notify::tray::reopen(cx);
        }
    });
    // URLs the system hands the running app (macOS: the `zcode://` sign-in
    // redirect the bundle's Info.plist claims) go to the login waiting for
    // them; elsewhere they arrive as a relaunch (`relay_if_asked`).
    app.on_open_urls(|urls| {
        for url in urls {
            if !dove_os::ipc::scheme::deliver(&url) {
                log::info!("ignored an opened URL no sign-in waits for");
            }
        }
    });
    app.run(move |cx| {
        startup.mark("app_run");
        gpui_kit::init(cx);
        // Every window's confirmation card: before the first window.
        chrome::confirm::init(cx);
        // Every window's Open pull request sheet, likewise.
        pr_flock::init(cx);
        // Every window's image viewer (the chat's pictures, opened big).
        chrome::image_viewer::init(cx);
        assets::load_fonts(cx);
        startup.mark("fonts_loaded");
        lean::init(settings::store::get("appearance.lean_look", None), cx);
        motion::apply_pace(cx);
        motion::apply_motion(cx);
        automation::force_reduced_motion(cx);
        // Load built-in + user themes and apply the stored selection / dual auto-slots.
        theme::init_from_settings(cx);
        theme::start_watcher(cx);
        // Before any settings sheet: it reads the store when built.
        agents::AgentStore::init(cx);
        // The saved Flock flows (the composer's chip) and their triggers.
        flow_triggers::init(cx);
        desktop_dock::DesktopDock::init(cx);
        driving::DrivingIndicator::init(cx);
        actions::bind_keys(cx);
        commands::init(cx);
        vim::init(cx);
        task_runner::init(cx);
        first_run::keymap::install(cx);
        dove_terminal::init(cx);
        // Before the first window: each opens at the text size.
        shell::text_size::init(cx);
        projects::init(cx);
        if !main_instance {
            cx.set_global(projects::Isolated);
        }
        panes::register(cx);
        remote::init(cx);
        live_share::init(cx);
        panes::debug::init(cx);
        panes::file::init(cx);
        lsp::suggest::init(cx);
        pages::settings::init(cx);
        shell::updates::set_just_updated(just_updated, cx);
        // The bell's notifications (and Windows'), the tray, and what
        // agents spend.
        notify::init(cx);
        spending::init(cx);
        // macOS's permissions: checked now and as windows become active.
        system_permissions::Permissions::init(cx);
        // "Run #21 failed at Run tests".
        flow_runs::notices::init(cx);
        // Runs past 90 days, also of flows deleted since.
        flow_runs::prune(cx);
        {
            let fallback = fallback.clone();
            notify::tray::set_reopen(move |cx| reopen(None, fallback.clone(), cx), cx);
        }
        // After every key binding: the user's own shortcuts replace
        // them, and the menu items show the result.
        first_run::keymap::install_user_keys(cx);
        app_menu::install(cx);
        // Settings › Git and GitHub › Check GitHub for new commits.
        pages::changes::auto_fetch::start(cx);

        // A Mac app stays in the Dock with no window open (the main
        // instance; `reopen` opens one again). Elsewhere dove quits,
        // unless agents still work and Settings › Notifications keeps
        // Dove in the tray then (on a Mac its menu bar item shows
        // then). This handler decides alone: GPUI's own quit on the
        // last window closing would leave the tray dead.
        cx.set_quit_mode(QuitMode::Explicit);
        cx.on_app_quit(|_| async {
            settings::store::flush();
            settings::state::flush();
        })
        .detach();
        cx.on_window_closed(move |cx, _| {
            if !cx.windows().is_empty() {
                return;
            }
            let kept = notify::tray::may_keep_running(main_instance) && notify::tray::keep_running(cx);
            if !kept && !(dove_os::tray::lives_in_dock() && main_instance) {
                cx.quit();
                return;
            }
            if !notify::tray::has_active_agents(cx) {
                lsp::shutdown_idle(cx);
            }
        })
        .detach();

        // The window and taskbar icon follow dove's theme; the window
        // shows the open projects (crate::projects).
        startup.mark("before_window_open");
        let opened = projects::open_window(
            set,
            main_instance,
            window_size(cx),
            cx,
            move |window, cx| {
                startup.mark("window_created");
                // Without a graphics card, the lean look: before the first frame.
                lean::detect(window, cx);
                // `DOVE_AUTOMATION=1`: serve the automation pipe for this
                // window.
                automation::start(window, cx);
                window.on_next_frame(move |_, _| {
                    startup.mark("first_frame");
                });
            },
            |window, _, cx| {
                // The desktop dock shows while this window is minimized.
                desktop_dock::DesktopDock::attach_main(window, cx);
                // Once the window has its notification layer.
                if let Some(log) = last_crash {
                    window.defer(cx, move |window, cx| crash::notice(log, window, cx));
                }
                if let Some(why) = settings_error {
                    window.defer(cx, move |window, cx| pages::settings::json::unreadable_notice(why, window, cx));
                }
            },
        );
        // Later launches hand their folders to this instance (a window
        // opens for them when none is left).
        if main_instance && opened.is_ok() {
            // The other windows open at the last quit come back too.
            projects::restore_windows(window_size(cx), cx);
            projects::instance::serve(cx, move |folder, cx| reopen(folder, fallback.clone(), cx));
        }
        if let Err(err) = opened {
            eprintln!("dove: could not open a window: {err:#}");
            cx.quit();
        }
        cx.activate(true);
    });
}

/// A new window's size: 1500×940, at most 92% of the primary display.
fn window_size(cx: &App) -> Size<Pixels> {
    let mut window_size = size(px(1500.), px(940.));
    if let Some(display) = cx.primary_display() {
        let display_size = display.bounds().size;
        window_size.width = window_size.width.min(display_size.width * 0.92);
        window_size.height = window_size.height.min(display_size.height * 0.92);
    }
    window_size
}

/// Whether a dove window (not the desktop dock or another helper window)
/// is open.
fn has_project_window(cx: &App) -> bool {
    !projects::project_windows(cx).is_empty()
}

/// Open the main instance's window again after the last one closed
/// (macOS keeps dove running then): on the projects open last time, with
/// `folder` among them, as a launch does.
fn reopen(folder: Option<PathBuf>, fallback: PathBuf, cx: &mut App) {
    let set = settings::state::update(|state| projects::launch_set(state, folder, fallback));
    let opened = projects::open_window(set, true, window_size(cx), cx, lean::detect, |window, _, cx| {
        desktop_dock::DesktopDock::attach_main(window, cx)
    });
    if let Err(err) = opened {
        log::warn!("could not open a window: {err:#}");
    }
    cx.activate(true);
}

/// Log to stderr at `RUST_LOG` level (default warn).
fn env_logger_init() {
    struct StderrLogger(log::LevelFilter);
    impl log::Log for StderrLogger {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= self.0
        }
        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                let line = format!("[{} {}] {}", record.level(), record.target(), record.args());
                automation::log_line(&line);
                eprintln!("{line}");
            }
        }
        fn flush(&self) {}
    }
    let level = std::env::var("RUST_LOG").ok().and_then(|level| level.parse().ok()).unwrap_or(log::LevelFilter::Warn);
    static LOGGER: std::sync::OnceLock<StderrLogger> = std::sync::OnceLock::new();
    let logger = LOGGER.get_or_init(|| StderrLogger(level));
    if log::set_logger(logger).is_ok() {
        log::set_max_level(level);
    }
}

#[cfg(test)]
mod tests {
    use super::usage_text;

    #[test]
    fn usage_keeps_smoke_test_prefix_and_documents_update_command() {
        let text = usage_text();
        assert!(text.contains("Usage: dove "), "windows smoke-test checks for `Usage: dove`: {text}");
        assert!(text.contains("dove update"), "usage should document `dove update`: {text}");
    }
}
