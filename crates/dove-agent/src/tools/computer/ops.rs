//! The `computer` ops over [`dove_os::desktop`]: which window, which
//! element, which point; the heads-up and the drive guard; what the model
//! is told.

use std::{
    collections::{HashMap, VecDeque},
    io::BufWriter,
    path::PathBuf,
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use dove_agent_model::ImageSource;
use dove_llm::Json;
use dove_os::desktop::{self, Element, MouseButton, Patience, Rect, VK_CONTROL, VK_META, VK_RETURN, VK_SHIFT, VK_TAB, Window};

use super::{
    TreeLimits, View, downscale_rgb,
    driving::{self, DriveGuard, Driving, HeadsUp, Target},
    encode_png, find_by_name, fit_scale, format_windows,
    keys::{self, Chord},
    match_window, plan_arg, render_tree, step_of,
};
use crate::tools::{ToolCx, ToolOutput, image_output, util};

type Result<T, E = String> = std::result::Result<T, E>;

/// Longest `text` typed or put on the clipboard in one call.
const MAX_TYPED: usize = 10_000;
const MAX_CLIPBOARD: usize = 1 << 20;
/// UTF-16 units typed between checks that the window still has the focus.
const TYPE_CHUNK: usize = 16;

fn os(error: dove_os::Error) -> String {
    error.to_string()
}

pub(super) fn run(args: &Json, cx: &ToolCx, cleared: &Mutex<Option<isize>>) -> ToolOutput {
    let op = util::str_arg(args, "op").unwrap_or_default();
    const ACTS: [&str; 7] = ["focus", "click", "move", "drag", "scroll", "type", "key"];
    const CLIPBOARD: [&str; 2] = ["clipboard_get", "clipboard_set"];
    let result = desktop::check().map_err(os).and_then(|()| match op {
        "windows" => list(args),
        "screenshot" => screenshot(args, cx),
        "tree" => tree(args),
        "" => Err("`op` is required.".to_owned()),
        _ => match (ACTS.iter().find(|act| **act == op), CLIPBOARD.iter().find(|clip| **clip == op)) {
            (Some(act), _) => self::act(act, args, cx, cleared),
            (_, Some(clip)) => clipboard(clip, args, cx),
            _ => Err(format!("Unknown op `{op}`.")),
        },
    });
    result.unwrap_or_else(util::err)
}

// ---- windows ----

fn list(args: &Json) -> Result<ToolOutput> {
    let all = util::bool_arg(args, "all").unwrap_or(false);
    Ok(util::ok(format_windows(&desktop::windows().map_err(os)?, &desktop::monitors().map_err(os)?, all)))
}

/// The window `window` names.
fn target(args: &Json) -> Result<Window> {
    let query = args.get("window").ok_or("Name the `window`: its id from op `windows`, or text of its title.")?;
    let windows = desktop::windows().map_err(os)?;
    let window = match_window(query, &windows)?.clone();
    if !desktop::exists(window.id) {
        return Err(format!("Window {} is gone.", window.id));
    }
    Ok(window)
}

/// How the window's screenshot maps to the screen.
fn view(window: &Window) -> View {
    View {
        origin: (window.bounds.x, window.bounds.y),
        scale: fit_scale(window.bounds.w.max(1) as u32, window.bounds.h.max(1) as u32),
    }
}

fn wait_for(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if done() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Focus `window` for typing into `element`: as [`desktop::focus`], else
/// by clicking into the element, which activates its window, when the
/// element is on screen and nothing covers it.
fn focus_for_typing(window: &Window, element: Option<&str>, role: Option<&str>) -> Result<()> {
    let refused = match desktop::focus(window) {
        Ok(()) => return Ok(()),
        Err(error) => os(error),
    };
    let Some(spec) = element else { return Err(refused) };
    let spot = spot(window, Some(spec), role, None)?;
    if !desktop::reaches(window, spot.screen) {
        return Err(refused);
    }
    desktop::move_pointer(spot.screen).map_err(os)?;
    desktop::click(MouseButton::Left, 1).map_err(os)?;
    if wait_for(Duration::from_millis(500), || desktop::foreground_is(window).is_ok()) { Ok(()) } else { Err(refused) }
}

// ---- capture ----

static SHOTS: AtomicU32 = AtomicU32::new(0);

fn shot_path(cx: &ToolCx, label: &str) -> Result<PathBuf> {
    let dir = cx.agent_dir.join("screenshots");
    std::fs::create_dir_all(&dir).map_err(|error| format!("Can't create {}: {error}", dir.display()))?;
    let slug: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .take(5)
        .collect::<Vec<_>>()
        .join("-");
    let millis = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
    let n = SHOTS.fetch_add(1, Ordering::Relaxed);
    Ok(dir.join(format!("computer-{}-{millis}-{n}.png", if slug.is_empty() { "window" } else { &slug })))
}

fn save_png(path: &std::path::Path, w: u32, h: u32, rgb: &[u8]) -> Result<()> {
    let file = std::fs::File::create(path).map_err(|error| format!("Can't create {}: {error}", path.display()))?;
    encode_png(BufWriter::new(file), w, h, false, rgb).map_err(|error| format!("Can't save the screenshot: {error}"))
}

fn screenshot(args: &Json, cx: &ToolCx) -> Result<ToolOutput> {
    let of_window = args.get("window").is_some_and(|w| !w.is_null());
    let (image, label, summary) = if of_window {
        let window = target(args)?;
        if window.minimized {
            return Err(format!("{} is minimized; op `focus` restores it.", window.describe()));
        }
        let image = desktop::capture_window(&window, window.bounds).map_err(os)?;
        let b = window.bounds;
        (image, window.title.clone(), format!("{} ({}, {}×{} px at {},{})", window.describe(), window.process, b.w, b.h, b.x, b.y))
    } else {
        let monitors = desktop::monitors().map_err(os)?;
        let n = args.get("monitor").and_then(Json::as_u64).unwrap_or(1).max(1) as usize;
        let area = monitors.get(n - 1).ok_or_else(|| format!("No monitor {n}: there are {}.", monitors.len()))?.rect;
        let image = desktop::capture_screen(area).map_err(os)?;
        (image, format!("monitor {n}"), format!("monitor {n} ({}×{} px at {},{})", area.w, area.h, area.x, area.y))
    };
    let (w, h) = (image.width, image.height);
    let scale = fit_scale(w, h);
    let (dw, dh, rgb) = downscale_rgb(w, h, &image.rgba, scale);
    let path = shot_path(cx, &label)?;
    save_png(&path, dw, dh, &rgb)?;
    let mut output = image_output(&path, Some(format!("Screenshot of {label}")), ImageSource::Screenshot);
    if output.is_error {
        return Ok(output);
    }
    let coordinates =
        if of_window { "x,y of point ops are pixels of this image." } else { "Point ops take x,y in a window's own screenshot." };
    output.content.insert(0, util::text(format!("Screenshot of {summary}: image {dw}×{dh}, scale {scale:.3}. {coordinates}")));
    Ok(output)
}

// ---- elements ----

#[derive(Default)]
struct Elements {
    next: u32,
    by_id: HashMap<u32, (isize, Element)>,
    order: VecDeque<u32>,
}

/// Element ids handed out at most, oldest forgotten first.
const MAX_ELEMENTS: usize = 5000;

/// The elements `tree` named, by id, with the window each is in.
static ELEMENTS: LazyLock<Mutex<Elements>> = LazyLock::new(Mutex::default);

fn register(window: isize, element: &Element) -> u32 {
    let mut elements = ELEMENTS.lock().unwrap_or_else(PoisonError::into_inner);
    elements.next += 1;
    let id = elements.next;
    elements.by_id.insert(id, (window, element.clone()));
    elements.order.push_back(id);
    while elements.order.len() > MAX_ELEMENTS {
        if let Some(old) = elements.order.pop_front() {
            elements.by_id.remove(&old);
        }
    }
    id
}

fn lookup(id: u32) -> Option<(isize, Element)> {
    ELEMENTS.lock().unwrap_or_else(PoisonError::into_inner).by_id.get(&id).cloned()
}

/// An element `spec` names in `window`: an id from `tree` (`e12`), or a name.
fn element_in(window: &Window, spec: &str, role: Option<&str>) -> Result<(Element, String)> {
    let spec = spec.trim();
    if let Some(id) = spec.strip_prefix(['e', 'E']).and_then(|n| n.parse::<u32>().ok()) {
        let (owner, element) = lookup(id).ok_or_else(|| format!("No element e{id}; read op `tree` again."))?;
        if owner != window.id {
            return Err(format!("Element e{id} is in window {owner}, not in {}; nothing was done.", window.describe()));
        }
        element.bounds().map_err(|_| format!("Element e{id} is gone; read op `tree` again."))?;
        let label = format!("{} \"{}\" (e{id})", element.role(), element.name());
        return Ok((element, label));
    }
    let tree = desktop::ui_tree(window.id, Patience::Driving).map_err(os)?;
    let found = find_by_name(&tree, spec, role)?;
    let id = register(window.id, &found.element);
    Ok((found.element.clone(), format!("{} \"{}\" (e{id})", found.role, found.name)))
}

fn refuse_password(element: &Element) -> Result<()> {
    if element.is_password() {
        return Err("That is a password field; I don't act on password fields. Ask the user to fill it.".into());
    }
    Ok(())
}

fn refuse_focused_password() -> Result<()> {
    match desktop::focused_element() {
        Some(focused) => refuse_password(&focused),
        None => Ok(()),
    }
}

fn tree(args: &Json) -> Result<ToolOutput> {
    let window = target(args)?;
    let scoped = util::str_arg(args, "element").filter(|spec| !spec.trim().is_empty());
    let node = match scoped {
        Some(spec) => element_in(&window, spec, util::str_arg(args, "role"))?.0.tree(),
        None => desktop::ui_tree(window.id, Patience::Driving),
    }
    .map_err(os)?;
    let view = view(&window);
    let depth = args.get("depth").and_then(Json::as_u64).map_or(30, |d| d.clamp(1, 100) as usize);
    let limits = TreeLimits { depth, lines: 400, value_chars: if scoped.is_some() { 4000 } else { 200 } };
    let body = render_tree(&node, view, &limits, &mut |element| register(window.id, element));
    Ok(util::ok(format!(
        "{} tree of {} (bounds in its screenshot's pixels, scale {:.3}):\n{body}",
        desktop::ELEMENTS,
        window.describe(),
        view.scale
    )))
}

// ---- input ----

fn button_arg(args: &Json) -> Result<MouseButton> {
    let name = util::str_arg(args, "button").unwrap_or("left");
    MouseButton::parse(name).ok_or_else(|| format!("Unknown button `{name}`: left, right or middle."))
}

/// A point to act at: on an element, or at `x`,`y` of the screenshot.
struct Spot {
    screen: (i32, i32),
    image: (i64, i64),
    label: String,
}

fn spot(window: &Window, element: Option<&str>, role: Option<&str>, xy: Option<(f64, f64)>) -> Result<Spot> {
    let view = view(window);
    let to_image = |(x, y): (i32, i32)| {
        (((x - view.origin.0) as f64 * view.scale).round() as i64, ((y - view.origin.1) as f64 * view.scale).round() as i64)
    };
    if let Some(spec) = element {
        let (element, label) = element_in(window, spec, role)?;
        refuse_password(&element)?;
        let bounds = element.bounds().unwrap_or_default();
        if bounds.is_empty() {
            return Err(format!("{label} has no area on screen (collapsed or scrolled away)."));
        }
        let screen = element.click_point().unwrap_or_else(|| bounds.center());
        return Ok(Spot { screen, image: to_image(screen), label });
    }
    let (x, y) = xy.ok_or("Give an `element` (from op `tree`) or `x` and `y` (pixels of the window's screenshot).")?;
    let screen = view.screen_point(x, y);
    let b = window.bounds;
    if !b.contains(screen) {
        let (w, h) = ((f64::from(b.w) * view.scale).round(), (f64::from(b.h) * view.scale).round());
        return Err(format!("{x},{y} is outside {} (its screenshot is {w}×{h}).", window.describe()));
    }
    Ok(Spot { screen, image: (x.round() as i64, y.round() as i64), label: format!("{x},{y}") })
}

fn xy(args: &Json) -> Option<(f64, f64)> {
    Some((util::num_arg(args, "x")?, util::num_arg(args, "y")?))
}

/// What is at `point`, when it is `window` (or its popup) and no password
/// field; brings the window to the front once when something else covers
/// the point.
fn on_window(window: &Window, point: (i32, i32)) -> Result<()> {
    desktop::point_on(window, point).map_err(os)?;
    if let Some(element) = desktop::element_at(point) {
        refuse_password(&element)?;
    }
    Ok(())
}

fn under(point: (i32, i32)) -> String {
    match desktop::element_at(point) {
        Some(element) => {
            let (role, name) = (element.role(), element.name());
            if name.is_empty() { format!(" on {role}") } else { format!(" on {role} \"{name}\"") }
        },
        None => String::new(),
    }
}

/// Whether `computer.headsUp` in `config.json` is on (the default).
fn heads_up_on(cx: &ToolCx) -> bool {
    crate::runtime::Settings::load(cx.agent_dir).0.computer_heads_up
}

/// Window `id`'s icon as a PNG.
fn icon_png(id: isize) -> Option<Vec<u8>> {
    let icon = desktop::icon(id)?;
    let mut png = Vec::new();
    encode_png(&mut png, icon.width, icon.height, true, &icon.rgba).ok()?;
    Some(png)
}

/// Before this agent first acts on `window` (or on another one than it
/// was last let use): the heads-up, and the user's answer.
fn ask_first(window: &Window, op: &str, args: &Json, cx: &ToolCx, cleared: &Mutex<Option<isize>>) -> Result<()> {
    if *cleared.lock().unwrap_or_else(PoisonError::into_inner) == Some(window.id) || !heads_up_on(cx) {
        return Ok(());
    }
    let request = HeadsUp {
        id: 0,
        item_id: cx.item_id.to_owned(),
        agent: cx.agent.map(str::to_owned),
        window: window.title.clone(),
        target: Target { id: window.id, process: window.process.clone(), bounds: window.bounds },
        icon: icon_png(window.id).map(Into::into),
        step: step_of(op, args),
        plan: plan_arg(args),
    };
    driving::heads_up(request, cx.abort)?;
    *cleared.lock().unwrap_or_else(PoisonError::into_inner) = Some(window.id);
    Ok(())
}

fn act(op: &'static str, args: &Json, cx: &ToolCx, cleared: &Mutex<Option<isize>>) -> Result<ToolOutput> {
    let window = target(args)?;
    ask_first(&window, op, args, cx, cleared)?;
    let guard = DriveGuard::new(
        Driving {
            item_id: cx.item_id.to_owned(),
            agent: cx.agent.map(str::to_owned),
            op,
            window: window.title.clone(),
            target: Some(Target { id: window.id, process: window.process.clone(), bounds: window.bounds }),
            step: step_of(op, args),
            plan: plan_arg(args),
            pointer: None,
        },
        cx.abort,
    );
    guard.check()?;
    let element = util::str_arg(args, "element").filter(|spec| !spec.trim().is_empty());
    let role = util::str_arg(args, "role");
    let name = window.describe();
    let done = match op {
        "focus" => {
            focus_for_typing(&window, element, role)?;
            match element {
                Some(spec) => {
                    let (element, label) = element_in(&window, spec, role)?;
                    refuse_password(&element)?;
                    element.focus().map_err(os)?;
                    format!("Focused {label} in {name}.")
                },
                None => format!("Focused {name}."),
            }
        },
        "click" => {
            let button = util::str_arg(args, "button").unwrap_or("left");
            let count = args.get("count").and_then(Json::as_u64).unwrap_or(1).clamp(1, 3) as u32;
            if let (Some(spec), "left", 1) = (element, button, count) {
                let (found, label) = element_in(&window, spec, role)?;
                refuse_password(&found)?;
                // Pressed through its pattern, no pointer: shown where it is.
                let bounds = found.bounds().unwrap_or_default();
                if let Some(how) = found.press() {
                    if !bounds.is_empty() {
                        guard.point(bounds.center(), true);
                    }
                    return Ok(util::ok(format!("{how} {label} in {name}.")));
                }
            }
            let pressed = button_arg(args)?;
            let spot = spot(&window, element, role, xy(args))?;
            on_window(&window, spot.screen)?;
            guard.check()?;
            guard.point(spot.screen, false);
            desktop::move_pointer(spot.screen).map_err(os)?;
            let target = under(spot.screen);
            for nth in 1..=count {
                if nth > 1 {
                    thread::sleep(Duration::from_millis(40));
                }
                desktop::click(pressed, nth).map_err(os)?;
                guard.point(spot.screen, true);
            }
            let what = match count {
                2 => "Double-clicked",
                3 => "Triple-clicked",
                _ if button == "right" => "Right-clicked",
                _ if button == "middle" => "Middle-clicked",
                _ => "Clicked",
            };
            format!("{what} {} at {},{}{target} in {name}.", spot.label, spot.image.0, spot.image.1)
        },
        "move" => {
            let spot = spot(&window, element, role, xy(args))?;
            on_window(&window, spot.screen)?;
            guard.point(spot.screen, false);
            desktop::move_pointer(spot.screen).map_err(os)?;
            format!("Moved the pointer to {},{}{} in {name}.", spot.image.0, spot.image.1, under(spot.screen))
        },
        "drag" => {
            let from = spot(&window, element, role, xy(args))?;
            let to = match args.get("to") {
                Some(Json::String(spec)) => spot(&window, Some(spec), None, None)?,
                Some(Json::Array(point)) if point.len() == 2 => {
                    let n = |v: &Json| v.as_f64().ok_or("`to` is [x, y] numbers.");
                    spot(&window, None, None, Some((n(&point[0])?, n(&point[1])?)))?
                },
                _ => return Err("drag needs `to`: an element id/name, or [x, y].".into()),
            };
            on_window(&window, from.screen)?;
            on_window(&window, to.screen)?;
            let button = button_arg(args)?;
            guard.point(from.screen, false);
            desktop::move_pointer(from.screen).map_err(os)?;
            desktop::mouse_button(button, true).map_err(os)?;
            let steps = 12;
            let moved = (1..=steps).try_for_each(|step| {
                guard.check()?;
                thread::sleep(Duration::from_millis(15));
                let at = (
                    from.screen.0 + (to.screen.0 - from.screen.0) * step / steps,
                    from.screen.1 + (to.screen.1 - from.screen.1) * step / steps,
                );
                guard.point(at, false);
                desktop::move_pointer(at).map_err(os)
            });
            // Release whatever happened, so no button stays held.
            desktop::mouse_button(button, false).map_err(os)?;
            moved?;
            format!("Dragged from {} to {} in {name}.", from.label, to.label)
        },
        "scroll" => {
            let dy = args.get("dy").and_then(Json::as_i64).unwrap_or(0).clamp(-50, 50) as i32;
            let dx = args.get("dx").and_then(Json::as_i64).unwrap_or(0).clamp(-50, 50) as i32;
            if dx == 0 && dy == 0 {
                return Err("scroll needs `dy` (notches, positive down) or `dx` (positive right).".into());
            }
            let spot = match (element, xy(args)) {
                (None, None) => {
                    let center = window.bounds.center();
                    let view = view(&window);
                    let image = view.image_rect(Rect { x: center.0, y: center.1, w: 0, h: 0 });
                    Spot { screen: center, image: (image.0, image.1), label: "the middle".into() }
                },
                (element, xy) => spot(&window, element, role, xy)?,
            };
            on_window(&window, spot.screen)?;
            guard.point(spot.screen, false);
            desktop::move_pointer(spot.screen).map_err(os)?;
            for _ in 0..dy.unsigned_abs() {
                guard.check()?;
                desktop::scroll(false, dy > 0).map_err(os)?;
                thread::sleep(Duration::from_millis(15));
            }
            for _ in 0..dx.unsigned_abs() {
                guard.check()?;
                desktop::scroll(true, dx > 0).map_err(os)?;
                thread::sleep(Duration::from_millis(15));
            }
            format!("Scrolled dy {dy}, dx {dx} at {}{} in {name}.", spot.label, under(spot.screen))
        },
        "type" => {
            let text = util::str_arg(args, "text").filter(|text| !text.is_empty()).ok_or("type needs `text`.")?;
            if text.chars().count() > MAX_TYPED {
                return Err(format!("Type at most {MAX_TYPED} characters per call; put long text in a file instead."));
            }
            focus_for_typing(&window, element, role)?;
            let into = match element {
                Some(spec) => {
                    let (element, label) = element_in(&window, spec, role)?;
                    refuse_password(&element)?;
                    element.focus().map_err(os)?;
                    format!(" into {label}")
                },
                None => String::new(),
            };
            refuse_focused_password()?;
            let typed = type_text(&guard, &window, text)?;
            format!("Typed {typed} characters{into} in {name}.")
        },
        "key" => {
            let chords = keys::parse(util::str_arg(args, "keys").unwrap_or_default())?;
            focus_for_typing(&window, element, role)?;
            if let Some(spec) = element {
                let (element, _) = element_in(&window, spec, role)?;
                refuse_password(&element)?;
                element.focus().map_err(os)?;
            }
            refuse_focused_password()?;
            // The agent's own Esc reaches its window, not the Esc that stops
            // it: with modifiers too (the stop key is Esc whatever is held).
            let esc = chords.iter().any(|chord| chord.key == desktop::Key::Vk(desktop::VK_ESCAPE));
            let pressed = if esc {
                desktop::stop_key_suspended(|| press_chords(&guard, &window, &chords))?
            } else {
                press_chords(&guard, &window, &chords)?
            };
            format!("Pressed {pressed} in {name}.")
        },
        _ => unreachable!("act ops"),
    };
    Ok(util::ok(done))
}

/// Type `text` into the focused control, in chunks, each after checking the
/// window still has the focus and Stop wasn't pressed.
fn type_text(guard: &DriveGuard, window: &Window, text: &str) -> Result<usize> {
    let mut chunk = String::new();
    let mut units = 0usize;
    let mut typed = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' if chars.peek() == Some(&'\n') => continue,
            '\r' => chunk.push('\n'),
            c => chunk.push(c),
        }
        units += c.len_utf16();
        typed += 1;
        if units >= TYPE_CHUNK || chars.peek().is_none() {
            guard.check().map_err(|error| format!("{error} ({} of {} characters typed)", typed - 1, text.chars().count()))?;
            desktop::foreground_is(window).map_err(|error| format!("{error}; stopped after typing {} characters.", typed - 1))?;
            desktop::type_text(&chunk).map_err(os)?;
            chunk.clear();
            units = 0;
            thread::sleep(Duration::from_millis(8));
        }
    }
    Ok(typed)
}

