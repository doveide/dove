//! One request at a time loads a prompt prefix that nobody has cached yet.
//!
//! Agents started together send the same tools and the same stable system
//! blocks. A provider's prompt cache serves a prefix only once the first
//! response to it has begun, so requests sent at the same moment each pay
//! to write it: a batch of 15 workers wrote one 20k-token prompt 15 times.
//! The gate lets the first request through and holds the others until its
//! response starts (or it fails, or [`MAX_WAIT`] passes); they then read
//! the prefix instead of writing it.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use dove_llm::{AbortSignal, Context, Model};

/// How long a prefix is taken to stay cached after its last use (Anthropic
/// keeps it five minutes).
const WARM_FOR: Duration = Duration::from_secs(240);
/// The longest a request waits for another one's response to start.
const MAX_WAIT: Duration = Duration::from_secs(20);
/// How often a waiting request looks at its abort signal.
const POLL: Duration = Duration::from_millis(50);

/// The prefixes the session's agents have sent, by [`head_key`].
#[derive(Default)]
pub(crate) struct WarmGate {
    heads: Mutex<HashMap<u64, Head>>,
    changed: Condvar,
}

#[derive(Clone, Copy)]
enum Head {
    /// A request is on its way and no response has begun; since when.
    Loading(Instant),
    /// Cached; when it was last used.
    Warm(Instant),
}

/// One request's passage through the gate. Dropping it before
/// [`Pass::started`] (the request failed or was aborted) lets the next
/// waiting request load the prefix.
pub(crate) struct Pass {
    gate: Arc<WarmGate>,
    key: u64,
    loading: bool,
    started: bool,
}

/// What a request has in common with others of its kind: the model, the
/// tools and the stable system blocks, in the order the cache sees them.
pub(crate) fn head_key(model: &Model, context: &Context) -> u64 {
    let mut hasher = DefaultHasher::new();
    (&model.provider, &model.id, &model.base_url).hash(&mut hasher);
    for tool in &context.tools {
        (&tool.name, &tool.description, tool.parameters.to_string(), tool.strict).hash(&mut hasher);
    }
    context.system[..Context::stable_system_len(&context.system)].hash(&mut hasher);
    hasher.finish()
}

