//! On-demand memory tools (`memory_recall` and `memory_read`), reached through
//! the tool gateway so they add zero tokens to the static system prompt.

use std::sync::Arc;

use dove_llm::{Json, ToolSpec};
use serde_json::json;

use super::{Concurrency, Tier, Tool, ToolCx, ToolOutput, ToolTier, util};
use crate::{
    memory::{DeltaOp, MemoryDelta, Veracity, apply_delta, read_by_id, recall, store::capture_anchors},
    session::SessionStore,
};

pub const RECALL_NAME: &str = "memory_recall";
pub const READ_NAME: &str = "memory_read";

#[derive(Clone, Default)]
pub struct MemoryRecallTool {
    store: Option<Arc<SessionStore>>,
}

impl MemoryRecallTool {
    pub fn new(store: Option<Arc<SessionStore>>) -> Self {
        Self { store }
    }
}

impl Tool for MemoryRecallTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: RECALL_NAME.into(),
            description: "Search project and personal code-anchored memory in dove.db (ranked by BM25, veracity, recency, and live git blob-SHA freshness).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keywords to search for (empty lists top recent memories)." },
                    "limit": { "type": "integer", "description": "Maximum memories to return (default 6, max 20)." }
                }
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn concurrency(&self, _args: &Json) -> Concurrency {
        Concurrency::Shared
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let query = util::str_arg(&args, "query").unwrap_or("");
        let limit = args.get("limit").and_then(Json::as_u64).unwrap_or(6).clamp(1, 20) as usize;
        let owned;
        let store: &SessionStore = match self.store.as_deref() {
            Some(s) => s,
            None => match SessionStore::open(cx.agent_dir) {
                Ok(s) => {
                    owned = s;
                    &owned
                }
                Err(_) => return util::err("Could not open dove.db for memory recall."),
            },
        };
        let hits = match recall(store, cx.cwd, query, limit) {
            Ok(hits) => hits,
            Err(err) => return util::err(format!("Memory recall failed: {err}")),
        };
        if hits.is_empty() {
            return util::ok("No matching project memories found.");
        }
        let mut lines = Vec::with_capacity(hits.len());
        for hit in hits {
            let stale = hit.staleness_tag().map(|t| format!(" {t}")).unwrap_or_default();
            let anchors = if hit.record.anchors.is_empty() {
                String::new()
            } else {
                let list: Vec<&str> = hit.record.anchors.iter().map(|a| a.rel_path.as_str()).collect();
                format!(" [anchors: {}]", list.join(", "))
            };
            let preview: String = hit.record.body.lines().take(3).collect::<Vec<_>>().join(" | ");
            lines.push(format!(
                "- `{}` [{}] **{}** ({}, score {:.2}){}{}\n  {}",
                hit.record.id,
                hit.record.category,
                hit.record.title,
                hit.record.veracity.as_str(),
                hit.score,
                anchors,
                stale,
                preview
            ));
        }
        util::ok(lines.join("\n"))
    }
}

#[derive(Clone, Default)]
pub struct MemoryReadTool {
    store: Option<Arc<SessionStore>>,
}

impl MemoryReadTool {
    pub fn new(store: Option<Arc<SessionStore>>) -> Self {
        Self { store }
    }
}

