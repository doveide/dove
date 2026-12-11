//! Saved chats as a backtest replays them: each agent's turns (the user's
//! words, then the steps the agent took), read from `dove.db` (sessions and
//! the Flock workers' kept transcripts) without calling any model.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use dove_llm::{Content, Json, Message, StopReason};

use crate::session::{Entry, EntryBody, SessionStore};

/// How much history a backtest reads.
#[derive(Clone, Debug, PartialEq)]
pub struct Scope {
    /// Only the chats of this project (`None`: every project).
    pub cwd: Option<PathBuf>,
    /// At most this many chats, newest first.
    pub sessions: usize,
    /// Only chats active in the last this many days.
    pub days: Option<u32>,
    /// A chat left out (a suggestion's own, whose step it was drafted from).
    pub skip: Option<String>,
}

impl Default for Scope {
    fn default() -> Self {
        Self { cwd: None, sessions: 30, days: None, skip: None }
    }
}

/// One agent's conversation in a saved chat.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    pub session: Arc<str>,
    pub title: Option<String>,
    pub cwd: PathBuf,
    /// The Flock worker (`None`: the chat's own agent).
    pub agent: Option<String>,
    /// What a guard's `roles` globs read: `main`, or the worker's name,
    /// `sub`, its definition and role.
    pub roles: Vec<String>,
    pub turns: Vec<Turn>,
}

/// The user's message and the steps that answered it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Turn {
    pub user: String,
    pub steps: Vec<Step>,
}

/// One response of the agent, with what its calls returned.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step {
    /// Its entry in the session.
    pub entry: Arc<str>,
    /// Unix ms.
    pub at: i64,
    /// `provider/id`.
    pub model: String,
    pub blocks: Vec<Block>,
    /// What it cost, and its output's part.
    pub cost_usd: f64,
    pub output_cost_usd: f64,
    /// Every token it read and wrote, and the output alone.
    pub tokens: u64,
    pub output: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Text(String),
    Thinking(String),
    Call(Call),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub args: Json,
    /// What it returned (`None`: no result was kept).
    pub result: Option<CallResult>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CallResult {
    pub is_error: bool,
    pub output: String,
}

impl Step {
    pub fn calls(&self) -> impl Iterator<Item = &Call> {
        self.blocks.iter().filter_map(|block| match block {
            Block::Call(call) => Some(call),
            _ => None,
        })
    }

    /// Its prose, joined.
    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What one more output token of this step's model costs.
    pub fn output_price(&self) -> f64 {
        if self.output > 0 && self.output_cost_usd > 0.0 {
            self.output_cost_usd / self.output as f64
        } else if self.tokens > 0 {
            self.cost_usd / self.tokens as f64
        } else {
            0.0
        }
    }
}

impl Transcript {
    pub fn steps(&self) -> usize {
        self.turns.iter().map(|turn| turn.steps.len()).sum()
    }
}

fn text_of(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A branch's entries as turns: each user message opens one; assistant
/// messages are its steps; tool results land on their calls. Guard
/// corrections and other entries aren't the agent's: skipped.
pub fn turns_of(entries: &[Entry]) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    for entry in entries {
        let EntryBody::Message { message } = &entry.body else { continue };
        match message {
            Message::User(user) => {
                // The project digest opening a first message isn't the user's.
                let own: Vec<Content> = user
                    .content
                    .iter()
                    .filter(|block| {
                        !matches!(block, Content::Text { text, .. } if crate::prompt::digest::is_digest(text) || crate::memory::is_memory(text))
                    })
                    .cloned()
                    .collect();
                turns.push(Turn { user: text_of(&own), steps: Vec::new() });
            }
            Message::Assistant(assistant) => {
                let blocks: Vec<Block> = assistant
                    .content
                    .iter()
                    .filter_map(|content| match content {
                        Content::Text { text, .. } if !text.trim().is_empty() => Some(Block::Text(text.clone())),
                        Content::Thinking { thinking, .. } if !thinking.trim().is_empty() => Some(Block::Thinking(thinking.clone())),
                        Content::ToolCall { id, name, arguments, .. } => {
                            Some(Block::Call(Call { id: id.clone(), name: name.clone(), args: arguments.clone(), result: None }))
                        }
                        _ => None,
                    })
                    .collect();
                if blocks.is_empty() && matches!(assistant.stop_reason, StopReason::Error | StopReason::Aborted) {
                    continue;
                }
                if turns.is_empty() {
                    turns.push(Turn::default());
                }
                let usage = &assistant.usage;
                let model = if assistant.provider.is_empty() {
                    assistant.model.to_string()
                } else {
                    format!("{}/{}", assistant.provider, assistant.model)
                };
                turns.last_mut().expect("pushed").steps.push(Step {
                    entry: entry.id.clone(),
                    at: if assistant.timestamp > 0 { assistant.timestamp } else { entry.created_at },
                    model,
                    blocks,
                    cost_usd: usage.cost.total,
                    output_cost_usd: usage.cost.output,
                    tokens: usage.input + usage.output + usage.cache_read + usage.cache_write,
                    output: usage.output,
                });
            }
            Message::ToolResult(result) => {
                let call = turns.iter_mut().rev().flat_map(|turn| turn.steps.iter_mut().rev()).take(4).find_map(|step| {
                    step.blocks.iter_mut().find_map(|block| match block {
                        Block::Call(call) if call.id == result.tool_call_id => Some(call),
                        _ => None,
                    })
                });
                if let Some(call) = call {
                    call.result = Some(CallResult { is_error: result.is_error, output: text_of(&result.content) });
                }
            }
        }
    }
    turns
}

/// The chats `scope` names, each as its agent's transcript and its Flock
/// workers'. Stops early (returning what it read) once `cancel` is set.
pub fn load(store: &SessionStore, scope: &Scope, cancel: &AtomicBool) -> anyhow::Result<(Vec<Transcript>, usize)> {
    let since = scope.days.map(|days| crate::agent_loop::now_ms() - i64::from(days) * 86_400_000);
    let sessions = store.recent_sessions(scope.cwd.as_deref(), since, scope.sessions + usize::from(scope.skip.is_some()))?;
    let mut transcripts = Vec::new();
    let mut chats = 0;
    for info in sessions {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if scope.skip.as_deref() == Some(&*info.id) {
            continue;
        }
        if chats == scope.sessions {
            break;
        }
        chats += 1;
        let base = Transcript {
            session: info.id.clone(),
            title: info.title.clone(),
            cwd: info.cwd.clone(),
            agent: None,
            roles: vec!["main".into()],
            turns: Vec::new(),
        };
        let branch = store.branch(&info.id)?;
        transcripts.push(Transcript { turns: turns_of(&branch), ..base.clone() });
        for worker in store.worker_transcripts(&info.id)? {
            let mut roles = vec![worker.name.to_lowercase(), "sub".to_owned()];
            roles.extend(worker.agent.iter().chain(&worker.role).map(|role| role.to_lowercase()));
            transcripts.push(Transcript { agent: Some(worker.name), roles, turns: turns_of(&worker.entries), ..base.clone() });
        }
    }
    Ok((transcripts, chats))
}