impl WarmGate {
    /// Returns when the request for `key` should be sent: at once when the
    /// prefix is cached or nobody is loading it (this request then does),
    /// else when the loading request's response has begun.
    pub fn enter(self: &Arc<Self>, key: u64, abort: &AbortSignal) -> Pass {
        let deadline = Instant::now() + MAX_WAIT;
        let mut heads = self.lock();
        let loading = loop {
            let now = Instant::now();
            match heads.get(&key) {
                Some(Head::Warm(used)) if now.duration_since(*used) < WARM_FOR => break false,
                Some(Head::Loading(since)) if now.duration_since(*since) < MAX_WAIT => {
                    if now >= deadline || abort.is_aborted() {
                        break false;
                    }
                    heads = self.changed.wait_timeout(heads, POLL).unwrap_or_else(PoisonError::into_inner).0;
                },
                // Never sent, expired, or its loader is stuck.
                _ => {
                    heads.insert(key, Head::Loading(now));
                    break true;
                },
            }
        };
        Pass { gate: self.clone(), key, loading, started: false }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u64, Head>> {
        self.heads.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Pass {
    /// The response began: the prefix is cached from now on.
    pub fn started(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        self.gate.lock().insert(self.key, Head::Warm(Instant::now()));
        self.gate.changed.notify_all();
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        if !self.loading || self.started {
            return;
        }
        let mut heads = self.gate.lock();
        if matches!(heads.get(&self.key), Some(Head::Loading(_))) {
            heads.remove(&self.key);
        }
        drop(heads);
        self.gate.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::{sync::mpsc, thread};

    use super::*;

    /// `enter` on another thread; the receiver gets the pass once it returns.
    fn enter_later(gate: &Arc<WarmGate>, key: u64, abort: &AbortSignal) -> mpsc::Receiver<Pass> {
        let (tx, rx) = mpsc::channel();
        let (gate, abort) = (gate.clone(), abort.clone());
        thread::spawn(move || {
            let _ = tx.send(gate.enter(key, &abort));
        });
        rx
    }

    const SOON: Duration = Duration::from_millis(250);
    const LATE: Duration = Duration::from_secs(5);

    #[test]
    fn the_second_request_waits_for_the_first_response_to_begin() {
        let gate = Arc::new(WarmGate::default());
        let abort = AbortSignal::default();
        let mut first = gate.enter(1, &abort);
        assert!(first.loading);

        let second = enter_later(&gate, 1, &abort);
        let other = enter_later(&gate, 2, &abort);
        assert!(other.recv_timeout(LATE).unwrap().loading, "another prefix is not held up");
        assert!(second.recv_timeout(SOON).is_err(), "held while the first is on its way");

        first.started();
        assert!(!second.recv_timeout(LATE).unwrap().loading);
        assert!(!gate.enter(1, &abort).loading, "cached now: later requests go straight through");
    }

    #[test]
    fn a_failed_load_passes_the_turn_to_one_waiting_request() {
        let gate = Arc::new(WarmGate::default());
        let abort = AbortSignal::default();
        let first = gate.enter(1, &abort);
        let (second, third) = (enter_later(&gate, 1, &abort), enter_later(&gate, 1, &abort));
        assert!(second.recv_timeout(SOON).is_err() && third.recv_timeout(SOON).is_err());

        drop(first);
        // Exactly one of the two takes over; the other keeps waiting for it.
        let (mut taken, waiting) = match second.recv_timeout(LATE) {
            Ok(pass) => (pass, third),
            Err(_) => (third.recv_timeout(LATE).unwrap(), second),
        };
        assert!(taken.loading);
        assert!(waiting.recv_timeout(SOON).is_err());
        taken.started();
        assert!(!waiting.recv_timeout(LATE).unwrap().loading);
    }

    #[test]
    fn an_aborted_request_stops_waiting() {
        let gate = Arc::new(WarmGate::default());
        let _first = gate.enter(1, &AbortSignal::default());
        let abort = AbortSignal::default();
        let second = enter_later(&gate, 1, &abort);
        assert!(second.recv_timeout(SOON).is_err());
        abort.abort();
        assert!(!second.recv_timeout(LATE).unwrap().loading);
    }

    #[test]
    fn the_key_covers_tools_and_stable_blocks_only() {
        let model = Model {
            provider: "fake".into(),
            id: "m1".into(),
            name: "Fake One".into(),
            api: dove_llm::Api::AnthropicMessages,
            base_url: "http://fake.invalid".into(),
            context_window: 100_000,
            max_tokens: 4096,
            images: false,
            thinking: None,
            pricing: dove_llm::Pricing { input: 3.0, output: 15.0, cache_read: 0.3, cache_write: 3.75 },
            compat: dove_llm::Compat::default(),
            headers: Vec::new(),
        };
        let context = |system: &[&str], tool: &str| Context {
            system: system.iter().map(|block| (*block).to_owned()).collect(),
            messages: Vec::new(),
            tools: vec![dove_llm::ToolSpec {
                name: tool.into(),
                description: String::new(),
                parameters: serde_json::json!({}),
                strict: false,
            }],
        };
        let roman = head_key(&model, &context(&["static", "<project>", "<agent>\n@Roman"], "read"));
        assert_eq!(roman, head_key(&model, &context(&["static", "<project>", "<agent>\n@Luhn"], "read")));
        assert_ne!(roman, head_key(&model, &context(&["static", "<project> other", "<agent>\n@Roman"], "read")));
        assert_ne!(roman, head_key(&model, &context(&["static", "<project>", "<agent>\n@Roman"], "edit")));
    }
}
