//! The team guard's bookkeeping (Live Share): which overlaps with a
//! teammate's change the agent was told about, and which it has since
//! coordinated on with the teammate's agent, by `message` or `ask_agent`.
//! A coordinated overlap stays quiet until the teammate's version of the
//! file changes.

use std::{collections::HashMap, fmt::Write as _};

use dove_agent_model::Detector;

use super::behaviour::Sighting;
use crate::team::{predict::Region, state::Overlap};

/// Lines of each side a correction quotes, at most.
const QUOTED_LINES: usize = 20;
/// Regions a correction shows, at most.
const SHOWN_REGIONS: usize = 3;

#[derive(Debug, Default)]
pub(crate) struct Coordination {
    /// Overlaps the agent was told about, by key: the teammate's handle and
    /// their version of the file.
    told: HashMap<String, (String, u64)>,
    /// Overlaps it coordinated on, by key: the teammate's version it
    /// coordinated about.
    done: HashMap<String, u64>,
}

impl Coordination {
    /// The sighting of `overlap` for call `call` (`deleting`: the call
    /// deletes the file); `None` when the agent already coordinated on this
    /// version of the teammate's file.
    pub fn sighting(&mut self, overlap: &Overlap, call: &str, deleting: bool) -> Option<Sighting> {
        let key = format!("{}|{}", overlap.path, overlap.person.id);
        if self.done.get(&key) == Some(&overlap.their_hash) {
            return None;
        }
        self.done.remove(&key);
        self.told.insert(key.clone(), (overlap.person.handle.clone(), overlap.their_hash));
        Some(Sighting {
            detector: Detector::TeamOverlap,
            key,
            count: 1,
            detail: correction(overlap, deleting),
            call: Some(call.to_owned()),
        })
    }

    /// A `message` or `ask_agent` to `to` went out: the overlaps with every
    /// teammate it names are coordinated. A bare word names a teammate when
    /// it is the handle of one the agent was told about (the bus delivers
    /// `alice` to Alice's lead).
    pub fn sent(&mut self, to: &str) {
        let named = handles(to);
        if named.is_empty() {
            return;
        }
        let done = &mut self.done;
        self.told.retain(|key, (handle, hash)| {
            if named.iter().any(|named| named.eq_ignore_ascii_case(handle)) {
                done.insert(key.clone(), *hash);
                return false;
            }
            true
        });
    }

    /// The user let the overlap `key` go (Continue on a pause).
    pub fn allow(&mut self, key: &str) {
        if let Some((_, hash)) = self.told.remove(key) {
            self.done.insert(key.to_owned(), hash);
        }
    }
}

/// The teammates a `to` may name: `@alice`, `@alice/Flock`, `alice/Flock`,
/// or a bare `alice`; several apart by commas or spaces.
fn handles(to: &str) -> Vec<&str> {
    to.split(|ch: char| ch == ',' || ch == ';' || ch.is_whitespace())
        .map(|part| {
            let part = part.strip_prefix('@').unwrap_or(part);
            part.split('/').next().unwrap_or(part)
        })
        .filter(|handle| !handle.is_empty())
        .collect()
}

/// The correction: whose change, where, both sides' lines, and what to do.
pub(crate) fn correction(overlap: &Overlap, deleting: bool) -> String {
    let person = &overlap.person;
    let target = match &overlap.agent {
        Some(agent) => format!("@{}/{agent}", person.handle),
        None => format!("@{}", person.handle),
    };
    let theirs = match (&overlap.agent, &overlap.task) {
        (Some(_), Some(task)) => format!(" (their agent {target}, working on \"{}\")", one_line(task)),
        (Some(_), None) => format!(" (their agent {target})"),
        (None, _) => String::new(),
    };
    let mut text = format!("Live Share: this edit to {} would conflict with {}'s work{theirs}.", overlap.path, person.name);
    if overlap.regions.is_empty() {
        let why = if overlap.their_hash == 0 {
            "they deleted it"
        } else if deleting {
            "you'd delete it"
        } else {
            "it can't be compared line by line"
        };
        let _ = writeln!(text, " They changed this file too ({why}).");
        let _ = write!(
            text,
            "Agree with {target} before changing this file: ask_agent what they're doing with it and say what you need, \
             then make the change you agreed on. Once you've asked (in a step before the edit), the edit goes through."
        );
        return text;
    }
    for region in overlap.regions.iter().take(SHOWN_REGIONS) {
        let _ = write!(
            text,
            "\nYou both change {}:\ntheirs:\n{}yours would be:\n{}",
            lines(region),
            quoted(&region.theirs_text),
            quoted(&region.ours_text)
        );
    }
    if overlap.regions.len() > SHOWN_REGIONS {
        let _ = writeln!(text, "…and {} more places.", overlap.regions.len() - SHOWN_REGIONS);
    }
    let _ = write!(
        text,
        "Agree with {target} before changing these lines: ask_agent what they're doing there and say what you need, \
         then make the change you agreed on (one of you makes it, or combine both). Once you've asked (in a step before \
         the edit), the edit goes through."
    );
    text
}

