//! Finding and starting Chrome or Edge with a throwaway profile (never the
//! user's), and the tabs dove drives in it. The browser and everything it
//! spawns live in one process tree that dies with the tool.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use dove_llm::{AbortSignal, Json};
use serde_json::json;

use super::cdp::Cdp;
use crate::tools::bash::tree::ProcessTree;

/// One DevTools call's limit, unless the op says otherwise.
pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const START_TIMEOUT: Duration = Duration::from_secs(30);
/// The window size, and headless the viewport's.
const VIEWPORT: (u32, u32) = (1280, 800);

/// No first-run UI, sync, extensions or background traffic: a clean,
/// quiet browser that only loads what the agent asks for. Without
/// TcpPortRandomizationWin: on Windows 11 a connection from a randomized
/// local port fails now and then with ERR_NO_BUFFER_SPACE, so a local dev
/// server's page or script would read as failed (crbug.com/572515601).
const FLAGS: &[&str] = &[
    "--remote-debugging-port=0",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-default-apps",
    "--disable-extensions",
    "--disable-sync",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-client-side-phishing-detection",
    "--disable-features=Translate,MediaRouter,OptimizationHints,AutofillServerCommunication,TcpPortRandomizationWin",
    "--disable-popup-blocking",
    "--metrics-recording-only",
    "--password-store=basic",
    "--use-mock-keychain",
    "--hide-crash-restore-bubble",
    "--mute-audio",
];

#[derive(Clone, Debug)]
pub(super) struct Tab {
    pub id: String,
    pub target_id: String,
    pub session_id: String,
}

/// The browser process, its tree and its profile: killed and removed on
/// drop (the profile kept when it was taken for a relaunch).
struct Process {
    child: Child,
    tree: Option<Arc<ProcessTree>>,
    profile: Option<PathBuf>,
}

impl Process {
    fn wait_exit(&mut self, limit: Duration) {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                _ => return,
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(tree) = &self.tree {
            tree.kill();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let Some(profile) = &self.profile else { return };
        // The profile's files stay locked for a moment after the exit.
        for _ in 0..30 {
            match fs::remove_dir_all(profile) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => thread::sleep(Duration::from_millis(100)),
                _ => break,
            }
        }
    }
}

pub(super) struct Browser {
    // Declared before `process`: the connection closes before the kill.
    pub cdp: Cdp,
    process: Process,
    pub headed: bool,
    /// `Chrome 142.0.7444.60`.
    pub product: String,
    pub tabs: Vec<Tab>,
    pub current: Option<String>,
    /// The page the browser started with, used by the first `open`.
    spare: Option<String>,
    next_tab: u32,
    /// Unique per started process (a relaunch gets a new one).
    pub launch_id: u64,
    exe: PathBuf,
}

static LAUNCHES: AtomicU64 = AtomicU64::new(1);

/// `DOVE_BROWSER`, else Chrome, else Edge (else Chromium) where they install.
pub(super) fn find_browser() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("DOVE_BROWSER").map(PathBuf::from).filter(|path| path.is_file()) {
        return Some(path);
    }
    candidates().into_iter().find(|path| path.is_file())
}

#[cfg(windows)]
fn candidates() -> Vec<PathBuf> {
    let roots: Vec<PathBuf> =
        ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
    let mut found = Vec::new();
    for suffix in
        ["Google/Chrome/Application/chrome.exe", "Microsoft/Edge/Application/msedge.exe", "Chromium/Application/chrome.exe"]
    {
        found.extend(roots.iter().map(|root| root.join(suffix)));
    }
    found
}

