//! The environment's rules (flow-design.md §4, C01–C06): every node's model
//! is in the catalog and signed in, every MCP server and tool a flow uses is
//! set up for the project. Owned by the agents-on-flows slice.

use std::collections::BTreeSet;

use dove_flow::{
    Flow, Graph, McpGrant, McpGrants, NodeKind, Problem, Severity, SwarmId, Target,
    validate::{ModelAvailability, ModelStatus, check_models},
};
use dove_llm::{Catalog, CredentialSource, catalog::roles::ROLES};

use crate::{
    mcp::{McpHub, McpStatus},
    roles::split_effort,
};

/// The environment problems of `flow` for a session with `catalog`, `creds`
/// and the project's MCP servers (`None`: none configured).
pub(crate) fn check(flow: &Flow, catalog: &Catalog, creds: &dyn CredentialSource, mcp: Option<&McpHub>) -> Vec<Problem> {
    let mut problems = check_models(flow, &Models { catalog, creds });
    let statuses = mcp.map(McpHub::statuses).unwrap_or_default();
    let tools = mcp.map(McpHub::mcp_tools).unwrap_or_default();
    let mut scopes: Vec<(Option<&SwarmId>, &Graph)> = vec![(None, &flow.graph)];
    scopes.extend(flow.swarms.iter().map(|(id, swarm)| (Some(id), &swarm.graph)));
    for (scope, graph) in scopes {
        for node in &graph.nodes {
            let at = vec![Target::Node { scope: scope.cloned(), node: node.id.clone() }];
            let mut uses: Vec<(&str, Option<&str>)> = Vec::new();
            match &node.kind {
                NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
                    if let McpGrants::Some(servers) = &agent.tools.mcp {
                        for (server, grant) in servers {
                            match grant {
                                McpGrant::All => uses.push((server, None)),
                                McpGrant::Only(only) => uses.extend(only.iter().map(|tool| (server.as_str(), Some(tool.as_str())))),
                            }
                        }
                    }
                },
                NodeKind::McpTool { server, tool, .. } => uses.push((server, Some(tool))),
                NodeKind::ReportToYou(report) => {
                    uses.extend(report.destinations.iter().filter(|d| d.enabled).map(|d| (d.server.as_str(), Some(d.tool.as_str()))))
                },
                _ => {},
            }
            let mut reported: BTreeSet<&str> = BTreeSet::new();
            for (server, tool) in uses {
                let Some(status) = statuses.iter().find(|(name, _)| name == server).map(|(_, status)| status) else {
                    if reported.insert(server) {
                        problems.push(problem(
                            "C03",
                            Severity::Error,
                            &at,
                            format!("{} (MCP) isn't set up for this project. Add it under Settings › MCP.", title(server)),
                        ));
                    }
                    continue;
                };
                match status {
                    McpStatus::NeedsSignIn if reported.insert(server) => problems.push(problem(
                        "C04",
                        Severity::Warning,
                        &at,
                        format!("{} needs sign-in (Settings › MCP).", title(server)),
                    )),
                    McpStatus::NeedsApproval if reported.insert(server) => problems.push(problem(
                        "C04",
                        Severity::Warning,
                        &at,
                        format!("{} waits for your approval to run (Settings › MCP).", title(server)),
                    )),
                    McpStatus::Failed(error) if reported.insert(server) => problems.push(problem(
                        "C04",
                        Severity::Warning,
                        &at,
                        format!("{} isn't connected: {error}", title(server)),
                    )),
                    McpStatus::Connected => {
                        if let Some(tool) = tool
                            && !tools.iter().any(|known| known.server == server && known.mcp_name == tool)
                        {
                            problems.push(problem(
                                "C05",
                                Severity::Error,
                                &at,
                                format!("{} no longer has a tool ‘{tool}’.", title(server)),
                            ));
                        }
                    },
                    _ => {},
                }
            }
        }
    }
    problems.sort_by_key(|problem| problem.severity);
    problems
}

/// How a node's model selector stands in the catalog and the sign-ins: the
/// first candidate of a list that runs, a role as its parent's model (what
/// it resolves to depends on the Basic roles card).
struct Models<'a> {
    catalog: &'a Catalog,
    creds: &'a dyn CredentialSource,
}

