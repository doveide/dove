//! The page as the model reads it: Chrome's accessibility tree folded into
//! one line per meaningful node, each with a ref (`[ref=e12]`: the node's
//! backend DOM id, stable while the document lives), and lookups by role
//! and name.

use std::collections::HashMap;

use dove_llm::Json;

use super::cdp::clip;

const NAME_CHARS: usize = 100;
const TEXT_CHARS: usize = 300;
/// Deeper trees are cut (pathological nesting).
const MAX_DEPTH: usize = 200;

/// Roles that only group: their children take their place unless they
/// carry a name. A label's text goes when the control it names follows.
const TRANSPARENT: &[&str] =
    &["generic", "none", "presentation", "LabelText", "MenuListPopup", "LayoutTable", "LayoutTableRow", "LayoutTableCell"];
/// Roles that add nothing to read.
const SKIPPED: &[&str] = &["InlineTextBox", "LineBreak", "ListMarker"];
/// Roles whose value is what the user typed or picked.
const VALUED: &[&str] = &["textbox", "searchbox", "combobox", "spinbutton", "slider", "progressbar", "meter"];

/// A rendered snapshot.
#[derive(Debug, PartialEq)]
pub(super) struct Rendered {
    pub text: String,
    /// Lines left out past the budget.
    pub cut_lines: usize,
}

/// A node as printed.
struct Out {
    role: String,
    name: String,
    attrs: String,
    reference: Option<i64>,
    children: Vec<Out>,
}

impl Out {
    fn text(text: String) -> Self {
        Self { role: "text".into(), name: text, attrs: String::new(), reference: None, children: Vec::new() }
    }

    fn is_text(&self) -> bool {
        self.role == "text" && self.reference.is_none()
    }
}

struct Tree<'a> {
    by_id: HashMap<&'a str, &'a Json>,
}

fn role(node: &Json) -> &str {
    node["role"]["value"].as_str().unwrap_or_default()
}

fn name(node: &Json) -> String {
    collapse(node["name"]["value"].as_str().unwrap_or_default())
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn ignored(node: &Json) -> bool {
    node["ignored"].as_bool() == Some(true)
}

/// A property's value as `true`/`false`/a string (booleans and tristates).
fn property<'a>(node: &'a Json, key: &str) -> Option<&'a Json> {
    node["properties"].as_array()?.iter().find(|property| property["name"] == key).map(|property| &property["value"]["value"])
}

fn is_true(value: Option<&Json>) -> bool {
    value.is_some_and(|value| value.as_bool() == Some(true) || value.as_str() == Some("true"))
}

/// ` value="…" [checked] [level=2]`.
fn attrs(node: &Json) -> String {
    let mut out = String::new();
    if VALUED.contains(&role(node))
        && let Some(value) =
            node["value"]["value"].as_str().map(str::to_owned).or_else(|| node["value"]["value"].as_f64().map(|number| number.to_string()))
        && !value.is_empty()
    {
        out.push_str(&format!(" value=\"{}\"", clip(&value, NAME_CHARS)));
    }
    for key in ["checked", "pressed"] {
        match property(node, key) {
            Some(value) if value.as_str() == Some("mixed") => out.push_str(&format!(" [{key}=mixed]")),
            value if is_true(value) => out.push_str(&format!(" [{key}]")),
            _ => {}
        }
    }
    match property(node, "expanded").and_then(Json::as_bool) {
        Some(true) => out.push_str(" [expanded]"),
        Some(false) => out.push_str(" [collapsed]"),
        None => {}
    }
    if let Some(level) = property(node, "level").and_then(Json::as_f64) {
        out.push_str(&format!(" [level={level}]"));
    }
    for key in ["selected", "disabled", "required", "readonly", "focused"] {
        if is_true(property(node, key)) {
            out.push_str(&format!(" [{key}]"));
        }
    }
    if property(node, "invalid").and_then(Json::as_str).is_some_and(|value| value != "false") {
        out.push_str(" [invalid]");
    }
    out
}

impl<'a> Tree<'a> {
    fn new(nodes: &'a [Json]) -> Self {
        Self { by_id: nodes.iter().filter_map(|node| Some((node["nodeId"].as_str()?, node))).collect() }
    }

