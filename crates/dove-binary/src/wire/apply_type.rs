//! `apply_type`: a prototype for a function, a type for one of its
//! parameters or locals, or a type for a global; and how to take one back.
//!
//! The engine has no dry run: the effect shows after applying, by reading
//! the function with `types: false` and `types: true`. Every apply is a
//! revision of the binary's annotations, so taking it back is another one:
//! the entry's previous value applied again, or the entry removed.

use serde_json::{Value, json};

use super::common::{hex, reply_message};
use super::text;
use super::types::{TypeKind, TypeRow};

/// Who applies: the person at the keyboard.
const BY: &str = "user";

/// What a type goes on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The function's prototype, in C ("int parse(struct conn *c, int n)").
    Signature(String),
    /// A parameter or local as the pseudocode prints it (`rcx`, `v3`), or
    /// a stack slot (`rsp-0x20`); `name` renames it.
    Variable { variable: String, ty: String, name: Option<String> },
    /// The data at the address.
    Global { ty: String, name: Option<String> },
}

impl Target {
    pub fn kind(&self) -> TypeKind {
        match self {
            Target::Signature(_) => TypeKind::Signature,
            Target::Variable { .. } => TypeKind::Variable,
            Target::Global { .. } => TypeKind::Global,
        }
    }
}

/// One `apply_type`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Apply {
    /// The function (signature, variable) or the data (global).
    pub address: u64,
    pub target: Target,
}

impl Apply {
    pub fn arguments(&self, binary_id: &str) -> Value {
        let mut arguments = json!({"binary_id": binary_id, "address": hex(self.address), "by": BY});
        match &self.target {
            Target::Signature(signature) => arguments["signature"] = json!(signature.trim()),
            Target::Variable { variable, ty, name } => {
                arguments["variable"] = json!(variable.trim());
                arguments["type"] = json!(ty.trim());
                if let Some(name) = name.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
                    arguments["name"] = json!(name);
                }
            }
            Target::Global { ty, name } => {
                arguments["global"] = json!(true);
                arguments["type"] = json!(ty.trim());
                if let Some(name) = name.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
                    arguments["name"] = json!(name);
                }
            }
        }
        arguments
    }

    /// The store's key of the entry this apply writes (`0x…`, `0x…/rcx`).
    pub fn key(&self) -> String {
        match &self.target {
            Target::Variable { variable, .. } => format!("{}/{}", hex(self.address), variable.trim()),
            _ => hex(self.address),
        }
    }

    /// `types` arguments reading what is stored at the address now: what
    /// taking this apply back restores.
    pub fn before_arguments(&self, binary_id: &str) -> Value {
        json!({"binary_id": binary_id, "address": hex(self.address), "detail": "full", "limit": 256})
    }

    /// How to take this apply back, given the entry stored under its key
    /// before it (`None`: there was none).
    pub fn undo(&self, before: Option<&TypeRow>) -> Undo {
        let previous = before.filter(|row| row.kind == self.target.kind() && row.key == self.key()).and_then(|row| {
            let target = match &self.target {
                Target::Signature(_) => Target::Signature(row.decl.clone()?),
                Target::Variable { variable, .. } => Target::Variable {
                    variable: variable.clone(),
                    ty: row.ty.clone()?,
                    name: Some(row.name.clone()).filter(|name| name != variable),
                },
                Target::Global { .. } => {
                    Target::Global { ty: row.ty.clone()?, name: Some(row.name.clone()).filter(|name| !name.starts_with("g_")) }
                }
            };
            Some(Apply { address: self.address, target })
        });
        match previous {
            Some(apply) => Undo::Reapply(apply),
            None => Undo::Remove { kind: self.target.kind(), address: self.address, variable: self.variable() },
        }
    }

    fn variable(&self) -> Option<String> {
        match &self.target {
            Target::Variable { variable, .. } => Some(variable.trim().to_owned()),
            _ => None,
        }
    }

    /// The function whose pseudocode the apply changes, when it is one.
    pub fn function(&self) -> Option<u64> {
        matches!(self.target, Target::Signature(_) | Target::Variable { .. }).then_some(self.address)
    }
}

/// Taking an apply back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Undo {
    /// The entry had a value before: apply it again.
    Reapply(Apply),
    /// The entry was new: remove it.
    Remove { kind: TypeKind, address: u64, variable: Option<String> },
}

impl Undo {
    /// The tool and arguments that take the apply back.
    pub fn call(&self, binary_id: &str) -> (&'static str, Value) {
        match self {
            Undo::Reapply(apply) => ("apply_type", apply.arguments(binary_id)),
            Undo::Remove { kind, address, variable } => {
                let kind = match kind {
                    TypeKind::Signature => "signature",
                    TypeKind::Variable => "variable",
                    _ => "global",
                };
                let mut arguments = json!({"binary_id": binary_id, "kind": kind, "address": hex(*address), "by": BY});
                if let Some(variable) = variable {
                    arguments["variable"] = json!(variable);
                }
                ("remove_types", arguments)
            }
        }
    }
}

