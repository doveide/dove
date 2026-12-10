//! The test merge of my version of a file against a teammate's, each against
//! its own base (dove-agent, `team/predict.rs`). Their versions come from
//! their dove.
#![no_main]

use std::collections::BTreeSet;

use arbitrary::Arbitrary;
use dove_agent::team::predict::{Region, conflicts};
use dove_diff::LineIndex;
use dove_fuzz::Text;
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
struct Input {
    my_base: Text,
    mine: Text,
    their_base: Text,
    theirs: Text,
}

fuzz_target!(|input: Input| {
    let (my_base, mine, their_base, theirs) =
        (input.my_base.render(), input.mine.render(), input.their_base.render(), input.theirs.render());
    let found = conflicts(&my_base, &mine, &their_base, &theirs);
    for region in &found {
        check(region, &mine, &theirs);
    }

    // Both sides making the same change is no conflict.
    assert_eq!(conflicts(&my_base, &mine, &my_base, &mine), Vec::new(), "the same change conflicts with itself");

    // From the same base, both doves see the same conflicts, mirrored.
    let ours = conflicts(&my_base, &mine, &my_base, &theirs);
    let mirrored = conflicts(&my_base, &theirs, &my_base, &mine);
    let seen: BTreeSet<_> = ours.iter().map(|r| (r.ours.start, r.ours.end, r.theirs.start, r.theirs.end)).collect();
    let seen_there: BTreeSet<_> = mirrored.iter().map(|r| (r.theirs.start, r.theirs.end, r.ours.start, r.ours.end)).collect();
    assert_eq!(seen, seen_there, "my dove and theirs see different conflicts:\nmine: {ours:?}\ntheirs: {mirrored:?}");
});

/// A region names lines that exist on each side, and its texts are those lines.
fn check(region: &Region, mine: &str, theirs: &str) {
    for (range, text, version) in [(&region.ours, &region.ours_text, mine), (&region.theirs, &region.theirs_text, theirs)] {
        let version = version.replace("\r\n", "\n");
        let lines = LineIndex::new(&version);
        assert!(range.start <= range.end && range.end <= lines.len(), "lines {range:?} of a {}-line version", lines.len());
        assert_eq!(&version[lines.span(range.clone())], text.as_str(), "the region's text isn't its lines");
    }
    assert_ne!(region.ours_text, region.theirs_text, "a region where both sides agree");
}