    /// `node` as printed nodes: itself, or its children when it only groups.
    fn build(&self, node: &Json, out: &mut Vec<Out>, depth: usize) {
        let role = role(node);
        if depth > MAX_DEPTH || SKIPPED.contains(&role) {
            return;
        }
        if role == "StaticText" {
            let text = name(node);
            if !ignored(node) && !text.is_empty() {
                out.push(Out::text(text));
            }
            return;
        }
        let mut children = Vec::new();
        for child in node["childIds"].as_array().into_iter().flatten().filter_map(Json::as_str) {
            if let Some(child) = self.by_id.get(child) {
                self.build(child, &mut children, depth + 1);
            }
        }
        let name = name(node);
        if ignored(node) || role.is_empty() || role == "RootWebArea" || (TRANSPARENT.contains(&role) && name.is_empty()) {
            out.extend(children);
            return;
        }
        // A button's or link's text repeats its name.
        if !name.is_empty() {
            children.retain(|child| !(child.is_text() && name.contains(child.name.as_str())));
        }
        out.push(Out {
            role: role.to_owned(),
            name,
            attrs: attrs(node),
            reference: node["backendDOMNodeId"].as_i64(),
            children: merge_text(children),
        });
    }
}

/// Adjacent text runs as one, without a label's text right before the
/// control it names.
fn merge_text(children: Vec<Out>) -> Vec<Out> {
    let mut merged: Vec<Out> = Vec::with_capacity(children.len());
    for child in children {
        match merged.last_mut() {
            Some(last) if last.is_text() && child.is_text() => {
                last.name.push(' ');
                last.name.push_str(&child.name);
            }
            Some(last) if last.is_text() && names(&last.name, &child.name) => *last = child,
            _ => merged.push(child),
        }
    }
    merged
}

/// Whether `text` ("Email:", "Name *") is the label of a control `name`d so.
fn names(text: &str, name: &str) -> bool {
    let label = text.trim().trim_end_matches([':', '*', ' ']).to_lowercase();
    !label.is_empty() && name.to_lowercase().starts_with(&label)
}

fn format(out: &Out, depth: usize, lines: &mut Vec<String>) {
    let indent = "  ".repeat(depth);
    if out.is_text() {
        lines.push(format!("{indent}- text: {}", clip(&out.name, TEXT_CHARS)));
        return;
    }
    let mut line = format!("{indent}- {}", out.role);
    if !out.name.is_empty() {
        line.push_str(&format!(" \"{}\"", clip(&out.name, NAME_CHARS)));
    }
    line.push_str(&out.attrs);
    if let Some(reference) = out.reference {
        line.push_str(&format!(" [ref=e{reference}]"));
    }
    match out.children.as_slice() {
        [only] if only.is_text() => {
            line.push_str(&format!(": {}", clip(&only.name, TEXT_CHARS)));
            lines.push(line);
        }
        children => {
            lines.push(line);
            for child in children {
                format(child, depth + 1, lines);
            }
        }
    }
}

/// The tree of `nodes` (`Accessibility.getFullAXTree`), or the subtree of
/// the DOM node `root`, within `max_chars`.
pub(super) fn render(nodes: &[Json], root: Option<i64>, max_chars: usize) -> Result<Rendered, String> {
    let tree = Tree::new(nodes);
    let start = match root {
        Some(backend) => nodes
            .iter()
            .filter(|node| node["backendDOMNodeId"].as_i64() == Some(backend))
            .min_by_key(|node| ignored(node))
            .ok_or_else(|| format!("e{backend} is not on the page any more; take a new snapshot."))?,
        None => nodes
            .iter()
            .find(|node| node.get("parentId").is_none())
            .or_else(|| nodes.first())
            .ok_or_else(|| "The page has no accessibility tree yet.".to_owned())?,
    };
    let mut outs = Vec::new();
    tree.build(start, &mut outs, 0);
    let mut lines = Vec::new();
    for out in merge_text(outs) {
        format(&out, 0, &mut lines);
    }
    let mut text = String::new();
    let mut kept = 0;
    for line in &lines {
        if text.len() + line.len() + 1 > max_chars {
            break;
        }
        text.push_str(line);
        text.push('\n');
        kept += 1;
    }
    if text.ends_with('\n') {
        text.pop();
    }
    Ok(Rendered { text, cut_lines: lines.len() - kept })
}