/// What `apply_type` answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Applied,
    /// Stored, but the pseudocode does not show all of it (the message
    /// says why).
    Partial,
    Unchanged,
    Rejected,
    /// Someone else changed the annotations first.
    Conflict,
}

/// An `apply_type` reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyReply {
    pub outcome: Outcome,
    pub revision: Option<u64>,
    pub key: Option<String>,
    /// Why it is partial or rejected, in the engine's words.
    pub message: Option<String>,
}

impl ApplyReply {
    pub fn parse(reply: &Value) -> Result<ApplyReply, String> {
        let outcome = match reply["status"].as_str() {
            Some("applied") => Outcome::Applied,
            Some("partial") => Outcome::Partial,
            Some("unchanged") => Outcome::Unchanged,
            Some("rejected") => Outcome::Rejected,
            Some("conflict") => Outcome::Conflict,
            _ => return Err(reply_message(reply, "The type could not be applied.")),
        };
        let message = reply["message"].as_str().or_else(|| reply["errors"][0]["message"].as_str()).or_else(|| reply["errors"][0].as_str());
        Ok(ApplyReply {
            outcome,
            revision: reply["revision"].as_u64(),
            key: reply["key"].as_str().map(text::label),
            message: message.map(text::document),
        })
    }

    /// The type is stored (fully shown or not).
    pub fn stored(&self) -> bool {
        matches!(self.outcome, Outcome::Applied | Outcome::Partial | Outcome::Unchanged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variable() -> Apply {
        Apply {
            address: 0x1_8000_2698,
            target: Target::Variable { variable: "rcx".into(), ty: "struct EXC *".into(), name: Some("p".into()) },
        }
    }

    #[test]
    fn arguments_name_one_target() {
        let arguments = variable().arguments("b");
        assert_eq!(
            (arguments["address"].as_str(), arguments["variable"].as_str(), arguments["type"].as_str(), arguments["name"].as_str()),
            (Some("0x180002698"), Some("rcx"), Some("struct EXC *"), Some("p"))
        );
        assert!(arguments.get("signature").is_none() && arguments.get("global").is_none());
        let global =
            Apply { address: 0x1_8003_5638, target: Target::Global { ty: "ENCODING".into(), name: Some(" ".into()) } }.arguments("b");
        assert_eq!((global["global"].as_bool(), global.get("name")), (Some(true), None));
        let signature = Apply { address: 0x10, target: Target::Signature(" void f(int a) ".into()) };
        assert_eq!(signature.arguments("b")["signature"], "void f(int a)");
        assert_eq!((signature.function(), variable().key()), (Some(0x10), "0x180002698/rcx".to_owned()));
    }

    #[test]
    fn replies_from_the_engine() {
        // Hand-written in the engine's shape: a variable type shown, a signature stored but not shown.
        let applied = ApplyReply::parse(&json!({
            "abi": "win64", "key": "0x180002698/rcx", "kind": "variable", "revision": 2, "status": "applied",
            "applied": {"function": "0x180002698", "type": "struct EXC *", "variable": "rcx"}
        }))
        .unwrap();
        assert_eq!((applied.outcome, applied.revision, applied.stored()), (Outcome::Applied, Some(2), true));
        let partial = ApplyReply::parse(&json!({
            "status": "partial", "revision": 3, "stored": true, "key": "0x180002698",
            "message": "The type was stored as revision 3, but decompile does not show the signature of the function at 0x180002698"
        }))
        .unwrap();
        assert!(partial.stored() && partial.message.unwrap().starts_with("The type was stored"));
        let rejected = ApplyReply::parse(&json!({"status": "rejected", "errors": [{"message": "unknown type 'FOO'"}]})).unwrap();
        assert_eq!((rejected.stored(), rejected.message.as_deref()), (false, Some("unknown type 'FOO'")));
        assert!(ApplyReply::parse(&json!({"status": "failed"})).is_err());
    }

    #[test]
    fn undo_restores_what_was_there_or_removes_it() {
        let apply = variable();
        let (tool, arguments) = apply.undo(None).call("b");
        assert_eq!((tool, arguments["kind"].as_str(), arguments["variable"].as_str()), ("remove_types", Some("variable"), Some("rcx")));
        let before =
            TypeRow::parse(&json!({"kind": "variable", "key": "0x180002698/rcx", "name": "q", "type": "char *", "source": "declared"}))
                .unwrap();
        let (tool, arguments) = apply.undo(Some(&before)).call("b");
        assert_eq!((tool, arguments["type"].as_str(), arguments["name"].as_str()), ("apply_type", Some("char *"), Some("q")));
        let other = TypeRow::parse(&json!({"kind": "variable", "key": "0x180002698/rdx", "type": "int", "source": "declared"})).unwrap();
        assert!(matches!(apply.undo(Some(&other)), Undo::Remove { .. }), "another variable's entry is not this one's");
        let signature = Apply { address: 0x1_8000_2698, target: Target::Signature("void f(void)".into()) };
        let before =
            TypeRow::parse(&json!({"kind": "function_signature", "key": "0x180002698", "decl": "int g(int a)", "source": "declared"}))
                .unwrap();
        assert_eq!(signature.undo(Some(&before)).call("b").1["signature"], "int g(int a)");
    }
}
