//! Whole-binary analysis: `start_sweep` starts (or resumes) a native sweep
//! that decompiles every function candidate on the server's sweep workers,
//! `sweep_job_status` reports it (long-polling with `wait_ms`),
//! `cancel_sweep` stops it, `list_store` finds the sweep a binary already
//! has, and `read_sweep_page` reads each candidate's result status.
//!
//! The counts are the engine's durable ones; a stop reason is its word.

use serde_json::{Value, json};

use super::common::{Status, hex, parse_address, valid_binary_id};
use super::text;

/// Rows of one `read_sweep_page` call (the engine's default page; the
/// reply budget below holds it).
pub const RESULT_PAGE: usize = 128;
const RESULT_REPLY_BYTES: usize = 256 * 1024;

/// How long one `sweep_job_status` call waits for the job to end before it
/// answers with the progress so far.
pub const STATUS_WAIT_MS: u64 = 500;

/// How a sweep job stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Running,
    /// The job ended: the engine's stop reason (`finished`, `cancelled`,
    /// `time_budget`, `candidate_budget`, `claimed_elsewhere`, `stalled`).
    Finished(String),
    /// The job failed: the engine's message. Published results are kept.
    Failed(String),
}

/// The result counts of a sweep's candidates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Function candidates the sweep covers.
    pub candidates: usize,
    /// Candidates without a result yet.
    pub pending: usize,
    pub complete: usize,
    pub partial: usize,
    pub unsupported: usize,
    pub failed: usize,
}

impl Counts {
    fn parse(progress: &Value) -> Option<Counts> {
        let count = |key: &str| progress[key].as_u64().map(|count| count as usize);
        Some(Counts {
            candidates: count("candidate_count")?,
            pending: count("pending")?,
            complete: count("complete").unwrap_or(0),
            partial: count("partial").unwrap_or(0),
            unsupported: count("unsupported").unwrap_or(0),
            failed: count("failed").unwrap_or(0),
        })
    }

    /// Candidates with a result.
    pub fn done(&self) -> usize {
        self.candidates.saturating_sub(self.pending)
    }
}

/// One report of a sweep job (`start_sweep`, `sweep_job_status`,
/// `cancel_sweep`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobReport {
    pub sweep_id: String,
    pub state: JobState,
    /// Known once the job has published its first update.
    pub counts: Option<Counts>,
    /// Since the job started (the run's own time once it ended).
    pub elapsed_ms: Option<u64>,
    /// Worker threads the job runs on.
    pub workers: Option<usize>,
}

/// What a sweep call answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobReply {
    Report(JobReport),
    /// The engine's sweep lane is full: nothing started; ask again later.
    Busy {
        after_ms: u64,
    },
    /// The format has no native sweep (a container, managed code): the
    /// engine's message.
    Unsupported(String),
}

/// `start_sweep` arguments: resume `sweep_id`, or prepare the binary's
/// sweep with the engine's discovery limits.
pub fn start_arguments(binary_id: &str, sweep_id: Option<&str>) -> Value {
    let mut arguments = json!({ "binary_id": binary_id });
    if let Some(sweep_id) = sweep_id {
        arguments["sweep_id"] = json!(sweep_id);
    }
    arguments
}

/// `sweep_job_status` arguments, waiting up to [`STATUS_WAIT_MS`].
pub fn status_arguments(binary_id: &str, sweep_id: &str) -> Value {
    json!({ "binary_id": binary_id, "sweep_id": sweep_id, "wait_ms": STATUS_WAIT_MS })
}

/// `cancel_sweep` arguments.
pub fn cancel_arguments(binary_id: &str, sweep_id: &str) -> Value {
    json!({ "binary_id": binary_id, "sweep_id": sweep_id })
}

