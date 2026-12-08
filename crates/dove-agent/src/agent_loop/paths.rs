//! The files a call names while its arguments still stream in: a `write`
//! of a big file (or of several) takes a minute or more to arrive, and its
//! item says which file it is at ("Writing Camera.h") as soon as that
//! file's `"path"` has streamed, not once the whole content has.

/// Follows a call's arguments as they stream in, for each `"path"` value
/// once its string closes, wherever it is (`{"path": …}` or an item of
/// `"files"`). Looks at each byte once.
#[derive(Default)]
pub(super) struct PathScan {
    /// How much of the arguments has been looked at.
    scanned: usize,
    in_string: bool,
    escaped: bool,
    string_start: usize,
    /// The last string closed was the key `"path"`.
    after_key: bool,
    /// Its `:` came: the next string is its value.
    at_value: bool,
}

impl PathScan {
    /// The last `"path"` value that closed in `json` since the last look:
    /// `json` is everything that streamed so far.
    pub fn scan(&mut self, json: &str) -> Option<String> {
        let mut found = None;
        // Structural characters are ASCII: bytes are enough.
        let bytes = json.as_bytes();
        while self.scanned < bytes.len() {
            let at = self.scanned;
            let byte = bytes[at];
            self.scanned += 1;
            if self.in_string {
                if self.escaped {
                    self.escaped = false;
                } else if byte == b'\\' {
                    self.escaped = true;
                } else if byte == b'"' {
                    self.in_string = false;
                    let text = &json[self.string_start..=at];
                    if self.at_value {
                        self.at_value = false;
                        found = serde_json::from_str::<String>(text).ok().filter(|path| !path.trim().is_empty()).or(found);
                    } else {
                        self.after_key = text == "\"path\"";
                    }
                }
                continue;
            }
            match byte {
                b'"' => {
                    self.in_string = true;
                    self.string_start = at;
                },
                b':' => {
                    self.at_value = self.after_key;
                    self.after_key = false;
                },
                b' ' | b'\t' | b'\r' | b'\n' => {},
                _ => {
                    self.after_key = false;
                    self.at_value = false;
                },
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::PathScan;

    /// Feeds `json` in pieces of `size` bytes; the paths found, in order.
    fn paths(json: &str, size: usize) -> Vec<String> {
        let mut scan = PathScan::default();
        let mut found = Vec::new();
        let mut end = 0;
        while end < json.len() {
            end = (end + size).min(json.len());
            while !json.is_char_boundary(end) {
                end += 1;
            }
            found.extend(scan.scan(&json[..end]));
        }
        found
    }

    #[test]
    fn a_write_names_each_file_once_its_path_has_streamed() {
        let one = r#"{"path": "src/main.cpp", "content": "int main() { return 0; }"}"#;
        for size in [1, 3, 7, one.len()] {
            assert_eq!(paths(one, size), ["src/main.cpp"]);
        }
        // Several files: each as it comes; a "path" inside the content is
        // text, not a key.
        let files = r#"{"files":[{"path":"a.h","content":"\"path\": \"no.h\""},{"content":"x","path":"dir\\b.cpp"}]}"#;
        assert_eq!(paths(files, 4), ["a.h", "dir\\b.cpp"]);
        // A path still streaming names nothing yet.
        assert!(PathScan::default().scan(r#"{"path": "src/ma"#).is_none());
        // A key named otherwise, or a path that isn't a string, is no path.
        assert!(paths(r#"{"oldpath":"a","path":3,"x":"path"}"#, 2).is_empty());
    }
}