fn press_chords(guard: &DriveGuard, window: &Window, chords: &[Chord]) -> Result<String> {
    let mut done = Vec::new();
    let total: u32 = chords.iter().map(|chord| chord.repeat).sum();
    let mut pressed = 0u32;
    for chord in chords {
        for _ in 0..chord.repeat {
            guard.check().map_err(|error| format!("{error} ({pressed} of {total} keys pressed)"))?;
            desktop::foreground_is(window).map_err(|error| format!("{error}; stopped after {pressed} of {total} keys."))?;
            desktop::press(&chord.mods, chord.key).map_err(os)?;
            pressed += 1;
            thread::sleep(Duration::from_millis(40));
        }
        done.push(describe_chord(chord));
    }
    Ok(done.join(" "))
}

fn describe_chord(chord: &Chord) -> String {
    use dove_os::desktop::Key;
    let mut parts: Vec<String> = chord
        .mods
        .iter()
        .map(|m| match *m {
            VK_CONTROL => "ctrl".to_owned(),
            VK_SHIFT => "shift".to_owned(),
            VK_META => "cmd".to_owned(),
            _ => "alt".to_owned(),
        })
        .collect();
    parts.push(match chord.key {
        Key::Vk(vk @ 0x30..=0x5A) => (vk as u8 as char).to_ascii_lowercase().to_string(),
        Key::Vk(vk @ 0x70..=0x87) => format!("f{}", vk - 0x6F),
        Key::Vk(VK_RETURN) => "enter".into(),
        Key::Vk(VK_TAB) => "tab".into(),
        Key::Vk(0x1B) => "esc".into(),
        Key::Vk(vk) => format!("key 0x{vk:02X}"),
        Key::Char(c) => c.to_string(),
    });
    let chord_text = parts.join("+");
    if chord.repeat > 1 { format!("{chord_text}×{}", chord.repeat) } else { chord_text }
}

