//! Approvals (§2.5): tiers, modes, per-tool policies, session grants and
//! the bash critical-pattern override (a tool reports it through
//! [`ToolTier::override_reason`]). Slice 5.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

use dove_agent_model::{Approval, ApprovalKind, ApprovalOption, ItemId};
use serde_json::Value;

use crate::{
    permissions::{self, Rules},
    tools::ToolTier,
};

/// Option ids of an approval dialog.
pub const ALLOW_ONCE: &str = "allow";
pub const ALLOW_ALWAYS: &str = "allow-always";
pub const REJECT_ONCE: &str = "deny";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalMode {
    /// Prompt for write and exec.
    AlwaysAsk,
    /// Prompt for exec.
    Write,
    /// Prompt for nothing.
    Yolo,
}

impl ApprovalMode {
    /// `approvals.mode` in `config.json` (and `flock --approve`): `yolo`
    /// asks for nothing, `write` asks before commands, `ask` asks before
    /// edits and commands.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "ask" => Some(Self::AlwaysAsk),
            "write" => Some(Self::Write),
            "yolo" => Some(Self::Yolo),
            _ => None,
        }
    }
}

/// A per-tool override (`approvals.tools.<tool>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Allow,
    Deny,
    Prompt,
}

impl Policy {
    /// `allow`, `deny` or `ask`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            "ask" => Some(Self::Prompt),
            _ => None,
        }
    }

    /// What `config.json` holds for it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Prompt => "ask",
        }
    }
}

/// What to do with one call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Refused without asking (a `deny` policy).
    Deny(String),
    /// Ask the user; `reason` is the safety override that forced it.
    Prompt { reason: Option<String> },
}

/// The mode, per-tool policies and the session's grants. Clones share the
/// grants and the session's own mode: allowing a tool for the session from
/// any agent of a session covers every agent of it, and so does the mode
/// the user picked for the session.
#[derive(Clone, Debug)]
pub struct ApprovalPolicy {
    pub mode: ApprovalMode,
    pub per_tool: HashMap<String, Policy>,
    /// What may happen without asking, by kind of action
    /// ([`permissions`]): applies unless the session's mode is Always
    /// allow (a Never still refuses, a push still asks).
    pub rules: Rules,
    /// Tools allowed for the rest of the session.
    session_grants: Arc<Mutex<HashSet<String>>>,
    /// The mode the user picked for this session (its task's Ask or Always
    /// allow, [`Command::SetApprovalMode`](dove_agent_model::Command)),
    /// over `mode` from the config; `None` follows the config.
    session_mode: Arc<Mutex<Option<ApprovalMode>>>,
}

impl ApprovalPolicy {
    pub fn new(mode: ApprovalMode) -> Self {
        Self {
            mode,
            per_tool: HashMap::new(),
            rules: Rules::default(),
            session_grants: Arc::default(),
            session_mode: Arc::default(),
        }
    }

    /// Allow `tool` for the rest of the session.
    pub fn grant(&self, tool: &str) {
        self.session_grants.lock().unwrap_or_else(PoisonError::into_inner).insert(tool.to_owned());
    }

    pub fn is_granted(&self, tool: &str) -> bool {
        self.session_grants.lock().unwrap_or_else(PoisonError::into_inner).contains(tool)
    }

    /// The policy of a new session: these policies, its own mode not yet
    /// picked (one session's Ask or Always allow is not another's).
    pub fn for_session(&self) -> Self {
        Self { session_mode: Arc::default(), ..self.clone() }
    }

    /// Decide by `mode` for every agent of the session from now on;
    /// `None`: by the config's mode again.
    pub fn set_session_mode(&self, mode: Option<ApprovalMode>) {
        *self.session_mode.lock().unwrap_or_else(PoisonError::into_inner) = mode;
    }

    /// The mode decisions follow: the session's, else the config's.
    pub fn effective_mode(&self) -> ApprovalMode {
        self.session_mode.lock().unwrap_or_else(PoisonError::into_inner).unwrap_or(self.mode)
    }

    /// [`Self::decide_call`] for a call whose arguments don't matter.
    pub fn decide(&self, tool: &str, tier: &ToolTier) -> Decision {
        self.decide_call(tool, &Value::Null, tier, None)
    }

