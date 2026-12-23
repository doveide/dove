//! Chorded, context-aware, GPUI-free keymap dispatcher.

use std::collections::HashSet;

use dove_types::{CommandId, KeyBindingContextPredicate, KeyContext, Keystroke, KeystrokeParseError};
use serde::{Deserialize, Serialize};

use crate::registry::CommandInvocation;

/// Precedence layer from which a [`KeyBindingEntry`] originated.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingSource {
    #[default]
    Default,
    Preset,
    Extension,
    User,
}

impl BindingSource {
    /// Numeric layer precedence: `Default < Preset < Extension < User`.
    pub const fn layer_rank(self) -> u8 {
        match self {
            Self::Default => 0,
            Self::Preset => 1,
            Self::Extension => 2,
            Self::User => 3,
        }
    }
}

/// One keymap binding (or explicit unbind when `command` is `None`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyBindingEntry {
    pub keys: Vec<Keystroke>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandInvocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<KeyBindingContextPredicate>,
    #[serde(default)]
    pub source: BindingSource,
    #[serde(default)]
    pub priority: u32,
}

impl KeyBindingEntry {
    pub fn bind(
        keys: Vec<Keystroke>,
        command: CommandInvocation,
        context: Option<KeyBindingContextPredicate>,
        source: BindingSource,
    ) -> Self {
        Self { keys, command: Some(command), context, source, priority: 0 }
    }

    pub fn unbind(keys: Vec<Keystroke>, context: Option<KeyBindingContextPredicate>, source: BindingSource) -> Self {
        Self { keys, command: None, context, source, priority: 0 }
    }

    pub fn with_priority(mut self, priority: u32) -> Self {
        self.priority = priority;
        self
    }
}

/// Outcome of dispatching a single [`Keystroke`] through [`KeymapDispatcher`].
#[derive(Clone, Debug, PartialEq)]
pub enum DispatchResult {
    Matched(CommandInvocation),
    Pending(Vec<Keystroke>),
    Unmatched,
}

/// Parse a whitespace-separated key chord sequence such as `"ctrl-k ctrl-s"`.
pub fn parse_sequence(input: &str) -> Result<Vec<Keystroke>, KeystrokeParseError> {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    if tokens.is_empty() {
        return Err(KeystrokeParseError(input.to_string()));
    }
    tokens.into_iter().map(Keystroke::parse).collect()
}

/// Format a keystroke sequence as space-separated canonical strings.
pub fn format_sequence(keys: &[Keystroke]) -> String {
    keys.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ")
}

/// Context-aware, multi-keystroke chord dispatcher.
///
/// Precedence for matching bindings:
/// 1. Deeper matching context frame in `stack` (`None` global context has depth `0`).
/// 2. Higher [`BindingSource::layer_rank`] (`Default < Preset < Extension < User`).
/// 3. Higher [`KeyBindingEntry::priority`].
/// 4. Later entry in the binding table.
///
/// An explicit unbind (`command: None`) with higher precedence shadows matching
/// lower-precedence bindings for the same key sequence.
#[derive(Clone, Debug, Default)]
pub struct KeymapDispatcher {
    bindings: Vec<KeyBindingEntry>,
    pending: Vec<Keystroke>,
}