impl ModelAvailability for Models<'_> {
    fn status(&self, selector: &str) -> ModelStatus {
        let mut first = None;
        for candidate in selector.split(',').map(str::trim).filter(|candidate| !candidate.is_empty()) {
            let status = match candidate.strip_prefix('@') {
                Some(role) if ROLES.iter().any(|(known, _)| *known == split_effort(role).0) => ModelStatus::Parent,
                Some(_) => ModelStatus::Unknown,
                None => {
                    let (base, _) = split_effort(candidate);
                    match self.catalog.find(base) {
                        None => ModelStatus::Unknown,
                        Some(model) if !self.creds.has_credential(&model.provider) => {
                            ModelStatus::SignedOut { model: model.id.to_string(), provider: title(&model.provider) }
                        },
                        Some(model) => {
                            let max_effort = model.thinking.as_ref().and_then(|spec| spec.efforts.iter().copied().max()).and_then(effort);
                            ModelStatus::Ready { model: model.id.to_string(), max_effort }
                        },
                    }
                },
            };
            if matches!(status, ModelStatus::Ready { .. } | ModelStatus::Parent) {
                return status;
            }
            first.get_or_insert(status);
        }
        first.unwrap_or(ModelStatus::Parent)
    }
}

/// A model's effort as a flow names it (`minimal` has no flow name).
fn effort(effort: dove_llm::Effort) -> Option<dove_flow::Effort> {
    Some(match effort {
        dove_llm::Effort::Minimal => return None,
        dove_llm::Effort::Low => dove_flow::Effort::Low,
        dove_llm::Effort::Medium => dove_flow::Effort::Medium,
        dove_llm::Effort::High => dove_flow::Effort::High,
        dove_llm::Effort::XHigh => dove_flow::Effort::XHigh,
        dove_llm::Effort::Max => dove_flow::Effort::Max,
    })
}

fn problem(code: &'static str, severity: Severity, at: &[Target], message: String) -> Problem {
    Problem { code, severity, at: at.to_vec(), message }
}

/// `slack` → `Slack`, `openai` → `Openai`.
fn title(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use dove_llm::{Api, AuthKind, Compat, ErrorClass, Model, Pricing, ResolvedAuth, ThinkingMode, ThinkingSpec};
    use super::*;

    struct Creds;

    impl CredentialSource for Creds {
        fn resolve(&self, provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
            Ok((provider == "anthropic").then(|| ResolvedAuth {
                kind: AuthKind::ApiKey,
                token: "k".into(),
                account_id: None,
                project_id: None,
                base_url: None,
                headers: Vec::new(),
                credential_id: None,
            }))
        }

        fn report_failure(&self, _: i64, _: ErrorClass) {}
    }

    fn model(provider: &str, id: &str, efforts: Vec<dove_llm::Effort>) -> Model {
        Model {
            provider: provider.into(),
            id: id.into(),
            name: id.into(),
            api: Api::AnthropicMessages,
            base_url: "http://x.invalid".into(),
            context_window: 100_000,
            max_tokens: 4096,
            images: false,
            thinking: Some(ThinkingSpec { mode: ThinkingMode::Effort, efforts, budgets: None }),
            pricing: Pricing::default(),
            compat: Compat::default(),
            headers: Vec::new(),
        }
    }

    #[test]
    fn models_must_exist_be_signed_in_and_think_as_asked() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../dove-flow/tests/fixtures/reverse-engineering.dove-flow");
        let flow = dove_flow::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
        let catalog = Catalog::from_models(vec![
            model("anthropic", "claude-opus-5-5", vec![dove_llm::Effort::Low, dove_llm::Effort::Medium, dove_llm::Effort::High]),
            model("openai", "gpt-6-astra", vec![dove_llm::Effort::High]),
        ]);
        let problems = check(&flow, &catalog, &Creds, None);
        let messages: Vec<(&str, &str)> = problems.iter().map(|problem| (problem.code, problem.message.as_str())).collect();
        assert!(messages.contains(&("C02", "gpt-6-astra needs an Openai sign-in. Sign in under Settings › Providers, or pick another model.")), "{messages:#?}");
        assert!(messages.contains(&("C01", "‘deepseek-v4.1-flash’ isn't in the model list.")), "{messages:#?}");
        assert!(messages.contains(&("C06", "claude-opus-5-5 thinks at most ‘high’; xhigh runs as high.")), "{messages:#?}");
        assert!(messages.contains(&("C03", "Ida (MCP) isn't set up for this project. Add it under Settings › MCP.")), "{messages:#?}");
        assert!(messages.contains(&("C03", "Slack (MCP) isn't set up for this project. Add it under Settings › MCP.")), "{messages:#?}");
        assert!(problems.iter().all(|problem| !problem.at.is_empty()));
        assert!(problems.windows(2).all(|pair| pair[0].severity <= pair[1].severity), "errors first");
    }
}
