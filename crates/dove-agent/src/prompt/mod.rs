//! The system prompt (§2.9), context files (§2.8) and skills. Slice 4.
//! The project digest of a session's first message.

pub mod context_files;
pub mod digest;
pub mod skills;
pub mod system;

pub use context_files::{ContextFile, ContextScope, discover_context_files, expand_imports};
pub use skills::{FoundSkills, Skill, discover_skills};
pub use system::{PromptInputs, agent_prompt, build_system_prompt};