impl KeymapDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_bindings(bindings: Vec<KeyBindingEntry>) -> Self {
        Self { bindings, pending: Vec::new() }
    }

    pub fn add_binding(&mut self, entry: KeyBindingEntry) {
        if !entry.keys.is_empty() {
            self.bindings.push(entry);
        }
    }

    pub fn extend_bindings(&mut self, entries: impl IntoIterator<Item = KeyBindingEntry>) {
        for entry in entries {
            self.add_binding(entry);
        }
    }

    pub fn bindings(&self) -> &[KeyBindingEntry] {
        &self.bindings
    }

    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    pub fn pending(&self) -> &[Keystroke] {
        &self.pending
    }

    /// Clear and return any buffered partial chord keystrokes.
    pub fn cancel_pending(&mut self) -> Vec<Keystroke> {
        std::mem::take(&mut self.pending)
    }

    /// Flush buffered partial chord keystrokes: if the pending sequence itself
    /// has an active exact binding in `stack`, return it and clear the buffer.
    pub fn flush_pending(&mut self, stack: &[KeyContext]) -> Option<CommandInvocation> {
        let seq = std::mem::take(&mut self.pending);
        if seq.is_empty() {
            return None;
        }
        self.resolve_exact(&seq, stack)
    }

    /// Feed a single [`Keystroke`] against the current focus context `stack`
    /// (outermost to innermost).
    pub fn dispatch_keystroke(&mut self, key: Keystroke, stack: &[KeyContext]) -> DispatchResult {
        let mut seq = std::mem::take(&mut self.pending);
        seq.push(key);

        let has_longer = self.has_active_longer_chord(&seq, stack);
        if has_longer {
            self.pending = seq.clone();
            return DispatchResult::Pending(seq);
        }

        match self.resolve_exact(&seq, stack) {
            Some(invocation) => DispatchResult::Matched(invocation),
            None => DispatchResult::Unmatched,
        }
    }

    /// Return every binding entry currently targeting `id`.
    pub fn bindings_for_command(&self, id: &CommandId) -> Vec<&KeyBindingEntry> {
        self.bindings.iter().filter(|entry| entry.command.as_ref().is_some_and(|cmd| &cmd.id == id)).collect()
    }

    /// Return all active bindings (`command.is_some()`) on `keys` that could
    /// conflict within `context` (`None` inspects all contexts).
    pub fn conflicts_for(&self, keys: &[Keystroke], context: Option<&str>) -> Vec<&KeyBindingEntry> {
        let probe_stack = context.map(parse_probe_stack);
        self.bindings
            .iter()
            .filter(|entry| {
                if entry.command.is_none() || !sequence_matches(&entry.keys, keys) {
                    return false;
                }
                match (&probe_stack, &entry.context) {
                    (None, _) => true,
                    (Some(_), None) => true,
                    (Some(stack), Some(pred)) => pred.eval(stack),
                }
            })
            .collect()
    }

    fn resolve_exact(&self, seq: &[Keystroke], stack: &[KeyContext]) -> Option<CommandInvocation> {
        let mut winner: Option<((usize, u8, u32, usize), &KeyBindingEntry)> = None;
        for (idx, entry) in self.bindings.iter().enumerate() {
            if !sequence_matches(&entry.keys, seq) {
                continue;
            }
            let Some(depth) = evaluate_context_depth(entry.context.as_ref(), stack) else {
                continue;
            };
            let score = (depth, entry.source.layer_rank(), entry.priority, idx);
            if winner.is_none_or(|(best_score, _)| score > best_score) {
                winner = Some((score, entry));
            }
        }
        // If the winning entry has `command: None`, it is an explicit unbind that cancels lower-priority matches.
        winner.and_then(|(_, entry)| entry.command.clone())
    }

    fn has_active_longer_chord(&self, prefix: &[Keystroke], stack: &[KeyContext]) -> bool {
        let mut candidate_sequences: HashSet<Vec<(dove_types::Modifiers, String)>> = HashSet::new();
        let mut unique_seqs: Vec<&[Keystroke]> = Vec::new();
        for entry in &self.bindings {
            if entry.keys.len() > prefix.len()
                && sequence_starts_with(&entry.keys, prefix)
                && evaluate_context_depth(entry.context.as_ref(), stack).is_some()
            {
                let key = normalized_seq_key(&entry.keys);
                if candidate_sequences.insert(key) {
                    unique_seqs.push(&entry.keys);
                }
            }
        }
        // A longer chord only keeps us pending if at least one longer sequence is not shadowed by an unbind.
        unique_seqs.into_iter().any(|seq| self.resolve_exact(seq, stack).is_some())
    }
}

fn normalized_seq_key(seq: &[Keystroke]) -> Vec<(dove_types::Modifiers, String)> {
    seq.iter().map(|k| (k.modifiers, k.key.to_ascii_lowercase())).collect()
}

fn keystroke_matches(a: &Keystroke, b: &Keystroke) -> bool {
    a.modifiers == b.modifiers && a.key.eq_ignore_ascii_case(&b.key)
}

fn sequence_matches(a: &[Keystroke], b: &[Keystroke]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| keystroke_matches(x, y))
}

fn sequence_starts_with(seq: &[Keystroke], prefix: &[Keystroke]) -> bool {
    seq.len() >= prefix.len() && seq.iter().zip(prefix.iter()).all(|(x, y)| keystroke_matches(x, y))
}

