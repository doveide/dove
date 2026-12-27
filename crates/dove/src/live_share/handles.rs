//! Handles: how agents name a teammate (`@alice`, `@alice/Flock`). Every
//! dove in a session works them out from the same people, so they match on
//! every side.

use std::collections::{BTreeMap, HashMap, HashSet};

/// The handle `name` gives on its own: its first word, lowercased, keeping
/// ASCII letters, digits and `-`.
fn base(name: &str) -> String {
    let first = name.split_whitespace().next().unwrap_or_default();
    let handle: String = first.chars().map(|c| c.to_ascii_lowercase()).filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let handle = handle.trim_matches('-');
    if handle.is_empty() { "teammate".to_owned() } else { handle.to_owned() }
}

/// The handle of each of `people` (`(id, name)`, everyone in the session,
/// this dove too), in their order.
///
/// Handles are guaranteed globally unique across `people` and invariant under
/// reordering: any colliding peers append `-` and an increasing lowercase
/// prefix of their peer id (starting at 4 characters and extending until every
/// handle in the session is unique, including against adversarial names like
/// `"alice-ab12"` or peers sharing a 4-character id prefix).
pub(crate) fn assign(people: &[(&str, &str)]) -> Vec<String> {
    let bases: Vec<String> = people.iter().map(|(_, name)| base(name)).collect();
    let ids: Vec<String> =
        people.iter().map(|(id, _)| id.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()).collect();
    let mut suffix_lens = vec![0usize; people.len()];
    let mut handles = bases.clone();

    loop {
        let mut counts: HashMap<&str, usize> = HashMap::with_capacity(handles.len());
        for handle in &handles {
            *counts.entry(handle.as_str()).or_default() += 1;
        }
        let mut collided = Vec::new();
        for (ix, handle) in handles.iter().enumerate() {
            if counts[handle.as_str()] > 1 {
                collided.push(ix);
            }
        }
        if collided.is_empty() {
            return handles;
        }
        let mut progressed = false;
        for &ix in &collided {
            let max_len = ids[ix].len();
            let next_len = if suffix_lens[ix] == 0 { 4.min(max_len) } else { (suffix_lens[ix] + 1).min(max_len) };
            if next_len > suffix_lens[ix] {
                suffix_lens[ix] = next_len;
                handles[ix] = format!("{}-{}", bases[ix], &ids[ix][..next_len]);
                progressed = true;
            }
        }
        if !progressed {
            // Every colliding entry has exhausted its id characters; break ties
            // deterministically and order-independently by `(id, name)`.
            let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for &ix in &collided {
                groups.entry(handles[ix].clone()).or_default().push(ix);
            }
            let mut used: HashSet<String> = handles.iter().cloned().collect();
            for (handle, mut members) in groups {
                members.sort_by(|&a, &b| (people[a].0, people[a].1).cmp(&(people[b].0, people[b].1)));
                for ix in members.into_iter().skip(1) {
                    let mut n = 2usize;
                    let candidate = loop {
                        let candidate = format!("{handle}-{n}");
                        if used.insert(candidate.clone()) {
                            break candidate;
                        }
                        n += 1;
                    };
                    handles[ix] = candidate;
                }
            }
            return handles;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_name_lowercased_keeping_letters_digits_and_dashes() {
        assert_eq!(assign(&[("a1", "Alice Martin")]), ["alice"]);
        assert_eq!(assign(&[("a1", "  Jean-Luc Picard ")]), ["jean-luc"]);
        assert_eq!(assign(&[("a1", "R2D2")]), ["r2d2"]);
        assert_eq!(assign(&[("a1", "O'Brien")]), ["obrien"]);
        assert_eq!(assign(&[("a1", "José")]), ["jos"]);
        // Nothing usable: still a handle.
        assert_eq!(assign(&[("a1", "李雷")]), ["teammate"]);
        assert_eq!(assign(&[("a1", "")]), ["teammate"]);
    }

    #[test]
    fn people_sharing_a_handle_both_get_their_ids_start() {
        let people = [("AB12cdef", "Alice Martin"), ("ff00aa", "Bob"), ("9z8y7x", "alice cooper")];
        assert_eq!(assign(&people), ["alice-ab12", "bob", "alice-9z8y"]);
    }

    #[test]
    fn every_dove_gets_the_same_handles_whatever_the_order() {
        let host = [("h0h0", "Hana"), ("a1a1", "Alice"), ("a2a2", "Alice B")];
        let guest = [("a2a2", "Alice B"), ("h0h0", "Hana"), ("a1a1", "Alice")];
        let of = |people: &[(&str, &str)], id: &str| {
            let handles = assign(people);
            handles[people.iter().position(|(person, _)| *person == id).unwrap()].clone()
        };
        for id in ["h0h0", "a1a1", "a2a2"] {
            assert_eq!(of(&host, id), of(&guest, id));
        }
        assert_eq!(of(&host, "a1a1"), "alice-a1a1");
        assert_eq!(of(&host, "h0h0"), "hana");
    }

    #[test]
    fn a_clash_resolves_when_one_leaves() {
        assert_eq!(assign(&[("a1a1", "Alice"), ("a2a2", "Alice")]), ["alice-a1a1", "alice-a2a2"]);
        assert_eq!(assign(&[("a1a1", "Alice")]), ["alice"]);
    }

    #[test]
    fn adversarial_peer_name_matching_disambiguated_handle_stays_unique() {
        let people = [("ab12ffff", "Alice"), ("cd34eeee", "Alice"), ("99990000", "alice-ab12")];
        let handles = assign(&people);
        let unique: HashSet<&String> = handles.iter().collect();
        assert_eq!(unique.len(), 3, "expected 3 unique handles, got {handles:?}");
        assert_eq!(handles, ["alice-ab12f", "alice-cd34", "alice-ab12-9999"]);

        // Order-independent across permutations.
        let reversed = [people[2], people[1], people[0]];
        let rev_handles = assign(&reversed);
        assert_eq!(rev_handles, ["alice-ab12-9999", "alice-cd34", "alice-ab12f"]);
    }

    #[test]
    fn peers_sharing_four_hex_prefix_extend_until_unique() {
        let people = [("ab120001", "Alice"), ("ab120002", "Alice")];
        let handles = assign(&people);
        assert_eq!(handles, ["alice-ab120001", "alice-ab120002"]);

        // Also unique when a third peer adversarially claims an intermediate prefix.
        let chain = [("ab120001", "Alice"), ("ab129999", "Alice"), ("11112222", "alice-ab120")];
        let handles = assign(&chain);
        let unique: HashSet<&String> = handles.iter().collect();
        assert_eq!(unique.len(), 3, "expected 3 unique handles, got {handles:?}");
        assert_eq!(handles, ["alice-ab1200", "alice-ab129", "alice-ab120-1111"]);
    }

    #[test]
    fn exhausted_or_empty_ids_still_produce_unique_handles() {
        let people = [("", "Alice"), ("", "Alice"), ("1234", "alice-2")];
        let handles = assign(&people);
        let unique: HashSet<&String> = handles.iter().collect();
        assert_eq!(unique.len(), 3, "expected 3 unique handles, got {handles:?}");
    }
}