impl JobReply {
    /// Read a sweep call's reply for `binary_id` (and `sweep_id`, once the
    /// job is known): a report for another binary or sweep is an error.
    pub fn parse(reply: &Value, binary_id: &str, sweep_id: Option<&str>) -> Result<JobReply, String> {
        match reply["status"].as_str() {
            Some("busy") => return Ok(JobReply::Busy { after_ms: reply["retry_after_ms"].as_u64().unwrap_or(250).clamp(50, 5_000) }),
            Some("unsupported") => {
                return Ok(JobReply::Unsupported(text::label(
                    reply["message"].as_str().unwrap_or("This file has no native code to decompile."),
                )));
            }
            _ => {}
        }
        let id = reply["sweep_id"].as_str().ok_or("The analysis reply names no sweep.")?;
        if reply["binary_id"].as_str() != Some(binary_id) || sweep_id.is_some_and(|expected| expected != id) || !valid_binary_id(id) {
            return Err("The analysis reply is about another binary.".to_owned());
        }
        let (state, progress) = match reply["status"].as_str() {
            Some("running") => (JobState::Running, reply),
            Some("finished") => (
                JobState::Finished(text::label(reply["stop_reason"].as_str().ok_or("The analysis ended without a reason.")?)),
                &reply["report"]["progress"],
            ),
            Some("failed" | "no_job") => {
                (JobState::Failed(text::label(reply["message"].as_str().unwrap_or("The engine no longer runs this analysis."))), reply)
            }
            _ => return Err("The analysis reply has an unknown status.".to_owned()),
        };
        let elapsed_ms = reply["report"]["elapsed_ms"].as_u64().or_else(|| reply["elapsed_ms"].as_u64());
        Ok(JobReply::Report(JobReport {
            sweep_id: id.to_owned(),
            state,
            counts: Counts::parse(progress),
            elapsed_ms,
            workers: reply["workers"].as_u64().or_else(|| reply["report"]["workers"].as_u64()).map(|workers| workers as usize),
        }))
    }
}

/// The sweep the store already holds for `binary_id` (`list_store` with
/// `binary_id`): the native one with the most results, ties to the
/// smallest ID.
pub fn stored_sweep(list_store: &Value, binary_id: &str) -> Option<(String, Counts)> {
    let entry = list_store["binaries"].as_array()?.iter().find(|entry| entry["binary_id"] == binary_id)?;
    entry["sweeps"]
        .as_array()?
        .iter()
        .filter(|sweep| sweep["kind"] == "native")
        .filter_map(|sweep| {
            let id = sweep["sweep_id"].as_str().filter(|id| valid_binary_id(id))?;
            Some((id.to_owned(), Counts::parse(&sweep["progress"])?))
        })
        .min_by(|(a_id, a), (b_id, b)| b.done().cmp(&a.done()).then_with(|| a_id.cmp(b_id)))
}

/// `list_store` arguments for one binary.
pub fn store_arguments(binary_id: &str) -> Value {
    json!({ "binary_id": binary_id, "limit": 1 })
}

/// A function's result in a sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionResult {
    /// No result yet.
    Pending,
    Complete,
    Partial,
    Unsupported,
    Failed,
}

/// One page of `read_sweep_page`: each candidate's start and result, in
/// the sweep's order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResultPage {
    pub rows: Vec<(u64, FunctionResult)>,
    pub next_offset: Option<usize>,
}

/// `read_sweep_page` arguments.
pub fn page_arguments(binary_id: &str, sweep_id: &str, offset: usize, limit: usize) -> Value {
    json!({
        "binary_id": binary_id, "sweep_id": sweep_id, "offset": offset,
        "limit": limit.clamp(1, RESULT_PAGE), "max_reply_bytes": RESULT_REPLY_BYTES,
    })
}

impl ResultPage {
    /// Read the page that starts at `offset` of `sweep_id`; rows whose
    /// result names another function than its candidate are refused.
    pub fn parse(reply: &Value, binary_id: &str, sweep_id: &str, offset: usize) -> Result<ResultPage, String> {
        if reply["binary_id"] != binary_id || reply["sweep_id"] != sweep_id || reply["offset"] != offset {
            return Err("The analysis results are for another page.".to_owned());
        }
        let entries = reply["entries"].as_array().ok_or("The analysis results have no rows.")?;
        let mut rows = Vec::with_capacity(entries.len());
        for entry in entries {
            let candidate = parse_address(&entry["candidate"]["address"]).ok_or("An analysis row has no address.")?;
            let result = &entry["result"];
            let status = if result.is_null() {
                FunctionResult::Pending
            } else {
                if parse_address(&result["address"]) != Some(candidate) {
                    return Err(format!("The analysis result at {} is for another function.", hex(candidate)));
                }
                match Status::parse(&result["status"]) {
                    Status::Complete => FunctionResult::Complete,
                    Status::Partial => FunctionResult::Partial,
                    Status::Unsupported => FunctionResult::Unsupported,
                    _ => FunctionResult::Failed,
                }
            };
            rows.push((candidate, status));
        }
        let next_offset = reply["next_offset"].as_u64().map(|next| next as usize);
        if next_offset.is_some_and(|next| next != offset + rows.len() || rows.is_empty()) {
            return Err("The analysis results do not continue where they should.".to_owned());
        }
        Ok(ResultPage { rows, next_offset })
    }
}