/// Backend ids and names of the nodes with `role` whose name is `name`
/// (case-insensitive; else containing it; any name when empty).
pub(super) fn find_by_role(nodes: &[Json], role_wanted: &str, name_wanted: &str) -> Vec<(i64, String)> {
    let want = collapse(name_wanted).to_lowercase();
    let candidates: Vec<(i64, String)> = nodes
        .iter()
        .filter(|node| !ignored(node) && role(node).eq_ignore_ascii_case(role_wanted.trim()))
        .filter_map(|node| Some((node["backendDOMNodeId"].as_i64()?, name(node))))
        .collect();
    if want.is_empty() {
        return candidates;
    }
    let exact: Vec<(i64, String)> = candidates.iter().filter(|(_, name)| name.to_lowercase() == want).cloned().collect();
    if !exact.is_empty() {
        return exact;
    }
    candidates.into_iter().filter(|(_, name)| name.to_lowercase().contains(&want)).collect()
}

/// `button "Submit"` for an accessibility node; `None` when it has no role.
pub(super) fn describe(node: &Json) -> Option<String> {
    let role = role(node);
    if ignored(node) || role.is_empty() || role == "generic" || role == "none" {
        return None;
    }
    let name = name(node);
    Some(if name.is_empty() { role.to_owned() } else { format!("{role} \"{}\"", clip(&name, NAME_CHARS)) })
}

/// Most changed lines an action's result lists.
const CHANGED_LINES: usize = 30;
/// A changed line, at most.
const CHANGED_CHARS: usize = 200;

/// The lines of a rendered snapshot without their nesting: what a diff
/// compares.
pub(super) fn flat_lines(text: &str) -> Vec<String> {
    text.lines().map(|line| line.trim_start()).map(|line| line.strip_prefix("- ").unwrap_or(line).to_owned()).collect()
}

/// A line without its ` [ref=eN]`: a list the page drew again is the same
/// list under new refs.
fn unreferenced(line: &str) -> String {
    match line.find(" [ref=e").and_then(|at| Some((at, at + line[at..].find(']')? + 1))) {
        Some((start, end)) => format!("{}{}", &line[..start], &line[end..]),
        None => line.to_owned(),
    }
}