    /// A `deny` policy wins; a safety override always asks, whatever was
    /// granted, and so does a push or publish; then `allow` and session
    /// grants; then `prompt`; then the call's kind of action: Never
    /// refuses, Always allow (the mode `yolo`) allows, else its policy.
    pub fn decide_call(&self, tool: &str, args: &Value, tier: &ToolTier, cwd: Option<&std::path::Path>) -> Decision {
        let policy = self.per_tool.get(tool).copied();
        if policy == Some(Policy::Deny) {
            return Decision::Deny(format!("Tool `{tool}` is denied by the approval policy (tools.approval.{tool}: deny)."));
        }
        if let Some(reason) = &tier.override_reason {
            return Decision::Prompt { reason: Some(reason.clone()) };
        }
        let mode = self.effective_mode();
        let project = cwd.map(permissions::project_rules).unwrap_or_default();
        let verdict = project.over(&self.rules).judge(tool, args, tier.tier, mode == ApprovalMode::AlwaysAsk, &project.commands);
        if verdict.category == Some(permissions::Category::Publish) {
            return Decision::Prompt { reason: Some(permissions::PUBLISH_REASON.to_owned()) };
        }
        if let (Policy::Deny, Some(category)) = (verdict.policy, verdict.category) {
            return Decision::Deny(permissions::refusal(category));
        }
        if policy == Some(Policy::Allow) || self.is_granted(tool) {
            return Decision::Allow;
        }
        if policy == Some(Policy::Prompt) {
            return Decision::Prompt { reason: None };
        }
        match verdict.policy {
            _ if mode == ApprovalMode::Yolo => Decision::Allow,
            Policy::Prompt => Decision::Prompt { reason: None },
            _ => Decision::Allow,
        }
    }
}

