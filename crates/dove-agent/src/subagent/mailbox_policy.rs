//! Bounded A2A Mailbox Hygiene & Zero-Ack Law (harvested from AgentSQL).
//!
//! Enforces deterministic anti-bloat laws on peer-to-peer agent communication:
//! 1. **Zero-Ack Law:** blocks low-signal acknowledgement chatter (`"ok"`,
//!    `"got it"`, `"lgtm"`, `"thanks"`, `"sounds good"`, …) before it burns
//!    a wake-up turn or pollutes peer briefings.
//! 2. **Typed Intents:** classifies peer messages into `Contract`, `Query`,
//!    `Answer`, or `Blocker`.
//! 3. **Monotone Contract Supersession & Bounded Pull Digest:** latest contract
//!    for a topic uniquely supersedes older contracts, and rendered digests stay
//!    strictly within `MAX_DIGEST_CHARS` (~400 tokens) to preserve KV-cache
//!    stability.

use std::collections::BTreeMap;

/// Hard character budget for a peer mailbox delta digest (~400 tokens).
pub const MAX_DIGEST_CHARS: usize = 1_600;
/// Hard character cap per individual peer payload.
pub const MAX_PAYLOAD_CHARS: usize = 400;

/// Low-signal acknowledgement phrases blocked by the Zero-Ack Law.
const LOW_SIGNAL_ACKS: &[&str] = &[
    "ack",
    "acknowledged",
    "all good",
    "cool",
    "copy",
    "copy that",
    "got it",
    "gotcha",
    "great",
    "lgtm",
    "looks good",
    "looks good to me",
    "makes sense",
    "nice",
    "no problem",
    "noted",
    "np",
    "ok",
    "okay",
    "roger",
    "roger that",
    "sounds good",
    "sure",
    "thank you",
    "thanks",
    "thanks a lot",
    "thx",
    "ty",
    "understood",
    "will do",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MailIntent {
    /// Finalized interface / API / schema guarantee for a topic.
    Contract,
    /// Technical question requiring an answer.
    Query,
    /// Technical answer to a query.
    Answer,
    /// Blocking issue / dependency failure.
    Blocker,
}

impl MailIntent {
    pub fn label(self) -> &'static str {
        match self {
            Self::Contract => "CONTRACT",
            Self::Query => "QUERY",
            Self::Answer => "ANSWER",
            Self::Blocker => "BLOCKER",
        }
    }
}