/// "lines 40–52" of my version, "line 7", or where lines would go.
fn lines(region: &Region) -> String {
    let range = &region.ours;
    match range.len() {
        0 => format!("the lines at line {}", range.start + 1),
        1 => format!("line {}", range.start + 1),
        _ => format!("lines {}–{}", range.start + 1, range.end),
    }
}

/// `text`'s lines, at most [`QUOTED_LINES`], each ending in a newline.
fn quoted(text: &str) -> String {
    if text.is_empty() {
        return "(none)\n".into();
    }
    let all: Vec<&str> = text.lines().collect();
    let mut out: String = all.iter().take(QUOTED_LINES).map(|line| format!("{line}\n")).collect();
    if all.len() > QUOTED_LINES {
        let _ = writeln!(out, "… {} more lines", all.len() - QUOTED_LINES);
    }
    out
}

fn one_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(100).collect();
    if short.len() < text.trim_end().len() {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team::state::Person;

    fn overlap(hash: u64) -> Overlap {
        Overlap {
            path: "src/api.rs".into(),
            person: Person { id: "peer-1".into(), name: "Alice".into(), handle: "alice".into() },
            agent: Some("Flock".into()),
            task: Some("add CSV import".into()),
            regions: vec![Region { ours: 39..52, theirs: 40..41, ours_text: "mine\n".into(), theirs_text: "theirs\n".into() }],
            their_hash: hash,
        }
    }

    #[test]
    fn the_correction_names_the_teammate_their_agent_and_both_sides() {
        let text = correction(&overlap(7), false);
        assert!(text.starts_with("Live Share: this edit to src/api.rs would conflict with Alice's work (their agent @alice/Flock, working on \"add CSV import\")."), "{text}");
        assert!(text.contains("You both change lines 40–52:\ntheirs:\ntheirs\nyours would be:\nmine\n"), "{text}");
        assert!(text.contains("Agree with @alice/Flock before changing these lines"), "{text}");
        let whole = correction(&Overlap { regions: Vec::new(), their_hash: 0, agent: None, ..overlap(0) }, false);
        assert!(whole.contains("would conflict with Alice's work. They changed this file too (they deleted it)"), "{whole}");
        assert!(whole.contains("Agree with @alice before"), "{whole}");
    }

    #[test]
    fn asking_the_teammate_coordinates_until_their_version_changes() {
        let mut book = Coordination::default();
        assert!(book.sighting(&overlap(7), "call-1", false).is_some());
        // Someone else asked: still told.
        book.sent("@bob/Flock");
        book.sent("Worker1");
        assert!(book.sighting(&overlap(7), "call-2", false).is_some());
        // Any of Alice's agents, or Alice, named among others.
        book.sent("Worker1, @Alice/Worker2");
        assert_eq!(book.sighting(&overlap(7), "call-3", false), None);
        // Her version changed: told again, until asked again.
        let again = book.sighting(&overlap(8), "call-4", false).expect("told again");
        assert_eq!((again.key.as_str(), again.call.as_deref()), ("src/api.rs|peer-1", Some("call-4")));
        book.sent("@alice");
        assert_eq!(book.sighting(&overlap(8), "call-5", false), None);
    }

    #[test]
    fn the_user_letting_it_go_coordinates_it() {
        let mut book = Coordination::default();
        let seen = book.sighting(&overlap(7), "call-1", false).expect("told");
        book.allow(&seen.key);
        assert_eq!(book.sighting(&overlap(7), "call-2", false), None);
    }

    #[test]
    fn handles_in_a_recipient_list() {
        assert_eq!(handles("@alice/Flock, @bob; carol/Worker1 Worker2 @parent"), ["alice", "bob", "carol", "Worker2", "parent"]);
    }

    #[test]
    fn a_bare_handle_names_the_teammate_told_about() {
        let mut book = Coordination::default();
        assert!(book.sighting(&overlap(7), "call-1", false).is_some());
        // A bare word that is no told teammate's handle coordinates nothing.
        book.sent("Worker1");
        assert!(book.sighting(&overlap(7), "call-2", false).is_some());
        // `alice` (any case) reaches Alice's lead.
        book.sent("Alice");
        assert_eq!(book.sighting(&overlap(7), "call-3", false), None);
    }
}