// ---- clipboard ----

fn clipboard(op: &'static str, args: &Json, cx: &ToolCx) -> Result<ToolOutput> {
    let guard = DriveGuard::new(
        Driving {
            item_id: cx.item_id.to_owned(),
            agent: cx.agent.map(str::to_owned),
            op,
            window: "the clipboard".into(),
            target: None,
            step: step_of(op, args),
            plan: plan_arg(args),
            pointer: None,
        },
        cx.abort,
    );
    guard.check()?;
    if op == "clipboard_get" {
        let Some(text) = desktop::clipboard_text().map_err(os)? else {
            return Ok(util::ok("The clipboard holds no text."));
        };
        let (shown, cut) = util::truncate_chars(&text, 20_000);
        let note = if cut { format!("\n… ({} characters in all)", text.chars().count()) } else { String::new() };
        return Ok(util::ok(format!("Clipboard text:\n{shown}{note}")));
    }
    let text = util::str_arg(args, "text").ok_or("clipboard_set needs `text`.")?;
    if text.len() > MAX_CLIPBOARD {
        return Err("That text is too long for clipboard_set (1 MB at most).".into());
    }
    desktop::set_clipboard_text(text).map_err(os)?;
    Ok(util::ok(format!("Put {} characters on the clipboard.", text.chars().count())))
}

