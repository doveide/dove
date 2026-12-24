//! Unified append-only JSONL Telemetry Trace (`dove-trace/v1`).
//!
//! Activated whenever `DOVE_TRACE_PATH` is set in the environment (zero cost when
//! unset). Works identically for **all** sessions — both `Flock (default)`
//! (`BUILTIN_ID`) and custom `.dove-flow` runs — so live visualization, replay,
//! and reproducible A/B benchmarks all consume the exact same ground-truth stream.

use std::{
    fs::{File, OpenOptions},
    io::Write,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use dove_llm::Usage;
use serde_json::{Value as Json, json};

struct TraceSink {
    file: Mutex<File>,
    started: Instant,
    seq: AtomicU64,
}

static SINK: OnceLock<Option<TraceSink>> = OnceLock::new();

fn sink() -> Option<&'static TraceSink> {
    SINK.get_or_init(|| {
        let path = std::env::var("DOVE_TRACE_PATH").ok()?;
        let path = path.trim();
        if path.is_empty() {
            return None;
        }
        if let Some(parent) = std::path::Path::new(path).parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = OpenOptions::new().create(true).append(true).open(path).ok()?;
        Some(TraceSink { file: Mutex::new(file), started: Instant::now(), seq: AtomicU64::new(0) })
    })
    .as_ref()
}

pub(crate) fn enabled() -> bool {
    sink().is_some()
}

pub(crate) fn emit(node: Option<&str>, agent: Option<&str>, mut payload: Json) {
    let Some(s) = sink() else { return };
    let seq = s.seq.fetch_add(1, Ordering::Relaxed) + 1;
    let t_ms = s.started.elapsed().as_millis() as u64;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("seq".into(), json!(seq));
        obj.insert("t_ms".into(), json!(t_ms));
        if let Some(n) = node {
            obj.insert("node".into(), json!(n));
        }
        if let Some(a) = agent {
            obj.insert("agent".into(), json!(a));
        }
    }
    if let Ok(line) = serde_json::to_string(&payload)
        && let Ok(mut f) = s.file.lock()
    {
        let _ = writeln!(f, "{line}");
        let _ = f.flush();
    }
}

pub(crate) fn emit_flow_header(flow: &dove_flow::Flow, run_id: &str, asked: &str) {
    if !enabled() {
        return;
    }
    let proof = dove_flow::verify::verify_flow(flow, dove_flow::verify::VerifyPolicy::default());
    let violations: Vec<String> = proof.violations.iter().map(|v| format!("{v:?}")).collect();
    emit(
        None,
        None,
        json!({
            "ev": "header",
            "schema": "dove-trace/v1",
            "run_id": run_id,
            "flow_id": flow.id.as_str(),
            "flow_name": flow.name,
            "talk_mode": format!("{:?}", flow.talk).to_lowercase(),
            "asked": asked.chars().take(240).collect::<String>(),
            "experiments": {
                "graph": std::env::var("DOVE_EXP_GRAPH").ok(),
                "mailbox": std::env::var("DOVE_EXP_MAILBOX").ok().or_else(|| std::env::var("DOVE_EXP_ZERO_ACK").ok()),
                "compact": std::env::var("DOVE_EXP_COMPACT").ok().or_else(|| std::env::var("DOVE_EXP_ALGEBRAIC_COMPACT").ok()),
            },
            "verify_on_load": {
                "safe": proof.is_safe(),
                "violations": violations,
            }
        }),
    );
}

// Flat telemetry event fields matching the dove-trace/v1 JSONL schema.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_llm_turn(
    node: Option<&str>,
    agent: Option<&str>,
    provider: &str,
    model: &str,
    usage: &Usage,
    stop_reason: &str,
    latency_ms: u64,
    tool_calls: usize,
) {
    if !enabled() {
        return;
    }
    let total_in = usage.input + usage.cache_read + usage.cache_write;
    let cache_hit_pct = if total_in > 0 { (usage.cache_read as f64 * 100.0) / (total_in as f64) } else { 0.0 };
    emit(
        node,
        agent,
        json!({
            "ev": "llm_turn",
            "provider": provider,
            "model": model,
            "input": usage.input,
            "output": usage.output,
            "cache_read": usage.cache_read,
            "cache_write": usage.cache_write,
            "reasoning": usage.reasoning,
            "cache_hit_pct": (cache_hit_pct * 10.0).round() / 10.0,
            "cost_usd": usage.cost.total,
            "latency_ms": latency_ms,
            "stop_reason": stop_reason,
            "tool_calls": tool_calls,
        }),
    );
}

pub(crate) fn emit_tool_call(node: Option<&str>, agent: Option<&str>, tool: &str, is_error: bool, duration_ms: u64, files: &[String]) {
    if !enabled() {
        return;
    }
    emit(
        node,
        agent,
        json!({
            "ev": "tool_call",
            "tool": tool,
            "is_error": is_error,
            "duration_ms": duration_ms,
            "files": files,
        }),
    );
}

pub(crate) fn emit_context_pack(node: Option<&str>, agent: Option<&str>, chars: usize, files: usize, built_ms: u64) {
    if !enabled() {
        return;
    }
    emit(
        node,
        agent,
        json!({
            "ev": "context_pack",
            "chars": chars,
            "files": files,
            "built_ms": built_ms,
        }),
    );
}

pub(crate) fn emit_mail(
    from: &str,
    to: &str,
    kind: &str,
    intent: Option<&str>,
    topic: Option<&str>,
    contract_seq: Option<u64>,
    woken: usize,
    body_bytes: usize,
) {
    if !enabled() {
        return;
    }
    emit(
        None,
        Some(from),
        json!({
            "ev": "mail",
            "from": from,
            "to": to,
            "kind": kind,
            "intent": intent,
            "topic": topic,
            "contract_seq": contract_seq,
            "woken": woken,
            "body_bytes": body_bytes,
        }),
    );
}

pub(crate) fn emit_mail_suppressed(from: &str, to: &str, reason: &str, body_bytes: usize) {
    if !enabled() {
        return;
    }
    emit(
        None,
        Some(from),
        json!({
            "ev": "mail_suppressed",
            "from": from,
            "to": to,
            "reason": reason,
            "body_bytes": body_bytes,
        }),
    );
}

pub(crate) fn emit_pddmin(node: Option<&str>, culprits: &[String], probes: usize, total_workers: usize, elapsed_ms: u64) {
    if !enabled() {
        return;
    }
    emit(
        node,
        None,
        json!({
            "ev": "p_ddmin",
            "culprits": culprits,
            "probes": probes,
            "total_workers": total_workers,
            "elapsed_ms": elapsed_ms,
            "llm_tokens": 0,
        }),
    );
}
