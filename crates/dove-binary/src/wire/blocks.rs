//! A function's graph, counted (`analyze_function`): how many basic blocks
//! and instructions the engine's saved graph of it holds. The decompiler
//! saves the graph too, so after a `decompile` this reads it back
//! (`cached`). The graph and its boundaries are inferred.

use serde_json::{Value, json};

use super::common::{BinaryRef, Status, hex, page_number, reply_message};

/// `analyze_function` arguments: the function starting at `address`.
pub fn arguments(binary: &BinaryRef, address: u64) -> Value {
    let mut arguments = json!({ "address": hex(address) });
    binary.insert(&mut arguments);
    arguments
}

/// What a function's saved graph holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphCount {
    pub status: Status,
    pub blocks: usize,
    pub instructions: usize,
}

impl GraphCount {
    /// The counts of an `analyze_function` reply, or the engine's message
    /// when it has none (an unsupported file, a failed analysis).
    pub fn parse(reply: &Value) -> Result<GraphCount, String> {
        match page_number(&reply["block_count"]) {
            Some(blocks) => Ok(GraphCount {
                status: Status::parse(&reply["status"]),
                blocks,
                instructions: page_number(&reply["instruction_count"]).unwrap_or_default(),
            }),
            None => Err(reply_message(reply, "Dove couldn't count this function's blocks")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_graph_gives_its_counts() {
        let reply = json!({"status": "complete", "stage": "graph", "address": "0x10001a10", "block_count": 17,
            "instruction_count": 96, "cached": true});
        let count = GraphCount::parse(&reply).unwrap();
        assert_eq!((count.blocks, count.instructions, count.status), (17, 96, Status::Complete));
        assert!(GraphCount::parse(&json!({"status": "unsupported", "message": "no native code"})).is_err());
        let args = arguments(&BinaryRef::Id("ab".into()), 0x10);
        assert_eq!(args, json!({"address": "0x10", "binary_id": "ab"}));
    }
}