/// What an action changed on the page, `before` and `after` as
/// [`flat_lines`]: lines that appeared (`+`, with their refs, to act on
/// next) and went (`-`), a line counting as itself under a new ref. `None`
/// when nothing did.
pub(super) fn changes(before: &[String], after: &[String]) -> Option<String> {
    let mut left: HashMap<String, usize> = HashMap::new();
    for line in before {
        *left.entry(unreferenced(line)).or_default() += 1;
    }
    let mut added = Vec::new();
    for line in after {
        match left.get_mut(&unreferenced(line)) {
            Some(count) if *count > 0 => *count -= 1,
            _ => added.push(line),
        }
    }
    let mut removed = Vec::new();
    for line in before {
        if let Some(count) = left.get_mut(&unreferenced(line))
            && *count > 0
        {
            *count -= 1;
            removed.push(line);
        }
    }
    if added.is_empty() && removed.is_empty() {
        return None;
    }
    let total = added.len() + removed.len();
    let mut out = String::from("Changed on the page:");
    let shown = added.iter().map(|line| ('+', line)).chain(removed.iter().map(|line| ('-', line))).take(CHANGED_LINES);
    for (sign, line) in shown {
        out.push_str(&format!("\n{sign} {}", clip(line, CHANGED_CHARS)));
    }
    if total > CHANGED_LINES {
        out.push_str(&format!("\n[{} more changed lines; snapshot for the whole page]", total - CHANGED_LINES));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn node(id: &str, role: &str, name: &str, backend: i64, children: &[&str]) -> Json {
        json!({
            "nodeId": id,
            "role": { "type": "role", "value": role },
            "name": { "type": "computedString", "value": name },
            "backendDOMNodeId": backend,
            "childIds": children,
            "ignored": false,
        })
    }

    fn page() -> Vec<Json> {
        let mut nodes = vec![
            json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Sign up" }, "backendDOMNodeId": 1, "childIds": ["2"] }),
            node("2", "generic", "", 2, &["3", "5l", "5", "8", "10", "12"]),
            node("3", "heading", "Create   account", 3, &["4"]),
            node("4", "StaticText", "Create account", 4, &["4a"]),
            node("4a", "InlineTextBox", "Create account", 4, &[]),
            node("5", "textbox", "Email", 5, &[]),
            node("8", "button", "Submit", 8, &["9"]),
            node("9", "StaticText", "Submit", 9, &[]),
            node("10", "paragraph", "", 10, &["11", "11b"]),
            node("11", "StaticText", "By signing up", 11, &[]),
            node("11b", "StaticText", "you agree.", 11, &[]),
            node("12", "checkbox", "Subscribe", 12, &[]),
            json!({ "nodeId": "13", "ignored": true, "role": { "value": "button" }, "name": { "value": "Hidden" }, "backendDOMNodeId": 13, "childIds": [] }),
            // <label>Email:</label>: its text names the textbox after it.
            node("5l", "LabelText", "", 50, &["5t"]),
            node("5t", "StaticText", "Email:", 51, &[]),
        ];
        for (n, parent) in [(1usize, "1"), (2, "2"), (3, "3")] {
            nodes[n]["parentId"] = json!(parent);
        }
        nodes[2]["properties"] = json!([{ "name": "level", "value": { "type": "integer", "value": 1 } }]);
        nodes[5]["value"] = json!({ "type": "string", "value": "ann@example.com" });
        nodes[5]["properties"] = json!([
            { "name": "required", "value": { "type": "boolean", "value": true } },
            { "name": "focused", "value": { "type": "boolean", "value": true } }
        ]);
        nodes[11]["properties"] = json!([{ "name": "checked", "value": { "type": "tristate", "value": "true" } }]);
        nodes
    }

    #[test]
    fn renders_one_line_per_meaningful_node_with_refs() {
        let rendered = render(&page(), None, 10_000).unwrap();
        assert_eq!(
            rendered.text,
            "- heading \"Create account\" [level=1] [ref=e3]\n\
             - textbox \"Email\" value=\"ann@example.com\" [required] [focused] [ref=e5]\n\
             - button \"Submit\" [ref=e8]\n\
             - paragraph [ref=e10]: By signing up you agree.\n\
             - checkbox \"Subscribe\" [checked] [ref=e12]"
        );
        assert_eq!(rendered.cut_lines, 0);
    }

    #[test]
    fn subtree_and_budget() {
        let rendered = render(&page(), Some(8), 10_000).unwrap();
        assert_eq!(rendered.text, "- button \"Submit\" [ref=e8]");
        assert!(render(&page(), Some(999), 10_000).unwrap_err().contains("e999"));
        let cut = render(&page(), None, 60).unwrap();
        assert_eq!(cut.text, "- heading \"Create account\" [level=1] [ref=e3]");
        assert_eq!(cut.cut_lines, 4);
    }

    #[test]
    fn finds_by_role_exactly_then_by_part() {
        let nodes = page();
        assert_eq!(find_by_role(&nodes, "button", "submit"), [(8, "Submit".to_owned())]);
        assert_eq!(find_by_role(&nodes, "TextBox", "mail"), [(5, "Email".to_owned())]);
        assert!(find_by_role(&nodes, "button", "Hidden").is_empty(), "ignored nodes are not targets");
        assert_eq!(find_by_role(&nodes, "checkbox", "").len(), 1);
        assert_eq!(describe(&nodes[6]).as_deref(), Some("button \"Submit\""));
        assert_eq!(describe(&nodes[1]), None);
    }

    /// The Discord run took a snapshot after every click and type: an
    /// action's result says what changed instead.
    #[test]
    fn changes_list_what_appeared_and_went_ignoring_redrawn_refs() {
        let before = flat_lines(
            "- heading \"Chat\" [level=1] [ref=e2]\n  - list [ref=e3]\n    - listitem [ref=e4]: hi\n  - text: No replies yet\n  - textbox \"Message\" [ref=e9]",
        );
        let after = flat_lines(
            "- heading \"Chat\" [level=1] [ref=e2]\n  - list [ref=e30]\n    - listitem [ref=e31]: hi\n    - listitem [ref=e32]: hello back\n  - textbox \"Message\" [ref=e9]",
        );
        assert_eq!(
            changes(&before, &after).as_deref(),
            Some("Changed on the page:\n+ listitem [ref=e32]: hello back\n- text: No replies yet")
        );
        assert_eq!(changes(&before, &before), None);
        let many: Vec<String> = (0..40).map(|n| format!("text: row {n}")).collect();
        let text = changes(&[], &many).unwrap();
        assert!(text.lines().count() == 32 && text.ends_with("[10 more changed lines; snapshot for the whole page]"), "{text}");
    }
}