/// Normalize a short message for Zero-Ack Law checking (lowercase, strip
/// punctuation and collapse whitespace).
fn normalize_ack(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut prev_space = true;
    for ch in body.chars() {
        if ch.is_alphanumeric() {
            for low in ch.to_lowercase() {
                out.push(low);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim_end().to_owned()
}

/// Returns `true` iff `body` is a pure low-signal acknowledgement that carries
/// zero technical state and should be suppressed by the Zero-Ack Law.
pub fn is_low_signal_ack(body: &str) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.len() > 72 {
        return false;
    }
    // Never suppress messages that mention code identifiers, paths, or structured intent tags.
    if trimmed.contains('/') || trimmed.contains("::") || trimmed.contains('`') || trimmed.contains('{') || trimmed.contains(':') {
        return false;
    }
    let norm = normalize_ack(trimmed);
    if LOW_SIGNAL_ACKS.contains(&norm.as_str()) {
        return true;
    }
    // Also catch short 2-4 word combinations of pure filler words (`ok will do`, `got it thanks`).
    let words: Vec<&str> = norm.split_whitespace().collect();
    if (2..=4).contains(&words.len()) {
        const FILLER: &[&str] = &[
            "ack",
            "acknowledged",
            "ok",
            "okay",
            "got",
            "it",
            "thanks",
            "thank",
            "you",
            "thx",
            "ty",
            "will",
            "do",
            "noted",
            "copy",
            "that",
            "roger",
            "sounds",
            "good",
            "great",
            "sure",
            "understood",
            "lgtm",
            "nice",
            "cool",
            "all",
            "np",
        ];
        if words.iter().all(|w| FILLER.contains(w)) {
            return true;
        }
    }
    false
}

/// Extract optional structured intent & topic from a peer message body
/// (e.g. `[CONTRACT:physics_api] ...`, `CONTRACT physics_api: ...`, `[BLOCKER:cargo] ...`).
pub fn parse_structured_intent(body: &str) -> Option<(MailIntent, String)> {
    let trimmed = body.trim();
    let (head, _rest) = trimmed.split_once('\n').unwrap_or((trimmed, ""));
    if let Some(inner) = head.strip_prefix('[')
        && let Some((tag, _)) = inner.split_once(']')
    {
        let (kind_raw, topic_raw) = tag.split_once(':').unwrap_or((tag, "general"));
        let intent = match kind_raw.trim().to_ascii_uppercase().as_str() {
            "CONTRACT" => MailIntent::Contract,
            "BLOCKER" => MailIntent::Blocker,
            "QUERY" | "QUESTION" => MailIntent::Query,
            "ANSWER" => MailIntent::Answer,
            _ => return None,
        };
        let topic = topic_raw.trim();
        return Some((intent, if topic.is_empty() { "general".into() } else { topic.to_owned() }));
    }
    for (prefix, intent) in [
        ("CONTRACT ", MailIntent::Contract),
        ("BLOCKER ", MailIntent::Blocker),
        ("BLOCKER:", MailIntent::Blocker),
        ("QUERY ", MailIntent::Query),
        ("ANSWER ", MailIntent::Answer),
    ] {
        if let Some(rest) = head.strip_prefix(prefix) {
            let topic = rest.split([':', '-', '—']).next().map(str::trim).filter(|t| !t.is_empty() && t.len() <= 48).unwrap_or("general");
            return Some((intent, topic.to_owned()));
        }
    }
    None
}

/// Whether strict Zero-Ack + ContractLedger enforcement is active on the Flock bus
/// (`DOVE_EXP_MAILBOX=strict` or `DOVE_EXP_ZERO_ACK=1`).
pub fn zero_ack_enabled() -> bool {
    let check = |key: &str| matches!(std::env::var(key).ok().as_deref().map(str::trim), Some("strict" | "1" | "on" | "true"));
    check("DOVE_EXP_MAILBOX") || check("DOVE_EXP_ZERO_ACK")
}

/// One typed peer message stored in the bounded contract ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailRecord {
    pub seq: u64,
    pub from: String,
    pub intent: MailIntent,
    pub topic: String,
    pub body: String,
}

/// Monotone contract-superseding ledger producing KV-prefix-safe pull digests.
#[derive(Clone, Debug, Default)]
pub struct ContractLedger {
    next_seq: u64,
    contracts: BTreeMap<String, MailRecord>,
    events: Vec<MailRecord>,
}

impl ContractLedger {
    pub fn post(&mut self, from: impl Into<String>, intent: MailIntent, topic: impl Into<String>, body: &str) -> Result<u64, String> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err("Empty message rejected.".into());
        }
        if is_low_signal_ack(trimmed) {
            return Err(
                "Zero-Ack Law: low-signal acknowledgement suppressed; send only CONTRACT, QUERY, ANSWER, or BLOCKER updates.".into()
            );
        }
        let clipped: String = if trimmed.chars().count() > MAX_PAYLOAD_CHARS {
            format!("{}…", trimmed.chars().take(MAX_PAYLOAD_CHARS - 1).collect::<String>())
        } else {
            trimmed.to_owned()
        };
        self.next_seq += 1;
        let rec = MailRecord { seq: self.next_seq, from: from.into(), intent, topic: topic.into(), body: clipped };
        if intent == MailIntent::Contract {
            // Monotone supersession: latest contract for `topic` replaces older versions.
            self.contracts.insert(rec.topic.to_lowercase(), rec);
        } else {
            self.events.push(rec);
        }
        Ok(self.next_seq)
    }

    pub fn active_contract(&self, topic: &str) -> Option<&MailRecord> {
        self.contracts.get(&topic.to_lowercase())
    }

    pub fn latest_seq(&self) -> u64 {
        self.next_seq
    }

    /// Clear active contracts and events while keeping `next_seq` monotonic so
    /// seats kept across runs (such as the session root) never miss entries
    /// posted after the reset.
    pub fn clear(&mut self) {
        self.contracts.clear();
        self.events.clear();
    }

    /// The team's brief for `reader`: the contracts after `since_seq` that
    /// others wrote (those it `hears`), a line each (`<= MAX_DIGEST_CHARS`
    /// in all), and the `seq` it has read to with them. What didn't fit
    /// comes after that.
    pub fn brief_since(&self, since_seq: u64, reader: &str, hears: impl Fn(&str) -> bool) -> (String, u64) {
        let mut facts: Vec<&MailRecord> = self.contracts.values().filter(|rec| rec.seq > since_seq).collect();
        facts.sort_by_key(|rec| rec.seq);
        let (mut out, mut read) = (String::new(), since_seq);
        for rec in facts {
            if !rec.from.eq_ignore_ascii_case(reader) && hears(&rec.from) {
                let line = format!("- {} (@{})\n", fact(rec), rec.from);
                if out.len() + line.len() > MAX_DIGEST_CHARS && !out.is_empty() {
                    break;
                }
                out.push_str(&line);
            }
            read = rec.seq;
        }
        (out, read)
    }

    /// Render a bounded delta digest (strictly `<= MAX_DIGEST_CHARS`).
    pub fn render_digest(&self, since_seq: u64) -> String {
        self.render_digest_with_seq(since_seq).0
    }

    /// Render a bounded delta digest (strictly `<= MAX_DIGEST_CHARS`) alongside the
    /// highest record `seq` actually included so callers never advance past truncated items.
    pub fn render_digest_with_seq(&self, since_seq: u64) -> (String, u64) {
        self.render_digest_for(since_seq, "", |_| true)
    }

    /// Render a bounded delta digest (strictly `<= MAX_DIGEST_CHARS`) for `reader`,
    /// including only records written by others that `hears` allows (matching
    /// [`Self::brief_since`]). Returns the digest and the highest scanned `seq`
    /// so callers advance past skipped entries without advancing past truncated
    /// allowed entries.
    pub fn render_digest_for(&self, since_seq: u64, reader: &str, hears: impl Fn(&str) -> bool) -> (String, u64) {
        let mut out = String::from("[A2A MAILBOX DELTA]\n");
        let mut items: Vec<&MailRecord> = self.contracts.values().chain(self.events.iter()).filter(|r| r.seq > since_seq).collect();
        items.sort_by_key(|r| r.seq);
        let mut max_included = since_seq;
        for rec in items {
            if !rec.from.eq_ignore_ascii_case(reader) && hears(&rec.from) {
                let line = format!("#{} [{}] {} ({}): {}\n", rec.seq, rec.intent.label(), rec.from, rec.topic, rec.body);
                if out.len() + line.len() > MAX_DIGEST_CHARS {
                    break;
                }
                out.push_str(&line);
            }
            max_included = rec.seq;
        }
        (out, max_included)
    }
}

