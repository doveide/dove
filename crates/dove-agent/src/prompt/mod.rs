//! The system prompt (§2.9), context files (§2.8) and skills. Slice 4.
//! The project digest of a session's first message.

pub mod commands;
pub mod context_files;
pub mod digest;
pub mod skills;
pub mod system;

pub use commands::{
    CommandKind, CommandScope, McpPromptArg, SlashCommand, builtin_commands, contains_shell_injection, discover_slash_commands,
    discover_slash_commands_with_env, expand_template, extract_inline_skills, find_command, find_skill, format_command_prompt,
    format_inline_skills_prompt, parse_mcp_prompt_args,
};
pub use context_files::{ContextFile, ContextScope, discover_context_files, expand_imports};
pub use skills::{FoundSkills, Skill, SkillScope, discover_skills};
pub use system::{PromptInputs, agent_prompt, build_system_prompt};