/// The ops against a real window: a WinForms form, so Windows only.
#[cfg(all(test, windows))]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tools::{Tool, computer::ComputerTool, testing::Harness};

    /// A WinForms window of our own, small, in the primary screen's top
    /// right corner (notifications pop up in the bottom one): a notes box,
    /// a password box, a check box, a button.
    const FORM: &str = r#"
Add-Type -AssemblyName System.Windows.Forms
$f = New-Object Windows.Forms.Form
$f.Text = $args[0]
$f.StartPosition = 'Manual'
$wa = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
$f.Size = New-Object Drawing.Size(420, 300)
$f.Location = New-Object Drawing.Point(($wa.Right - 430), ($wa.Top + 10))
$t = New-Object Windows.Forms.TextBox; $t.Multiline = $true; $t.AccessibleName = 'Notes'; $t.SetBounds(10, 10, 380, 140)
$p = New-Object Windows.Forms.TextBox; $p.UseSystemPasswordChar = $true; $p.AccessibleName = 'Secret'; $p.SetBounds(10, 160, 200, 24)
$c = New-Object Windows.Forms.CheckBox; $c.Text = 'Wrap'; $c.SetBounds(220, 160, 80, 24)
$b = New-Object Windows.Forms.Button; $b.Text = 'Clear'; $b.SetBounds(10, 200, 100, 30); $b.Add_Click({ $t.Text = '' })
$f.Controls.AddRange(@($t, $p, $c, $b))
[Windows.Forms.Application]::Run($f)
"#;

    struct Form(std::process::Child);

    impl Drop for Form {
        fn drop(&mut self) {
            let _ = self.0.kill();
        }
    }

    /// Drives a real window: run with `--ignored` on a desktop you aren't
    /// using (it takes the focus for a moment). The form is WinForms.
    #[test]
    #[ignore = "drives a real window on the desktop"]
    fn drives_a_window_of_its_own() {
        let h = Harness::new();
        let title = format!("dove computer test {}", std::process::id());
        let script = h.path("form.ps1");
        std::fs::write(&script, FORM).unwrap();
        let _form = Form(
            std::process::Command::new("powershell")
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&script)
                .arg(&title)
                .spawn()
                .unwrap(),
        );
        let tool = ComputerTool::new();
        let run = |args: Json| {
            let output = tool.run(args, &h.cx());
            (output.is_error, h.text(&output), output)
        };
        assert!(
            wait_for(Duration::from_secs(20), || run(json!({ "op": "windows" })).1.contains(&title)),
            "the form never showed"
        );
        let window = json!(title);
        let (error, tree, _) = run(json!({ "op": "tree", "window": window }));
        assert!(!error, "{tree}");
        assert!(tree.contains("Edit \"Notes\"") && tree.contains("CheckBox \"Wrap\" ") && tree.contains("= (password)"), "{tree}");

        let (error, typed, _) = run(json!({ "op": "type", "window": window, "element": "Notes", "text": "hello from dove\nline two" }));
        assert!(!error, "{typed}");
        let (_, notes, _) = run(json!({ "op": "tree", "window": window, "element": "Notes" }));
        assert!(notes.contains("= \"hello from dove\\nline two\""), "{notes}");

        let (error, toggled, _) = run(json!({ "op": "click", "window": window, "element": "Wrap" }));
        assert!(!error && toggled.contains("CheckBox \"Wrap\""), "{toggled}");
        let (_, after, _) = run(json!({ "op": "tree", "window": window }));
        assert!(after.lines().any(|line| line.contains("CheckBox \"Wrap\"") && line.ends_with(" checked")), "{after}");
        let (error, refused, _) = run(json!({ "op": "type", "window": window, "element": "Secret", "text": "x" }));
        assert!(error && refused.contains("password field"), "{refused}");

        let (error, keys, _) = run(json!({ "op": "key", "window": window, "element": "Notes", "keys": "ctrl+end ctrl+shift+home delete" }));
        assert!(!error, "{keys}");
        let (_, notes, _) = run(json!({ "op": "tree", "window": window, "element": "Notes" }));
        assert!(!notes.contains(" = \""), "emptied: {notes}");

        // A click with the pointer (an edit box has no pattern) lands in
        // its middle; a click at a point of the tree's coordinates presses
        // the button there.
        let (error, clicked, _) = run(json!({ "op": "click", "window": window, "element": "Notes" }));
        assert!(!error && clicked.starts_with("Clicked Edit \"Notes\"") && clicked.contains("on Edit \"Notes\""), "{clicked}");
        run(json!({ "op": "type", "window": window, "text": "again" }));
        let (_, tree, _) = run(json!({ "op": "tree", "window": window }));
        assert!(tree.contains("= \"again\""), "{tree}");
        let clear = tree.lines().find(|line| line.contains("Button \"Clear\"")).unwrap();
        let at = clear.split_once(" @").unwrap().1;
        let (xy, size) = at.split_once(' ').unwrap();
        let (x, y) = xy.split_once(',').unwrap();
        let (w, h) = size.split_once('×').unwrap();
        let n = |s: &str| s.split_whitespace().next().unwrap().parse::<f64>().unwrap();
        let (cx_, cy_) = (n(x) + n(w) / 2., n(y) + n(h) / 2.);
        let (error, pressed, _) = run(json!({ "op": "click", "window": window, "x": cx_, "y": cy_ }));
        assert!(!error && pressed.contains("on Button \"Clear\""), "{pressed}");
        let (_, notes, _) = run(json!({ "op": "tree", "window": window, "element": "Notes" }));
        assert!(!notes.contains(" = \""), "cleared: {notes}");

        let (error, shot, output) = run(json!({ "op": "screenshot", "window": window }));
        assert!(!error && shot.contains(": image ") && shot.contains("scale 1.000"), "{shot}");
        assert_eq!(output.details.images.len(), 1);

        let (error, outside, _) = run(json!({ "op": "click", "window": window, "x": 5000, "y": 5000 }));
        assert!(error && outside.contains("is outside"), "{outside}");
        let (error, closed, _) = run(json!({ "op": "key", "window": window, "keys": "alt+f4" }));
        assert!(!error, "{closed}");
        assert!(wait_for(Duration::from_secs(5), || !run(json!({ "op": "windows" })).1.contains(&title)), "the form didn't close");
    }
}