/// `topic: what is settled`, on one line.
fn fact(rec: &MailRecord) -> String {
    let text = match rec.body.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((_, said)) => format!("{}: {said}", rec.topic),
        None => rec.body.strip_prefix("CONTRACT ").unwrap_or(&rec.body).to_owned(),
    };
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The topic of an entry for the team's brief: the one it names
/// (`[CONTRACT:api] …`, `api: …`), else its opening, so that an entry
/// without one replaces only itself.
pub fn brief_topic(body: &str) -> String {
    const TOPIC_CHARS: usize = 48;
    if let Some((_, topic)) = parse_structured_intent(body) {
        return topic;
    }
    let head = body.trim().lines().next().unwrap_or_default();
    match head.split_once(": ") {
        Some((topic, _)) if !topic.trim().is_empty() && topic.chars().count() <= TOPIC_CHARS => topic.trim().to_owned(),
        _ => head.chars().take(TOPIC_CHARS).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn zero_ack_law_blocks_chatter_and_allows_technical_updates() {
        for chatter in ["ok", "OK!", "Got it.", "Thanks!!", "  lgtm  ", "sounds good!", "Roger that."] {
            assert!(is_low_signal_ack(chatter), "should block `{chatter}`");
        }
        for real in [
            "CONTRACT include/cpu.hpp: trigger_irq(uint16_t) returns bool",
            "ok -> fixed `Registry::language_for_path` in crates/dove-lsp/src/registry.rs",
            "BLOCKER: cmake failed on missing dma.cpp",
            "Question: should `len(arr)` return i64?",
        ] {
            assert!(!is_low_signal_ack(real), "must NOT block `{real}`");
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(250))]
        /// Algebraic proof of Monotone Contract Supersession & Strict Digest Bound:
        /// For any sequence of contract updates across arbitrary topics, the latest
        /// contract uniquely dominates older ones and the rendered digest NEVER
        /// exceeds `MAX_DIGEST_CHARS`.
        #[test]
        fn proptest_monotone_contract_supersession_and_digest_bound(
            updates in prop::collection::vec(
                (prop::sample::select(vec!["api", "bus", "cpu", "dma", "ir"]), "[a-zA-Z0-9_:=() ]{15,500}"),
                1..=40,
            )
        ) {
            let mut ledger = ContractLedger::default();
            let mut last_seq_by_topic: BTreeMap<String, u64> = BTreeMap::new();
            for (topic, body) in updates {
                let seq = ledger.post("worker-1", MailIntent::Contract, topic.to_owned(), &body).unwrap();
                last_seq_by_topic.insert(topic.to_owned(), seq);
            }
            for (topic, expected_seq) in &last_seq_by_topic {
                let active = ledger.active_contract(topic).expect("topic must exist");
                prop_assert_eq!(active.seq, *expected_seq);
                prop_assert!(active.body.chars().count() <= MAX_PAYLOAD_CHARS);
            }
            let digest = ledger.render_digest(0);
            prop_assert!(digest.len() <= MAX_DIGEST_CHARS);
        }
    }

    #[test]
    fn the_brief_has_each_topics_latest_fact_and_goes_on_where_it_stopped() {
        let mut ledger = ContractLedger::default();
        let mut record = |from: &str, body: &str| ledger.post(from, MailIntent::Contract, brief_topic(body), body).unwrap();
        record("Flock", "API: v1");
        record("Flock", "api: v2");
        record("Worker1", "[CONTRACT:port] 8080\nfor tests too");
        record("Worker1", "Never edit generated files");
        let all = "- api: v2 (@Flock)\n- port: 8080 for tests too (@Worker1)\n- Never edit generated files (@Worker1)\n";
        assert_eq!(ledger.brief_since(0, "Worker2", |_| true), (all.to_owned(), 4));
        assert_eq!(ledger.brief_since(0, "worker1", |_| true), ("- api: v2 (@Flock)\n".to_owned(), 4), "not what it wrote itself");
        assert_eq!(ledger.brief_since(4, "Worker2", |_| true), (String::new(), 4));
        // More than fits comes in parts, none left out.
        for n in 0..12 {
            ledger.post("Flock", MailIntent::Contract, format!("t{n:02}"), &format!("t{n:02}: {}", "x".repeat(300))).unwrap();
        }
        let (mut read, mut seen) = (4, String::new());
        while read < ledger.latest_seq() {
            let (part, to) = ledger.brief_since(read, "Worker2", |_| true);
            assert!(part.len() <= MAX_DIGEST_CHARS && to > read);
            (read, seen) = (to, seen + &part);
        }
        assert_eq!(seen.lines().count(), 12);
    }

    #[test]
    fn render_digest_for_filters_self_and_unheard_speakers_and_advances_seq_safely() {
        let mut ledger = ContractLedger::default();
        let s1 = ledger.post("TaintedA", MailIntent::Contract, "secret", "API contract: SECRET_BRIEF_LEAK_9911").unwrap();
        let s2 = ledger.post("IsolatedB", MailIntent::Contract, "own", "own: self fact").unwrap();
        let s3 = ledger.post("Flock", MailIntent::Contract, "tests", "tests: use scratch dir").unwrap();
        let s4 = ledger.post("TaintedA", MailIntent::Blocker, "ci", "BLOCKER: SECRET_BLOCKER_9911").unwrap();
        assert_eq!((s1, s2, s3, s4), (1, 2, 3, 4));

        // IsolatedB hears only Flock: sees seq 3, never TaintedA or itself, advances past seq 4.
        let (digest, seq) = ledger.render_digest_for(0, "IsolatedB", |from| from == "Flock");
        assert_eq!(seq, 4);
        assert!(digest.contains("tests: use scratch dir"), "{digest}");
        assert!(
            !digest.contains("SECRET_BRIEF_LEAK_9911") && !digest.contains("SECRET_BLOCKER_9911") && !digest.contains("own: self fact"),
            "{digest}"
        );

        // When only forbidden/self entries are newer, digest has header only and seq still advances.
        let s5 = ledger.post("TaintedA", MailIntent::Contract, "more", "more: SECRET_2").unwrap();
        let (digest, seq) = ledger.render_digest_for(4, "IsolatedB", |from| from == "Flock");
        assert_eq!(seq, s5);
        assert_eq!(digest.lines().count(), 1, "no visible entries: {digest}");

        // Overflow stops before truncated allowed entries while advancing past earlier skipped ones.
        for n in 0..10 {
            ledger.post("TaintedA", MailIntent::Contract, format!("bad_{n}"), &format!("bad_{n}: {}", "z".repeat(250))).unwrap();
            ledger.post("Flock", MailIntent::Contract, format!("ok_{n}"), &format!("ok_{n}: {}", "a".repeat(250))).unwrap();
        }
        let (mut cursor, mut visible_lines) = (s5, 0usize);
        while cursor < ledger.latest_seq() {
            let (part, next) = ledger.render_digest_for(cursor, "IsolatedB", |from| from == "Flock");
            assert!(part.len() <= MAX_DIGEST_CHARS && next > cursor, "cursor={cursor}, next={next}");
            assert!(!part.contains("TaintedA"), "{part}");
            visible_lines += part.lines().count().saturating_sub(1);
            cursor = next;
        }
        assert_eq!(visible_lines, 10, "every allowed entry delivered across chunks");
    }

    #[test]
    fn stress_test_2_to_60_teams_contract_ledger_and_zero_ack() {
        for teams in [2usize, 4, 8, 16, 32, 60] {
            let agents = teams * 4;
            let mut ledger = ContractLedger::default();
            let started = std::time::Instant::now();
            let mut suppressed = 0usize;
            let mut accepted = 0usize;
            let mut raw_bytes = 0usize;
            let chatter_pool = ["ok", "Got it!", "Thanks!", "LGTM", "Sounds good.", "Roger that", "ack"];
            for t in 0..teams {
                // Each 4-person squad emits 4 contract revisions on 2 shared topics,
                // 1 blocker, and 6 low-signal acks (realistic swarm chatter).
                for rev in 0..2 {
                    let body = format!("CONTRACT team_{t}_api: pub struct Squad{t}State {{ tick: u64, rev: {rev}, score: i64 }}");
                    raw_bytes += body.len();
                    ledger
                        .post(format!("team_{t}_builder_a"), MailIntent::Contract, format!("team_{t}_api"), &body)
                        .expect("contract accepted");
                    accepted += 1;
                }
                for rev in 0..2 {
                    let body = format!("CONTRACT team_{t}_ui: fn render_squad_{t}_hud(score: i64, rev: {rev}) -> bool");
                    raw_bytes += body.len();
                    ledger
                        .post(format!("team_{t}_builder_b"), MailIntent::Contract, format!("team_{t}_ui"), &body)
                        .expect("contract accepted");
                    accepted += 1;
                }
                let blocker = format!("BLOCKER team_{t}: waiting on cargo check after rev 1");
                raw_bytes += blocker.len();
                ledger
                    .post(format!("team_{t}_integrator"), MailIntent::Blocker, format!("team_{t}_build"), &blocker)
                    .expect("blocker accepted");
                accepted += 1;
                for c in 0..6 {
                    let msg = chatter_pool[(t + c) % chatter_pool.len()];
                    raw_bytes += msg.len();
                    let res = ledger.post(format!("team_{t}_worker"), MailIntent::Query, "chat", msg);
                    assert!(res.is_err(), "low-signal ack `{msg}` must be suppressed");
                    suppressed += 1;
                }
            }
            let (digest, included_seq) = ledger.render_digest_with_seq(0);
            let elapsed_us = started.elapsed().as_micros();
            assert!(digest.len() <= MAX_DIGEST_CHARS, "teams={teams}: digest exceeded cap: {}", digest.len());
            if teams == 60 {
                assert!(included_seq < ledger.latest_seq(), "truncated 60-team digest must only advance to the last included record");
                let (next_digest, next_seq) = ledger.render_digest_with_seq(included_seq);
                assert!(next_seq > included_seq && next_digest.lines().count() > 1);
            }
            assert_eq!(suppressed, teams * 6);
            assert_eq!(ledger.contracts.len(), teams * 2, "monotone supersession must collapse 2 revisions -> 1 active");
            println!(
                "MAILBOX_SCALE teams={teams:2} agents={agents:3} total_msgs={:4} accepted={accepted:4} zero_ack_suppressed={suppressed:4} raw_bytes={raw_bytes:6} digest_bytes={:4} active_contracts={:3} elapsed_us={elapsed_us}",
                accepted + suppressed,
                digest.len(),
                ledger.contracts.len()
            );
        }
    }

    #[test]
    fn clear_drops_prior_entries_while_keeping_sequence_monotonic() {
        let mut ledger = ContractLedger::default();
        let s1 = ledger.post("Analyst1", MailIntent::Contract, "api", "api: run1").unwrap();
        let s2 = ledger.post("Analyst1", MailIntent::Blocker, "ci", "BLOCKER: run1").unwrap();
        assert_eq!((s1, s2), (1, 2));

        ledger.clear();
        assert_eq!(ledger.latest_seq(), 2, "sequence must stay monotonic across clear");
        assert_eq!(ledger.brief_since(0, "Worker", |_| true), (String::new(), 0));
        assert_eq!(ledger.render_digest_for(0, "Worker", |_| true).0.lines().count(), 1);

        let s3 = ledger.post("Analyst2", MailIntent::Contract, "api", "api: run2").unwrap();
        assert_eq!(s3, 3);
        let (brief_for_old_cursor, seq) = ledger.brief_since(s2, "Lead", |_| true);
        assert_eq!(seq, 3);
        assert!(brief_for_old_cursor.contains("api: run2") && !brief_for_old_cursor.contains("run1"), "{brief_for_old_cursor}");
    }
}
