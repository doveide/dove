//! The agents' roles and their marks: a Worker edits (a pink pencil), a
//! Reviewer reads (a teal eye), a Tester tests (an indigo flask), and a
//! question answered without agents is AI (purple sparkles). A role's mark
//! is the same in the file tree, on tabs, in plans and on cards.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use crate::theme::Tokens;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Worker,
    Reviewer,
    Tester,
    /// An answer, with no agents.
    Ai,
}

impl Role {
    /// The role of a runtime agent kind: `worker`, `reviewer`, `runner` (it
    /// runs the tests: a Tester), else a Worker.
    pub fn of_agent(kind: &str) -> Self {
        match kind.to_ascii_lowercase().as_str() {
            "reviewer" | "review" => Role::Reviewer,
            "tester" | "test" | "runner" => Role::Tester,
            _ => Role::Worker,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Role::Worker => "Worker",
            Role::Reviewer => "Reviewer",
            Role::Tester => "Tester",
            Role::Ai => "AI",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Role::Worker => IconName::Pencil,
            Role::Reviewer => IconName::Eye,
            Role::Tester => IconName::FlaskConical,
            Role::Ai => IconName::Sparkles,
        }
    }

    pub fn color(self, t: &Tokens) -> Hsla {
        match self {
            Role::Worker => t.agent_roles.worker,
            Role::Reviewer => t.agent_roles.reviewer,
            Role::Tester => t.agent_roles.tester,
            Role::Ai => t.agent_roles.ai,
        }
    }
}

/// `role`'s mark at `size`px (13 in rows and tabs, 15 in plans).
pub fn role_icon(role: Role, size: f32, t: &Tokens) -> Icon {
    Icon::new(role.icon()).size(px(size)).text_color(role.color(t))
}

#[cfg(test)]
mod tests {
    use super::Role;

    #[test]
    fn runtime_agents_map_to_their_roles() {
        assert_eq!(Role::of_agent("worker"), Role::Worker);
        assert_eq!(Role::of_agent("Reviewer"), Role::Reviewer);
        assert_eq!(Role::of_agent("runner"), Role::Tester);
        assert_eq!(Role::of_agent("explorer"), Role::Worker);
    }
}