/// Evaluate `predicate` against `stack` (outermost to innermost) and return the
/// matching frame depth (`0` for global `None` or predicates that already hold
/// on `&[]`, or `1..=stack.len()` for the deepest frame required for the
/// predicate to hold).
fn evaluate_context_depth(predicate: Option<&KeyBindingContextPredicate>, stack: &[KeyContext]) -> Option<usize> {
    let Some(pred) = predicate else {
        return Some(0);
    };
    if !pred.eval(stack) {
        return None;
    }
    if stack.is_empty() {
        return Some(0);
    }
    // Walk deepest-first to find the shallowest prefix depth `d` from which
    // `pred` holds continuously through the innermost frame. That frame `d` is
    // the exact context frame that activated the predicate (0 if it already
    // holds on `&[]`, e.g. `!Terminal`).
    let mut depth = stack.len();
    while depth > 0 && pred.eval(&stack[..(depth - 1)]) {
        depth -= 1;
    }
    Some(depth)
}

fn parse_probe_stack(context_expr: &str) -> Vec<KeyContext> {
    context_expr
        .split('>')
        .map(|segment| {
            let mut ctx = KeyContext::new();
            for token in segment.split("&&") {
                let token = token.trim();
                if token.is_empty() || token.starts_with('!') {
                    continue;
                }
                if let Some((k, v)) = token.split_once("==") {
                    ctx.set(k.trim(), v.trim().trim_matches(['"', '\'']));
                } else if !token.contains("!=") {
                    ctx.add(token);
                }
            }
            ctx
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack_of(names: &[&str]) -> Vec<KeyContext> {
        names
            .iter()
            .map(|name| {
                let mut ctx = KeyContext::new();
                if let Some((k, v)) = name.split_once('=') {
                    ctx.set(k, v);
                } else {
                    ctx.add(*name);
                }
                ctx
            })
            .collect()
    }

    fn ks(s: &str) -> Keystroke {
        Keystroke::parse(s).unwrap()
    }

    fn pred(s: &str) -> Option<KeyBindingContextPredicate> {
        Some(KeyBindingContextPredicate::parse(s).unwrap())
    }

    #[test]
    fn context_depth_source_layer_and_entry_order_precedence() {
        let mut dispatcher = KeymapDispatcher::new();
        // Global default
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-s")],
            CommandInvocation::new("dove::GlobalSave"),
            None,
            BindingSource::Default,
        ));
        // Workspace default
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-s")],
            CommandInvocation::new("dove::WorkspaceSave"),
            pred("Workspace"),
            BindingSource::Default,
        ));
        // Editor default (deeper context frame)
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-s")],
            CommandInvocation::new("dove::EditorSave"),
            pred("Editor"),
            BindingSource::Default,
        ));
        // User override in Workspace (higher source, shallower frame)
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-s")],
            CommandInvocation::new("dove::UserWorkspaceSave"),
            pred("Workspace"),
            BindingSource::User,
        ));

        let ws_only = stack_of(&["Root", "Workspace"]);
        assert_eq!(
            dispatcher.dispatch_keystroke(ks("ctrl-s"), &ws_only),
            DispatchResult::Matched(CommandInvocation::new("dove::UserWorkspaceSave"))
        );

        // Deeper matching context frame (Editor) beats shallower context frame (Workspace) even across source layers.
        let in_editor = stack_of(&["Root", "Workspace", "Editor"]);
        assert_eq!(
            dispatcher.dispatch_keystroke(ks("ctrl-s"), &in_editor),
            DispatchResult::Matched(CommandInvocation::new("dove::EditorSave"))
        );

        // User binding in Editor beats Default binding in Editor.
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-s")],
            CommandInvocation::new("dove::UserEditorSave"),
            pred("Editor"),
            BindingSource::User,
        ));
        assert_eq!(
            dispatcher.dispatch_keystroke(ks("ctrl-s"), &in_editor),
            DispatchResult::Matched(CommandInvocation::new("dove::UserEditorSave"))
        );

        // Later entry in same source and same depth wins.
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-s")],
            CommandInvocation::new("dove::UserEditorSaveSecond"),
            pred("Editor"),
            BindingSource::User,
        ));
        assert_eq!(
            dispatcher.dispatch_keystroke(ks("ctrl-s"), &in_editor),
            DispatchResult::Matched(CommandInvocation::new("dove::UserEditorSaveSecond"))
        );
    }

    #[test]
    fn negated_default_predicate_does_not_outrank_global_user_binding() {
        let mut dispatcher = KeymapDispatcher::new();
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-k")],
            CommandInvocation::new("dove::DefaultOutsideTerminal"),
            pred("!Terminal"),
            BindingSource::Default,
        ));
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-k")],
            CommandInvocation::new("dove::UserGlobal"),
            None,
            BindingSource::User,
        ));

        let editor = stack_of(&["Root", "Workspace", "Editor"]);
        assert_eq!(
            dispatcher.dispatch_keystroke(ks("ctrl-k"), &editor),
            DispatchResult::Matched(CommandInvocation::new("dove::UserGlobal"))
        );

        let terminal = stack_of(&["Root", "Workspace", "Terminal"]);
        assert_eq!(
            dispatcher.dispatch_keystroke(ks("ctrl-k"), &terminal),
            DispatchResult::Matched(CommandInvocation::new("dove::UserGlobal"))
        );
    }

    #[test]
    fn explicit_unbind_cancels_lower_priority_bindings() {
        let mut dispatcher = KeymapDispatcher::new();
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-w")],
            CommandInvocation::new("dock::ClosePanel"),
            None,
            BindingSource::Default,
        ));
        dispatcher.add_binding(KeyBindingEntry::unbind(vec![ks("ctrl-w")], pred("Terminal"), BindingSource::Default));

        let editor = stack_of(&["Root", "Workspace", "Editor"]);
        let terminal = stack_of(&["Root", "Workspace", "Terminal"]);
        assert_eq!(
            dispatcher.dispatch_keystroke(ks("ctrl-w"), &editor),
            DispatchResult::Matched(CommandInvocation::new("dock::ClosePanel"))
        );
        assert_eq!(dispatcher.dispatch_keystroke(ks("ctrl-w"), &terminal), DispatchResult::Unmatched);

        // User re-binding in Terminal overrides the Default unbind.
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-w")],
            CommandInvocation::new("terminal::CloseTab"),
            pred("Terminal"),
            BindingSource::User,
        ));
        assert_eq!(
            dispatcher.dispatch_keystroke(ks("ctrl-w"), &terminal),
            DispatchResult::Matched(CommandInvocation::new("terminal::CloseTab"))
        );
    }

    #[test]
    fn multi_keystroke_chords_prefix_ambiguity_flush_and_cancel() {
        let mut dispatcher = KeymapDispatcher::new();
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-k")],
            CommandInvocation::new("dove::CommandPalette"),
            None,
            BindingSource::Default,
        ));
        dispatcher.add_binding(KeyBindingEntry::bind(
            parse_sequence("ctrl-k ctrl-s").unwrap(),
            CommandInvocation::new("dove::OpenKeyboardShortcuts"),
            None,
            BindingSource::Default,
        ));
        dispatcher.add_binding(KeyBindingEntry::bind(
            parse_sequence("ctrl-k ctrl-c").unwrap(),
            CommandInvocation::new("editor::ToggleComment"),
            pred("Editor"),
            BindingSource::Default,
        ));

        let editor = stack_of(&["Root", "Editor"]);

        // Prefix ambiguity enters Pending rather than firing ctrl-k immediately.
        assert_eq!(dispatcher.dispatch_keystroke(ks("ctrl-k"), &editor), DispatchResult::Pending(vec![ks("ctrl-k")]));
        // Completing the chord fires the 2-stroke command.
        assert_eq!(
            dispatcher.dispatch_keystroke(ks("ctrl-s"), &editor),
            DispatchResult::Matched(CommandInvocation::new("dove::OpenKeyboardShortcuts"))
        );
        assert!(dispatcher.pending().is_empty());

        // Flushing pending (e.g. chord timeout) fires the exact prefix command.
        assert_eq!(dispatcher.dispatch_keystroke(ks("ctrl-k"), &editor), DispatchResult::Pending(vec![ks("ctrl-k")]));
        assert_eq!(dispatcher.flush_pending(&editor), Some(CommandInvocation::new("dove::CommandPalette")));
        assert!(dispatcher.pending().is_empty());

        // Cancelling pending discards buffered keys.
        assert_eq!(dispatcher.dispatch_keystroke(ks("ctrl-k"), &editor), DispatchResult::Pending(vec![ks("ctrl-k")]));
        assert_eq!(dispatcher.cancel_pending(), vec![ks("ctrl-k")]);
        assert!(dispatcher.pending().is_empty());

        // Invalid second key cancels chord cleanly and returns Unmatched.
        assert_eq!(dispatcher.dispatch_keystroke(ks("ctrl-k"), &editor), DispatchResult::Pending(vec![ks("ctrl-k")]));
        assert_eq!(dispatcher.dispatch_keystroke(ks("z"), &editor), DispatchResult::Unmatched);
        assert!(dispatcher.pending().is_empty());
    }

    #[test]
    fn unbinding_longer_chord_removes_prefix_ambiguity() {
        let mut dispatcher = KeymapDispatcher::new();
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-k")],
            CommandInvocation::new("dove::CommandPalette"),
            None,
            BindingSource::Default,
        ));
        dispatcher.add_binding(KeyBindingEntry::bind(
            parse_sequence("ctrl-k ctrl-s").unwrap(),
            CommandInvocation::new("dove::OpenKeyboardShortcuts"),
            None,
            BindingSource::Default,
        ));
        dispatcher.add_binding(KeyBindingEntry::unbind(parse_sequence("ctrl-k ctrl-s").unwrap(), None, BindingSource::User));

        let stack = stack_of(&["Root"]);
        // Because the only longer chord was unbound, ctrl-k resolves immediately.
        assert_eq!(
            dispatcher.dispatch_keystroke(ks("ctrl-k"), &stack),
            DispatchResult::Matched(CommandInvocation::new("dove::CommandPalette"))
        );
    }

    #[test]
    fn bindings_for_command_and_conflict_detection() {
        let mut dispatcher = KeymapDispatcher::new();
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-p")],
            CommandInvocation::new("dove::FileFinder"),
            None,
            BindingSource::Default,
        ));
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-p")],
            CommandInvocation::new("vim::PrevLine"),
            pred("Editor"),
            BindingSource::Preset,
        ));
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![ks("ctrl-p")],
            CommandInvocation::new("terminal::PrevHistory"),
            pred("Terminal"),
            BindingSource::Default,
        ));

        assert_eq!(dispatcher.bindings_for_command(&CommandId::from("dove::FileFinder")).len(), 1);

        let all_conflicts = dispatcher.conflicts_for(&[ks("ctrl-p")], None);
        assert_eq!(all_conflicts.len(), 3);

        // In Editor context, global + Editor bindings conflict, but Terminal does not.
        let editor_conflicts = dispatcher.conflicts_for(&[ks("ctrl-p")], Some("Editor"));
        assert_eq!(editor_conflicts.len(), 2);
    }

    #[test]
    fn stress_test_over_1200_bindings_and_chords() {
        let mut dispatcher = KeymapDispatcher::new();
        let keys = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s", "t"];
        for (i, first) in keys.iter().enumerate() {
            for (j, second) in keys.iter().enumerate() {
                let seq = vec![ks(&format!("ctrl-{first}")), ks(second)];
                let cmd = format!("test::Chord_{i}_{j}");
                dispatcher.add_binding(KeyBindingEntry::bind(seq, CommandInvocation::new(cmd), None, BindingSource::Default));
            }
        }
        for i in 0..850 {
            let seq = vec![ks("alt-x"), ks(&format!("f{}", (i % 12) + 1))];
            dispatcher.add_binding(KeyBindingEntry::bind(
                seq,
                CommandInvocation::new(format!("test::Extra_{i}")),
                pred("Editor && vim_mode == normal"),
                BindingSource::Preset,
            ));
        }
        assert!(dispatcher.len() > 1200);

        let mut editor = KeyContext::new();
        editor.add("Editor");
        editor.set("vim_mode", "normal");
        let stack = vec![editor];

        assert_eq!(dispatcher.dispatch_keystroke(ks("ctrl-t"), &stack), DispatchResult::Pending(vec![ks("ctrl-t")]));
        assert_eq!(dispatcher.dispatch_keystroke(ks("t"), &stack), DispatchResult::Matched(CommandInvocation::new("test::Chord_19_19")));

        assert_eq!(dispatcher.dispatch_keystroke(ks("alt-x"), &stack), DispatchResult::Pending(vec![ks("alt-x")]));
        let res = dispatcher.dispatch_keystroke(ks("f12"), &stack);
        assert!(matches!(res, DispatchResult::Matched(inv) if inv.id.as_str().starts_with("test::Extra_")));
    }
}