/// A stop reason in the user's words ("the time limit").
pub fn stop_reason_text(reason: &str) -> String {
    match reason {
        "finished" => "finished".to_owned(),
        "cancelled" => "stopped".to_owned(),
        "time_budget" => "the time limit".to_owned(),
        "candidate_budget" => "the function limit".to_owned(),
        "claimed_elsewhere" => "another process holds the rest".to_owned(),
        "stalled" => "the workers stopped answering".to_owned(),
        other => other.replace('_', " "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BINARY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SWEEP: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn report(reply: Value) -> JobReport {
        match JobReply::parse(&reply, BINARY, None).unwrap() {
            JobReply::Report(report) => report,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_running_job_reports_its_counts() {
        let running = report(json!({
            "status": "running", "binary_id": BINARY, "sweep_id": SWEEP, "workers": 4, "elapsed_ms": 1200,
            "candidate_count": 522, "pending": 100, "complete": 400, "partial": 20, "unsupported": 1, "failed": 1,
        }));
        assert_eq!(running.state, JobState::Running);
        let counts = running.counts.unwrap();
        assert_eq!((counts.done(), counts.candidates, counts.partial), (422, 522, 20));
        assert_eq!((running.workers, running.elapsed_ms), (Some(4), Some(1200)));
        // Before its first update a job has no counts yet.
        assert_eq!(report(json!({"status": "running", "binary_id": BINARY, "sweep_id": SWEEP})).counts, None);
    }

    #[test]
    fn a_finished_job_reads_its_report() {
        let finished = report(json!({
            "status": "finished", "binary_id": BINARY, "sweep_id": SWEEP, "stop_reason": "finished", "elapsed_ms": 900,
            "report": {"elapsed_ms": 612, "workers": 3, "progress": {
                "candidate_count": 522, "pending": 0, "complete": 513, "partial": 9, "unsupported": 0, "failed": 0}},
        }));
        assert_eq!(finished.state, JobState::Finished("finished".into()));
        assert_eq!(finished.elapsed_ms, Some(612), "the run's own time");
        assert_eq!(finished.counts.unwrap().partial, 9);
    }

    #[test]
    fn busy_unsupported_and_foreign_replies() {
        assert_eq!(JobReply::parse(&json!({"status": "busy", "retry_after_ms": 1}), BINARY, None), Ok(JobReply::Busy { after_ms: 50 }));
        assert!(matches!(JobReply::parse(&json!({"status": "unsupported", "message": "DEX"}), BINARY, None), Ok(JobReply::Unsupported(_))));
        let other = json!({"status": "running", "binary_id": BINARY, "sweep_id": SWEEP});
        assert!(JobReply::parse(&other, BINARY, Some(&"c".repeat(64))).is_err());
        assert!(JobReply::parse(&other, &"d".repeat(64), None).is_err());
    }

    #[test]
    fn the_store_names_the_furthest_native_sweep() {
        let sweep = |id: &str, kind: &str, pending: u64| {
            json!({"kind": kind, "sweep_id": id, "progress": {
                "candidate_count": 10, "pending": pending, "complete": 10 - pending, "partial": 0, "unsupported": 0, "failed": 0}})
        };
        let store = json!({"binaries": [{"binary_id": BINARY, "sweeps": [
            sweep(&"9".repeat(64), "native", 6), sweep(SWEEP, "native", 2), sweep(&"1".repeat(64), "dex", 0)]}]});
        let (id, counts) = stored_sweep(&store, BINARY).unwrap();
        assert_eq!((id.as_str(), counts.pending), (SWEEP, 2));
        assert_eq!(stored_sweep(&store, &"e".repeat(64)), None);
    }

    #[test]
    fn result_pages_check_their_rows_and_continuation() {
        let page = json!({"binary_id": BINARY, "sweep_id": SWEEP, "offset": 0, "next_offset": 2, "entries": [
            {"candidate": {"address": "0x20"}, "result": null},
            {"candidate": {"address": "0x30"}, "result": {"address": "0x30", "status": "partial"}},
        ]});
        let read = ResultPage::parse(&page, BINARY, SWEEP, 0).unwrap();
        assert_eq!(read.rows, [(0x20, FunctionResult::Pending), (0x30, FunctionResult::Partial)]);
        assert_eq!(read.next_offset, Some(2));
        let wrong = json!({"binary_id": BINARY, "sweep_id": SWEEP, "offset": 0, "next_offset": null, "entries": [
            {"candidate": {"address": "0x20"}, "result": {"address": "0x40", "status": "complete"}}]});
        assert!(ResultPage::parse(&wrong, BINARY, SWEEP, 0).is_err());
        let stuck = json!({"binary_id": BINARY, "sweep_id": SWEEP, "offset": 0, "next_offset": 0, "entries": []});
        assert!(ResultPage::parse(&stuck, BINARY, SWEEP, 0).is_err());
    }
}
