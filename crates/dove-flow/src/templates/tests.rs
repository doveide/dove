use std::path::PathBuf;

use super::*;
use crate::{Severity, parse, to_json, validate};

/// `tests/fixtures/templates/<id>.dove-flow`: what `template(id)` writes,
/// byte for byte. `DOVE_BLESS=1` rewrites them.
fn fixture(id: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("templates").join(format!("{id}.dove-flow"))
}

#[test]
fn every_template_is_a_valid_flow_and_matches_its_file() {
    let bless = std::env::var_os("DOVE_BLESS").is_some();
    for listed in TEMPLATES {
        let flow = template(listed.id).unwrap_or_else(|| panic!("{} has no flow", listed.id));
        assert_eq!(flow.template.as_deref(), Some(listed.id));
        assert_eq!((flow.id.as_str(), flow.rev), ("", 0), "{}: the store sets id and rev", listed.id);
        let errors: Vec<_> = validate(&flow).into_iter().filter(|problem| problem.severity == Severity::Error).collect();
        assert_eq!(errors, [], "{}", listed.id);

        let text = to_json(&flow);
        let path = fixture(listed.id);
        if bless {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &text).unwrap();
        }
        let saved = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error} (DOVE_BLESS=1 writes it)", path.display()));
        assert_eq!(saved, text, "{}", listed.id);
        // Byte-stable: what is read back writes the same text.
        assert_eq!(to_json(&parse(&saved).unwrap()), saved, "{}", listed.id);
    }
    assert_eq!(template("nope"), None);
}

#[test]
fn the_picker_counts_what_the_design_shows() {
    let agents = |id: &str| {
        let flow = template(id).unwrap();
        std::iter::once(&flow.graph)
            .chain(flow.swarms.values().map(|swarm| &swarm.graph))
            .flat_map(|graph| &graph.nodes)
            .filter(|node| node.kind.agent().is_some())
            .count()
    };
    assert_eq!(agents("flock"), 4);
    assert_eq!(agents("web-app-team"), 5);
    assert_eq!(agents("solo-reviewer"), 2);
    assert_eq!(agents("blank"), 1);
    assert_eq!(template("research-build").unwrap().swarms.len(), 2);
}

#[test]
fn the_flock_template_is_the_builtin_flow_as_your_own() {
    let flow = template("flock").unwrap();
    let builtin = crate::default_flow(&crate::default::bundled(), false);
    assert_eq!(flow.graph, builtin.graph);
    assert_eq!((flow.limits, flow.talk), (builtin.limits, builtin.talk));
    assert_eq!(flow.name, "Flock");
}

#[test]
fn solo_reviewer_retries_on_the_reviewers_verdict() {
    let flow = template("solo-reviewer").unwrap();
    let branch = flow.graph.node(&NodeId::new("n4")).unwrap();
    assert_eq!(
        branch.kind,
        NodeKind::Branch { condition: Condition::Field { path: "verdict".into(), equals: Json::from("approve") } }
    );
    let back = flow.graph.wires.iter().find(|wire| wire.retry.is_some()).unwrap();
    assert_eq!((back.from.node.as_str(), back.from.port.as_str(), back.to.node.as_str(), back.retry), ("n4", "no", "n2", Some(2)));
}