#[cfg(target_os = "macos")]
fn candidates() -> Vec<PathBuf> {
    [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ]
    .iter()
    .map(PathBuf::from)
    .collect()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn candidates() -> Vec<PathBuf> {
    let Some(path) = std::env::var_os("PATH") else { return Vec::new() };
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    ["google-chrome", "google-chrome-stable", "microsoft-edge", "microsoft-edge-stable", "chromium", "chromium-browser"]
        .iter()
        .flat_map(|name| dirs.iter().map(move |dir| dir.join(name)))
        .collect()
}

/// `DevToolsActivePort`: the port, then the browser's WebSocket path.
fn parse_active_port(text: &str) -> Option<(u16, String)> {
    let mut lines = text.lines();
    let port = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    path.starts_with('/').then(|| (port, path.to_owned()))
}

/// `Chrome 142.0.1` from the executable and `Browser.getVersion`.
fn product_name(exe: &Path, product: &str) -> String {
    let stem = exe.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default().to_ascii_lowercase();
    let name = if stem.contains("edge") {
        "Edge"
    } else if stem.contains("chromium") {
        "Chromium"
    } else {
        "Chrome"
    };
    match product.split_once('/') {
        Some((_, version)) => format!("{name} {version}"),
        None => name.to_owned(),
    }
}

/// `dove-browser-<pid>-<nanos>`: the pid of the dove process that made it.
fn profile_owner(name: &str) -> Option<u32> {
    let (pid, nanos) = name.strip_prefix("dove-browser-")?.split_once('-')?;
    nanos.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
    pid.parse().ok()
}

/// Remove the profiles of dove processes that are gone: one that exits
/// without dropping its tools (a CLI run ending) leaves its profile behind,
/// though its browser died with the process tree.
fn sweep_stale_profiles() {
    let Ok(entries) = fs::read_dir(std::env::temp_dir()) else { return };
    for entry in entries.flatten() {
        let owner = entry.file_name().to_str().and_then(profile_owner);
        if let Some(pid) = owner
            && pid != std::process::id()
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
            && !process_alive(pid)
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether `pid` runs; `true` when that can't be told (keep the profile).
#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, STILL_ACTIVE},
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // SAFETY: querying and closing a handle we opened.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code = 0u32;
        let queried = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        queried == 0 || code == STILL_ACTIVE as u32
    }
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else { return false };
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
}

/// Start a browser with a fresh profile, headless unless `headed`.
pub(super) fn launch(headed: bool, abort: &AbortSignal) -> Result<Browser, String> {
    let exe = find_browser().ok_or_else(|| {
        "No Chrome or Edge found. Install one, or set DOVE_BROWSER to the executable of a Chromium-based browser.".to_owned()
    })?;
    sweep_stale_profiles();
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let profile = std::env::temp_dir().join(format!("dove-browser-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&profile).map_err(|error| format!("Cannot create a browser profile: {error}"))?;
    start(&exe, profile, headed, abort)
}

/// `--window-position` for a headed window: a test instance of dove
/// (`DOVE_AUTOMATION=1`) parks it where `DOVE_BROWSER_WINDOW_POSITION`
/// (`x,y`) says, off-screen, so taking over never covers the screen.
fn window_position() -> Option<String> {
    if std::env::var_os("DOVE_AUTOMATION").is_none_or(|value| value != "1") {
        return None;
    }
    let value = std::env::var("DOVE_BROWSER_WINDOW_POSITION").ok()?;
    let (x, y) = value.split_once(',')?;
    let (x, y): (i32, i32) = (x.trim().parse().ok()?, y.trim().parse().ok()?);
    Some(format!("--window-position={x},{y}"))
}

/// Start `exe` on `profile` (removed when this fails, or when the browser
/// goes).
fn start(exe: &Path, profile: PathBuf, headed: bool, abort: &AbortSignal) -> Result<Browser, String> {
    let mut command = Command::new(exe);
    command.args(FLAGS).arg(format!("--window-size={},{}", VIEWPORT.0, VIEWPORT.1));
    command.arg(format!("--user-data-dir={}", profile.display()));
    if !headed {
        command.arg("--headless=new");
    } else if let Some(position) = window_position() {
        command.arg(position);
    }
    command.arg("about:blank").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(crate::tools::bash::tree::CREATION_FLAGS);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    // The port file of an earlier run of this profile is stale.
    let port_file = profile.join("DevToolsActivePort");
    let _ = fs::remove_file(&port_file);
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::remove_dir_all(&profile);
            return Err(format!("Cannot start {}: {error}", exe.display()));
        }
    };
    let mut process = Process { child, tree: None, profile: Some(profile) };
    process.tree = Some(Arc::new(
        ProcessTree::adopt(&process.child).map_err(|error| format!("Cannot start {}: {error}", exe.display()))?,
    ));

    let started = Instant::now();
    let (port, path) = loop {
        if let Ok(text) = fs::read_to_string(&port_file)
            && let Some(found) = parse_active_port(&text)
        {
            break found;
        }
        if let Ok(Some(status)) = process.child.try_wait() {
            return Err(format!("{} exited ({status}) before its DevTools endpoint came up.", exe.display()));
        }
        if abort.is_aborted() {
            return Err("Cancelled.".into());
        }
        if started.elapsed() > START_TIMEOUT {
            return Err(format!("{} did not open its DevTools endpoint within {}s.", exe.display(), START_TIMEOUT.as_secs()));
        }
        thread::sleep(Duration::from_millis(50));
    };
    // Answering on the endpoint is part of the start: a busy machine can
    // take a while after the port file is written.
    let left = START_TIMEOUT.saturating_sub(started.elapsed()).max(Duration::from_secs(1));
    let cdp = Cdp::connect(port, &path, left).map_err(|error| match error.kind() {
        // The handshake's read ran out of time: `WouldBlock` on Unix.
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
            format!("{} did not answer on its DevTools endpoint within {}s.", exe.display(), START_TIMEOUT.as_secs())
        }
        _ => format!("Cannot connect to the browser's DevTools: {error}"),
    })?;
    let version = cdp.call("Browser.getVersion", json!({}), None, CALL_TIMEOUT, abort)?;
    cdp.call("Target.setDiscoverTargets", json!({ "discover": true }), None, CALL_TIMEOUT, abort)?;
    let targets = cdp.call("Target.getTargets", json!({}), None, CALL_TIMEOUT, abort)?;
    let spare = targets["targetInfos"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|target| target["type"] == "page")
        .and_then(|target| target["targetId"].as_str())
        .map(str::to_owned);
    Ok(Browser {
        cdp,
        process,
        headed,
        product: product_name(exe, version["product"].as_str().unwrap_or_default()),
        tabs: Vec::new(),
        current: None,
        spare,
        next_tab: 0,
        launch_id: LAUNCHES.fetch_add(1, Ordering::Relaxed),
        exe: exe.to_path_buf(),
    })
}

