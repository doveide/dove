//! `file://` URIs for paths and back.

use std::{
    path::{Path, PathBuf},
    str::FromStr as _,
};

use lsp_types::Uri;

/// The `file://` URI of an absolute `path`: `C:\src\a b.cpp` becomes
/// `file:///C:/src/a%20b.cpp`, `\\host\share\x` becomes `file://host/share/x`.
pub fn path_to_uri(path: &Path) -> Uri {
    let text = path.to_string_lossy();
    let (authority, path_part) = if dove_os::paths::DRIVES {
        let mut text = text.replace('\\', "/");
        if let Some(rest) = text.strip_prefix("//?/UNC/") {
            text = format!("//{rest}");
        } else if let Some(rest) = text.strip_prefix("//?/") {
            text = rest.to_owned();
        }
        if let Some(unc) = text.strip_prefix("//") {
            let (host, rest) = unc.split_once('/').unwrap_or((unc, ""));
            (host.to_owned(), format!("/{rest}"))
        } else if text.starts_with('/') {
            (String::new(), text)
        } else {
            (String::new(), format!("/{text}"))
        }
    } else {
        (String::new(), text.into_owned())
    };
    let mut uri = String::with_capacity(path_part.len() + 8 + authority.len());
    uri.push_str("file://");
    percent_encode(&authority, &mut uri);
    percent_encode(&path_part, &mut uri);
    Uri::from_str(&uri).unwrap_or_else(|_| Uri::from_str("file:///").expect("a valid URI"))
}

/// The path of a `file://` URI; `None` for any other scheme.
pub fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    let rest = strip_prefix_ignore_case(uri.as_str(), "file://")?;
    // Drop a query or fragment.
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (authority, path) = match rest.find('/') {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let path = percent_decode(path)?;
    let authority = percent_decode(authority)?;
    if dove_os::paths::DRIVES {
        let local = authority.is_empty() || authority.eq_ignore_ascii_case("localhost");
        let mut text = if local {
            // "/C:/src" (or "/c%3A/src", decoded above) is drive C.
            let bytes = path.as_bytes();
            if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
                path[1..].to_owned()
            } else {
                path
            }
        } else {
            format!("//{authority}{path}")
        };
        text = text.replace('/', "\\");
        Some(PathBuf::from(text))
    } else {
        Some(PathBuf::from(path))
    }
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

/// Characters kept as they are in a URI path: RFC 3986 unreserved
/// characters, sub-delimiters, `:`, `@` and `/`.
fn is_path_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&byte)
}

fn percent_encode(text: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &byte in text.as_bytes() {
        if is_path_char(byte) {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0xF) as usize] as char);
        }
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut ix = 0;
    while ix < bytes.len() {
        if bytes[ix] == b'%' {
            let hex = text.get(ix + 1..ix + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            ix += 3;
        } else {
            out.push(bytes[ix]);
            ix += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uri(text: &str) -> Uri {
        Uri::from_str(text).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths() {
        let path = Path::new(r"C:\Users\me\kestrel\src\a b#1.cpp");
        let encoded = path_to_uri(path);
        assert_eq!(encoded.as_str(), "file:///C:/Users/me/kestrel/src/a%20b%231.cpp");
        assert_eq!(uri_to_path(&encoded).unwrap(), path);
        // VS Code's spelling of the drive.
        assert_eq!(uri_to_path(&uri("file:///c%3A/src/x.rs")).unwrap(), Path::new(r"c:\src\x.rs"));
        let unc = Path::new(r"\\host\share\x.go");
        assert_eq!(path_to_uri(unc).as_str(), "file://host/share/x.go");
        assert_eq!(uri_to_path(&path_to_uri(unc)).unwrap(), unc);
        assert_eq!(path_to_uri(Path::new(r"\\?\C:\x.c")).as_str(), "file:///C:/x.c");
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_paths() {
        let path = Path::new("/home/me/a b/ü.rs");
        let encoded = path_to_uri(path);
        assert_eq!(encoded.as_str(), "file:///home/me/a%20b/%C3%BC.rs");
        assert_eq!(uri_to_path(&encoded).unwrap(), path);
    }

    #[test]
    fn other_schemes_and_bad_escapes() {
        assert!(uri_to_path(&uri("https://example.com/x")).is_none());
        assert!(uri_to_path(&uri("untitled:Untitled-1")).is_none());
        assert!(percent_decode("%zz").is_none());
        assert_eq!(percent_decode("a%2Fb").as_deref(), Some("a/b"));
    }
}
