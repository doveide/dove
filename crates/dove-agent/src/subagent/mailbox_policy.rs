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
    if trimmed.is_empty() || trimmed.len() > 64 {
        return false;
    }
    // Never suppress messages that mention code identifiers, paths, or structured intent tags.
    if trimmed.contains('/') || trimmed.contains("::") || trimmed.contains('`') || trimmed.contains('{') {
        return false;
    }
    let norm = normalize_ack(trimmed);
    LOW_SIGNAL_ACKS.contains(&norm.as_str())
}

/// Whether strict Zero-Ack enforcement is active on the Flock bus.
pub fn zero_ack_enabled() -> bool {
    matches!(std::env::var("DOVE_EXP_MAILBOX").ok().as_deref(), Some("strict" | "1" | "on"))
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
            self.contracts.insert(rec.topic.clone(), rec);
        } else {
            self.events.push(rec);
        }
        Ok(self.next_seq)
    }

    pub fn active_contract(&self, topic: &str) -> Option<&MailRecord> {
        self.contracts.get(topic)
    }

    /// Render a bounded delta digest (strictly `<= MAX_DIGEST_CHARS`).
    pub fn render_digest(&self, since_seq: u64) -> String {
        let mut out = String::from("[A2A MAILBOX DELTA]\n");
        let mut items: Vec<&MailRecord> = self.contracts.values().chain(self.events.iter()).filter(|r| r.seq > since_seq).collect();
        items.sort_by_key(|r| r.seq);
        for rec in items {
            let line = format!("#{} [{}] {} ({}): {}\n", rec.seq, rec.intent.label(), rec.from, rec.topic, rec.body);
            if out.len() + line.len() > MAX_DIGEST_CHARS {
                break;
            }
            out.push_str(&line);
        }
        out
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
}