/// The dialog for one call: allow it once, allow the tool for the rest of
/// the session, or deny. A safety override offers no session grant.
pub fn approval_request(
    id: &str,
    tool: &str,
    title: &str,
    detail: Option<String>,
    reason: Option<&str>,
    item: Option<ItemId>,
) -> Approval {
    let option = |id: &str, label: String, kind| ApprovalOption { id: id.into(), label, kind };
    let mut options = vec![option(ALLOW_ONCE, "Allow once".into(), ApprovalKind::AllowOnce)];
    if reason.is_none() {
        options.push(option(ALLOW_ALWAYS, format!("Allow {tool} for the rest of this session"), ApprovalKind::AllowAlways));
    }
    options.push(option(REJECT_ONCE, "Deny".into(), ApprovalKind::RejectOnce));
    let detail = match (reason, detail) {
        (Some(reason), Some(detail)) => Some(format!("{reason}\n\n{detail}")),
        (Some(reason), None) => Some(reason.to_owned()),
        (None, detail) => detail,
    };
    Approval { id: id.into(), title: title.to_owned(), detail, tool: item, options }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;
    use crate::tools::Tier;

    fn tier(tier: Tier) -> ToolTier {
        ToolTier { tier, override_reason: None }
    }

    #[test]
    fn always_allow_skips_ask_but_not_never_or_a_push() {
        let mut policy = ApprovalPolicy::new(ApprovalMode::Write);
        policy.rules = Rules::from_json(Some(&json!({ "delete": "deny", "allowedCommands": ["cargo check"] })));
        let bash = |line: &str| json!({ "command": line });
        let exec = tier(Tier::Exec);
        assert_eq!(policy.decide_call("bash", &bash("cargo check"), &exec, None), Decision::Allow, "an allowed command");
        assert_eq!(policy.decide_call("bash", &bash("cargo clippy"), &exec, None), Decision::Prompt { reason: None });
        assert!(matches!(policy.decide_call("bash", &bash("rm -r target"), &exec, None), Decision::Deny(_)));
        policy.set_session_mode(Some(ApprovalMode::Yolo));
        assert_eq!(policy.decide_call("bash", &bash("cargo clippy"), &exec, None), Decision::Allow, "Always allow");
        assert!(matches!(policy.decide_call("bash", &bash("rm -r target"), &exec, None), Decision::Deny(_)), "Never stays");
        policy.grant("bash");
        let push = policy.decide_call("bash", &bash("git push"), &exec, None);
        assert!(matches!(push, Decision::Prompt { reason: Some(_) }), "a push asks whatever was allowed");
    }

    #[test]
    fn modes_prompt_for_their_tiers() {
        let yolo = ApprovalPolicy::new(ApprovalMode::Yolo);
        let write = ApprovalPolicy::new(ApprovalMode::Write);
        let ask = ApprovalPolicy::new(ApprovalMode::AlwaysAsk);
        let prompt = Decision::Prompt { reason: None };
        assert_eq!(yolo.decide("bash", &tier(Tier::Exec)), Decision::Allow);
        assert_eq!(write.decide("edit", &tier(Tier::Write)), Decision::Allow);
        assert_eq!(write.decide("bash", &tier(Tier::Exec)), prompt);
        assert_eq!(ask.decide("read", &tier(Tier::Read)), Decision::Allow);
        assert_eq!(ask.decide("edit", &tier(Tier::Write)), prompt);
        assert_eq!(ask.decide("bash", &tier(Tier::Exec)), prompt);
    }

    #[test]
    fn grants_policies_and_the_critical_override() {
        let policy = ApprovalPolicy::new(ApprovalMode::AlwaysAsk);
        policy.grant("bash");
        assert_eq!(policy.decide("bash", &tier(Tier::Exec)), Decision::Allow);
        let critical = ToolTier { tier: Tier::Exec, override_reason: Some("rm -rf /".into()) };
        assert_eq!(policy.decide("bash", &critical), Decision::Prompt { reason: Some("rm -rf /".into()) });
        let yolo = ApprovalPolicy::new(ApprovalMode::Yolo);
        assert!(matches!(yolo.decide("bash", &critical), Decision::Prompt { .. }));
        assert!(policy.clone().is_granted("bash"), "every agent of the session shares the grant");
        assert!(!ApprovalPolicy::new(ApprovalMode::AlwaysAsk).is_granted("bash"));

        let mut per_tool = ApprovalPolicy::new(ApprovalMode::Yolo);
        per_tool.per_tool.insert("edit".into(), Policy::Prompt);
        per_tool.per_tool.insert("write".into(), Policy::Deny);
        assert_eq!(per_tool.decide("edit", &tier(Tier::Write)), Decision::Prompt { reason: None });
        assert!(matches!(per_tool.decide("write", &tier(Tier::Write)), Decision::Deny(_)));
        per_tool.grant("edit");
        assert_eq!(per_tool.decide("edit", &tier(Tier::Write)), Decision::Allow);
    }

    #[test]
    fn the_sessions_mode_wins_over_the_config_for_every_agent() {
        let mut lead = ApprovalPolicy::new(ApprovalMode::Yolo);
        let worker = lead.clone();
        lead.set_session_mode(Some(ApprovalMode::Write));
        let prompt = Decision::Prompt { reason: None };
        assert_eq!(worker.decide("bash", &tier(Tier::Exec)), prompt, "a worker follows the session's mode");
        // The config reloading keeps the session's pick.
        lead.mode = ApprovalMode::AlwaysAsk;
        assert_eq!(lead.decide("edit", &tier(Tier::Write)), Decision::Allow);
        lead.set_session_mode(None);
        assert_eq!(lead.decide("edit", &tier(Tier::Write)), prompt, "back to the config");
    }

    #[test]
    fn the_dialog_offers_once_session_and_deny() {
        let approval = approval_request("a1", "bash", "$ ls", Some("ls".into()), None, Some("t1".into()));
        let ids: Vec<(&str, ApprovalKind)> = approval.options.iter().map(|o| (&*o.id, o.kind)).collect();
        assert_eq!(
            ids,
            [
                (ALLOW_ONCE, ApprovalKind::AllowOnce),
                (ALLOW_ALWAYS, ApprovalKind::AllowAlways),
                (REJECT_ONCE, ApprovalKind::RejectOnce),
            ]
        );
        assert!(approval.options[1].label.contains("bash"), "the session option names the tool");
        assert_eq!(approval.detail.as_deref(), Some("ls"));
        let forced = approval_request("a2", "bash", "$ rm -rf /", None, Some("Deletes /"), None);
        assert_eq!(forced.options.len(), 2);
        assert_eq!(forced.detail.as_deref(), Some("Deletes /"), "the override's reason is the detail");
        let both = approval_request("a3", "bash", "$ rm -rf /", Some("rm -rf /".into()), Some("Deletes /"), None);
        assert_eq!(both.detail.as_deref(), Some("Deletes /\n\nrm -rf /"));
    }
}
