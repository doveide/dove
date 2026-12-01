//! `cd <dir> && rest` as "run `rest` in `<dir>`".
//!
//! Models start many commands with a `cd`. Running the rest in that
//! directory directly works the same in every shell and accepts Windows
//! paths, which bash would mangle (`C:\x` loses its backslash).

/// The directory and the rest of `command` when it starts with a plain
/// `cd <dir> &&` or `cd <dir>;`. `backslash_escapes`: a backslash before a
/// character the shell treats specially escapes it (bash); otherwise it is
/// literal (PowerShell, and Windows paths in bash).
pub(crate) fn leading_cd(command: &str, backslash_escapes: bool) -> Option<(String, &str)> {
    let after = command.trim_start().strip_prefix("cd")?;
    if !after.starts_with([' ', '\t']) {
        return None;
    }
    let body = after.trim_start_matches([' ', '\t']);
    let mut dir = String::new();
    let mut chars = body.char_indices().peekable();
    let mut end = body.len();
    while let Some((at, c)) = chars.next() {
        match c {
            ' ' | '\t' | ';' | '&' | '|' | '\n' | '\r' | '<' | '>' => {
                end = at;
                break;
            }
            '$' | '`' | '(' | ')' => return None,
            '\'' => loop {
                match chars.next()? {
                    (_, '\'') => break,
                    (_, '$' | '`' | '(') => return None,
                    (_, inner) => dir.push(inner),
                }
            },
            '"' => loop {
                match chars.next()? {
                    (_, '"') => break,
                    (_, '$' | '`' | '(') => return None,
                    (_, '\\') if backslash_escapes => match chars.next_if(|(_, next)| matches!(next, '"' | '\\' | '$' | '`')) {
                        Some((_, escaped)) => dir.push(escaped),
                        None => dir.push('\\'),
                    },
                    (_, inner) => dir.push(inner),
                }
            },
            '\\' if backslash_escapes => match chars.next_if(|(_, next)| is_special(*next)) {
                Some((_, escaped)) => dir.push(escaped),
                None => dir.push('\\'),
            },
            c => dir.push(c),
        }
    }
    if dir.is_empty() {
        return None;
    }
    let tail = body[end..].trim_start_matches([' ', '\t']);
    let rest = if let Some(rest) = tail.strip_prefix("&&") {
        rest
    } else if let Some(rest) = tail.strip_prefix(';') {
        if rest.starts_with([';', '&']) {
            return None;
        }
        rest
    } else {
        return None;
    };
    let rest = rest.trim();
    (!rest.is_empty()).then_some((dir, rest))
}

/// Characters a backslash escapes outside quotes (others keep it, so
/// `C:\Users` survives).
fn is_special(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\'' | '"' | '\\' | '$' | '`' | ';' | '&' | '|' | '(' | ')' | '<' | '>' | '*' | '?' | '#' | '!')
}