/// The same profile and pages in a new browser process, `headed` or not
/// (Take over, Hand back): the old one closes cleanly first, so its cookies
/// and storage carry over. The tabs keep their ids and the current one;
/// element refs are new. `fallback`: the current tab's address when the old
/// browser can't say (it exited). Returns once the pages loaded (at most
/// [`RELOAD_WAIT`] each).
pub(super) fn relaunch(mut old: Browser, headed: bool, fallback: &str, abort: &AbortSignal) -> Result<Browser, String> {
    let limit = Duration::from_secs(5);
    let pages: Vec<(String, String)> = old
        .tabs
        .iter()
        .map(|tab| {
            let known = old
                .call(None, "Target.getTargetInfo", json!({ "targetId": tab.target_id }), limit, abort)
                .ok()
                .and_then(|info| info["targetInfo"]["url"].as_str().map(str::to_owned));
            let current = old.current.as_deref() == Some(tab.id.as_str());
            let url = known.unwrap_or_else(|| if current { fallback.to_owned() } else { "about:blank".to_owned() });
            (tab.id.clone(), url)
        })
        .collect();
    let pages = if pages.is_empty() && !fallback.is_empty() { vec![("t1".to_owned(), fallback.to_owned())] } else { pages };
    let current = old.current.clone();
    let next_tab = old.next_tab;
    let exe = old.exe.clone();
    if old.alive() {
        let _ = old.cdp.call("Browser.close", json!({}), None, Duration::from_secs(3), abort);
    }
    old.process.wait_exit(limit);
    let profile = old.process.profile.take().ok_or("The browser has no profile to reopen.")?;
    drop(old);
    let mut browser = start(&exe, profile, headed, abort)?;
    for (id, url) in &pages {
        let tab = browser.open_tab(abort)?;
        if let Some(last) = browser.tabs.last_mut() {
            last.id = id.clone();
        }
        browser.call(Some(&tab), "Page.navigate", json!({ "url": url }), CALL_TIMEOUT, abort)?;
        let session = tab.session_id.as_str();
        let _ = browser.cdp.wait_for(RELOAD_WAIT, abort, |events| {
            events.tabs.get(session).filter(|tab| tab.gone || (tab.started > 0 && !tab.loading())).map(|_| ())
        });
    }
    browser.next_tab = next_tab.max(browser.next_tab);
    browser.current = current.filter(|id| browser.tabs.iter().any(|tab| tab.id == *id)).or_else(|| browser.tabs.last().map(|tab| tab.id.clone()));
    Ok(browser)
}

/// How long a relaunch waits for each page to load again.
const RELOAD_WAIT: Duration = Duration::from_secs(10);

impl Browser {
    pub fn alive(&self) -> bool {
        !self.cdp.closed()
    }

