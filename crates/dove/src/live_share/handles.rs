//! Handles: how agents name a teammate (`@alice`, `@alice/Flock`). Every
//! dove in a session works them out from the same people, so they match on
//! every side.

/// The handle `name` gives on its own: its first word, lowercased, keeping
/// ASCII letters, digits and `-`.
fn base(name: &str) -> String {
    let first = name.split_whitespace().next().unwrap_or_default();
    let handle: String = first
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    let handle = handle.trim_matches('-');
    if handle.is_empty() { "teammate".to_owned() } else { handle.to_owned() }
}

/// The handle of each of `people` (`(id, name)`, everyone in the session,
/// this dove too), in their order. People whose names give the same handle
/// each get `-` and the first four characters of their id.
pub(crate) fn assign(people: &[(&str, &str)]) -> Vec<String> {
    let bases: Vec<String> = people.iter().map(|(_, name)| base(name)).collect();
    bases
        .iter()
        .zip(people)
        .map(|(handle, (id, _))| {
            if bases.iter().filter(|other| *other == handle).count() > 1 {
                let short: String = id.chars().take(4).collect::<String>().to_ascii_lowercase();
                format!("{handle}-{short}")
            } else {
                handle.clone()
            }
        })
        .collect()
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
}