impl Tool for MemoryReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: READ_NAME.into(),
            description: "Read a full code-anchored memory entry by `id`, or save/update (`action: \"save\"` / `\"obsolete\"`) a verified project decision anchored to relative file paths.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "description": "\"read\" (default), \"save\", or \"obsolete\"." },
                    "id": { "type": "string", "description": "Memory id to read." },
                    "category": { "type": "string", "description": "Category when saving (architecture, conventions, pitfalls, user_decisions)." },
                    "title": { "type": "string", "description": "Short title when saving or obsoleting." },
                    "body": { "type": "string", "description": "Concise fact or decision body when saving." },
                    "files": { "type": "array", "items": { "type": "string" }, "description": "Relative file paths to git-blob-SHA anchor." }
                }
            }),
            strict: false,
        }
    }

    fn tier(&self, args: &Json) -> ToolTier {
        let action = util::str_arg(args, "action").unwrap_or("read");
        let tier = if action == "read" { Tier::Read } else { Tier::Write };
        ToolTier { tier, override_reason: None }
    }

    fn concurrency(&self, args: &Json) -> Concurrency {
        if util::str_arg(args, "action").unwrap_or("read") == "read" { Concurrency::Shared } else { Concurrency::Exclusive }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let owned;
        let store: &SessionStore = match self.store.as_deref() {
            Some(s) => s,
            None => match SessionStore::open(cx.agent_dir) {
                Ok(s) => {
                    owned = s;
                    &owned
                }
                Err(_) => return util::err("Could not open dove.db for memory access."),
            },
        };
        let action = util::str_arg(&args, "action").unwrap_or("read");
        match action {
            "read" => {
                let Some(id) = util::str_arg(&args, "id").map(str::trim).filter(|s| !s.is_empty()) else {
                    return util::err("`id` is required when reading a memory.");
                };
                match read_by_id(store, cx.cwd, id) {
                    Ok(Some(hit)) => {
                        let mut out = format!(
                            "# [{}] {} ({})\nid: {}\n",
                            hit.record.category,
                            hit.record.title,
                            hit.record.veracity.as_str(),
                            hit.record.id
                        );
                        if let Some(tag) = hit.staleness_tag() {
                            out.push_str(&format!("{tag}\n"));
                        }
                        if !hit.record.anchors.is_empty() {
                            out.push_str("anchors:\n");
                            for a in &hit.record.anchors {
                                out.push_str(&format!("- {} ({})\n", a.rel_path, &a.git_blob_sha[..a.git_blob_sha.len().min(10)]));
                            }
                        }
                        out.push('\n');
                        out.push_str(&hit.record.body);
                        util::ok(out)
                    }
                    Ok(None) => util::err(format!("No memory found with id `{id}`.")),
                    Err(err) => util::err(format!("Memory read failed: {err}")),
                }
            }
            "save" => {
                let Some(title) = util::str_arg(&args, "title").map(str::trim).filter(|s| !s.is_empty()) else {
                    return util::err("`title` is required to save a memory.");
                };
                let Some(body) = util::str_arg(&args, "body").map(str::trim).filter(|s| !s.is_empty()) else {
                    return util::err("`body` is required to save a memory.");
                };
                let category = util::str_arg(&args, "category").unwrap_or("user_decisions");
                let anchors: Vec<(String, Option<String>)> = args
                    .get("files")
                    .and_then(Json::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Json::as_str)
                    .map(|p| (p.to_owned(), None))
                    .collect();
                let anchored_count = capture_anchors(cx.cwd, &anchors).len();
                match apply_delta(
                    store,
                    cx.cwd,
                    MemoryDelta {
                        op: DeltaOp::Merge,
                        scope: "project",
                        category,
                        title,
                        body,
                        veracity: Veracity::Extracted,
                        source_session_id: None,
                        anchors: &anchors,
                    },
                ) {
                    Ok(id) => util::ok(format!("Saved memory `{id}` ({title}) with {anchored_count} valid code anchor(s).")),
                    Err(err) => util::err(format!("Saving memory failed: {err}")),
                }
            }
            "obsolete" => {
                let Some(title) = util::str_arg(&args, "title").map(str::trim).filter(|s| !s.is_empty()) else {
                    return util::err("`title` is required to obsolete a memory.");
                };
                let category = util::str_arg(&args, "category").unwrap_or("user_decisions");
                match apply_delta(
                    store,
                    cx.cwd,
                    MemoryDelta {
                        op: DeltaOp::Obsolete,
                        scope: "project",
                        category,
                        title,
                        body: "",
                        veracity: Veracity::Extracted,
                        source_session_id: None,
                        anchors: &[],
                    },
                ) {
                    Ok(id) if !id.is_empty() => util::ok(format!("Marked memory `{title}` (`{id}`) obsolete.")),
                    Ok(_) => util::ok(format!("No active memory matched `{title}` in category `{category}`.")),
                    Err(err) => util::err(format!("Obsoleting memory failed: {err}")),
                }
            }
            other => util::err(format!("Unknown memory_read action `{other}`: expected read, save, or obsolete.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::testing::Harness;

    #[test]
    fn memory_tools_use_shared_store_and_report_accurate_save_and_obsolete() {
        let h = Harness::new();
        let db_dir = crate::session::testing::TempDir::new();
        let store = Arc::new(SessionStore::open(db_dir.path()).unwrap());
        h.write_file("src/lib.rs", "pub fn init() {}\n");

        let read_tool = MemoryReadTool::new(Some(store.clone()));
        let recall_tool = MemoryRecallTool::new(Some(store.clone()));

        // Saving with one valid relative file and one invalid escaping path reports 1 valid anchor.
        let saved = h.run(
            &read_tool,
            json!({
                "action": "save",
                "category": "architecture",
                "title": "Init flow",
                "body": "Calls init() at startup.",
                "files": ["src/lib.rs", "../outside.rs", "C:/Windows/win.ini"]
            }),
        );
        assert!(!saved.is_error);
        let saved_text = h.text(&saved);
        assert!(saved_text.contains("1 valid code anchor(s)"), "{saved_text}");

        let recalled = h.run(&recall_tool, json!({ "query": "Init flow" }));
        assert!(!recalled.is_error);
        let recalled_text = h.text(&recalled);
        assert!(recalled_text.contains("Init flow") && recalled_text.contains("extracted"), "{recalled_text}");

        // Obsoleting a nonexistent title reports no match rather than claiming success.
        let miss = h.run(&read_tool, json!({ "action": "obsolete", "category": "architecture", "title": "Nope" }));
        assert!(h.text(&miss).contains("No active memory matched"));

        // Obsoleting the existing title marks it obsolete.
        let hit = h.run(&read_tool, json!({ "action": "obsolete", "category": "architecture", "title": "Init flow" }));
        assert!(h.text(&hit).contains("obsolete"));
    }
}