    /// Kills the browser from any thread (the live view's Stop): every call
    /// in flight then fails at once.
    pub fn killer(&self) -> impl Fn() + Send + Sync + 'static {
        let tree = self.process.tree.clone();
        move || {
            if let Some(tree) = &tree {
                tree.kill();
            }
        }
    }

    /// A DevTools call on `tab` (the browser for `None`).
    pub fn call(
        &self,
        tab: Option<&Tab>,
        method: &str,
        params: Json,
        timeout: Duration,
        abort: &AbortSignal,
    ) -> Result<Json, String> {
        self.cdp.call(method, params, tab.map(|tab| tab.session_id.as_str()), timeout, abort)
    }

    /// A new tab (the start page for the first), current from now on.
    pub fn open_tab(&mut self, abort: &AbortSignal) -> Result<Tab, String> {
        let target_id = match self.spare.take() {
            Some(target) => target,
            None => {
                let created =
                    self.call(None, "Target.createTarget", json!({ "url": "about:blank" }), CALL_TIMEOUT, abort)?;
                created["targetId"].as_str().ok_or("The browser created no tab.")?.to_owned()
            }
        };
        let attached =
            self.call(None, "Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), CALL_TIMEOUT, abort)?;
        let session_id = attached["sessionId"].as_str().ok_or("The browser gave no session for the tab.")?.to_owned();
        self.adopt(session_id, target_id, "about:blank", false, abort)
    }

    /// Watch an attached page (a new tab, or a popup a page `opened`) at
    /// `url` as a tab.
    pub fn adopt(&mut self, session_id: String, target_id: String, url: &str, opened: bool, abort: &AbortSignal) -> Result<Tab, String> {
        self.cdp.register(&session_id, &target_id, url, opened);
        let session = Some(session_id.as_str());
        // A fixed 1280×800 viewport headless (the window's frame would
        // take its share); headed pages fit the real window.
        let viewport = (!self.headed).then(|| {
            json!({ "width": VIEWPORT.0, "height": VIEWPORT.1, "deviceScaleFactor": 1, "mobile": false })
        });
        let calls = [
            ("Page.enable", Some(json!({}))),
            ("Runtime.enable", Some(json!({}))),
            ("Log.enable", Some(json!({}))),
            ("Network.enable", Some(json!({}))),
            // Behave focused in a background window (headed) too.
            ("Emulation.setFocusEmulationEnabled", Some(json!({ "enabled": true }))),
            ("Emulation.setDeviceMetricsOverride", viewport),
        ];
        for (method, params) in calls.into_iter().filter_map(|(method, params)| Some((method, params?))) {
            if let Err(error) = self.cdp.call(method, params, session, CALL_TIMEOUT, abort) {
                self.cdp.forget(&session_id);
                return Err(format!("Cannot watch the tab ({method}): {error}"));
            }
        }
        self.next_tab += 1;
        let tab = Tab { id: format!("t{}", self.next_tab), target_id, session_id };
        self.tabs.push(tab.clone());
        self.current = Some(tab.id.clone());
        Ok(tab)
    }

    /// Tabs that closed themselves (or crashed) leave the list; their ids.
    pub fn prune(&mut self) -> Vec<String> {
        let gone: Vec<Tab> = self
            .tabs
            .iter()
            .filter(|tab| self.cdp.with_tab(&tab.session_id, |events| events.gone).unwrap_or(true))
            .cloned()
            .collect();
        for tab in &gone {
            self.remove(&tab.id);
        }
        gone.into_iter().map(|tab| tab.id).collect()
    }

    pub fn remove(&mut self, id: &str) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
            let tab = self.tabs.remove(index);
            self.cdp.forget(&tab.session_id);
        }
        if self.current.as_deref() == Some(id) {
            self.current = self.tabs.last().map(|tab| tab.id.clone());
        }
    }

    /// The tab `id`, else the current one.
    pub fn tab(&self, id: Option<&str>) -> Result<Tab, String> {
        let ids = || self.tabs.iter().map(|tab| tab.id.as_str()).collect::<Vec<_>>().join(", ");
        match id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => self
                .tabs
                .iter()
                .find(|tab| tab.id == id)
                .cloned()
                .ok_or_else(|| format!("No tab {id}; open tabs: {}.", ids())),
            None => self
                .current
                .as_deref()
                .and_then(|current| self.tabs.iter().find(|tab| tab.id == current))
                .or_else(|| self.tabs.last())
                .cloned()
                .ok_or_else(|| "No tab is open; use op open first.".to_owned()),
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // Let it close cleanly, then the process tree goes regardless.
        if self.alive() {
            let _ = self.cdp.call("Browser.close", json!({}), None, Duration::from_secs(3), &AbortSignal::default());
            self.process.wait_exit(Duration::from_secs(3));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_port_file_and_product_names() {
        assert_eq!(parse_active_port("9222\n/devtools/browser/abc\n"), Some((9222, "/devtools/browser/abc".into())));
        assert_eq!(parse_active_port("9222\n"), None, "half-written");
        assert_eq!(parse_active_port("x\n/y"), None);
        assert_eq!(product_name(Path::new("C:/E/msedge.exe"), "HeadlessChrome/142.0.1"), "Edge 142.0.1");
        assert_eq!(product_name(Path::new("/usr/bin/google-chrome"), "Chrome/141.0"), "Chrome 141.0");
    }

    #[test]
    fn profiles_of_gone_processes_are_known_by_name() {
        assert_eq!(profile_owner("dove-browser-60044-1794497521558753300"), Some(60044));
        assert_eq!(profile_owner("dove-browser-live"), None);
        assert_eq!(profile_owner("dove-browser-url-123"), None);
        assert_eq!(profile_owner("dove-browser-12-x"), None);
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(4_000_000_000), "no such process");
    }
}
