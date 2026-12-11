//! Property-based quoting invariants for `dove-remote` (`#502`).

use dove_remote::host::sh_quote;
use proptest::prelude::*;

/// Generator covering ASCII alphanumerics, shell-safe symbols, shell
/// metacharacters (including literal `\`, `\n`, `\r`, `\t`, `'`, `"`, `#`,
/// `<`, `>`, `{`, `}`, `[`, `]`), and non-NUL Unicode characters.
fn shell_input() -> impl Strategy<Value = String> {
    const SPECIAL: &[char] = &[
        ' ', '\t', '\n', '\r', '\\', '\'', '"', '`', '$', '#', '<', '>', '{', '}', '[', ']', '!', '?', ';', '|', '&', '(', ')', '*', '~',
        '-', '_', '.', '/', ':', '@', '%', '+', '=', ',', 'é', 'λ', '中', '🦀', '—',
    ];
    let ch = prop_oneof![
        3 => prop::sample::select(SPECIAL),
        2 => proptest::char::ranges(std::borrow::Cow::Borrowed(&['a'..='z', 'A'..='Z', '0'..='9'])),
        1 => any::<char>().prop_filter("non-NUL for POSIX argv", |c| *c != '\0'),
    ];
    prop::collection::vec(ch, 0..40).prop_map(|chars| chars.into_iter().collect())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

    /// Cross-platform structural invariant: `sh_quote` either keeps a non-empty
    /// shell-safe word unchanged, or wraps the string in single quotes with no
    /// unescaped inner single quotes (`'\''` only).
    #[test]
    fn sh_quote_wraps_and_escapes_single_quotes(input in shell_input()) {
        let quoted = sh_quote(&input);
        if quoted.starts_with('\'') && quoted.ends_with('\'') && quoted.len() >= 2 {
            let inner = &quoted[1..quoted.len() - 1];
            prop_assert!(
                inner.split("'\\''").all(|seg| !seg.contains('\'')),
                "unescaped single quote inside {quoted:?} for input {input:?}"
            );
            let restored = inner.replace("'\\''", "'");
            prop_assert_eq!(restored, input);
        } else {
            prop_assert!(!input.is_empty());
            prop_assert_eq!(&quoted, &input);
            prop_assert!(input.chars().all(|ch| ch.is_ascii_alphanumeric() || "-_./=+,:@%".contains(ch)));
        }
    }

    /// On Unix, `sh_quote` also round-trips arbitrary printable, metacharacter,
    /// whitespace, and Unicode strings through `/bin/sh` byte-for-byte without
    /// expansion or splitting.
    #[cfg(unix)]
    #[test]
    fn sh_quote_roundtrips_through_posix_sh(input in shell_input()) {
        let quoted = sh_quote(&input);
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf '%s' {quoted}")])
            .output()
            .expect("spawn /bin/sh");
        prop_assert!(output.status.success());
        prop_assert_eq!(output.stdout, input.as_bytes());
    }
}
