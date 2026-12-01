//! `astCondition`: ast-grep patterns over what an `edit`/`write` introduces,
//! in the language of the file it names.

use std::{borrow::Cow, path::Path};

use ast_grep_core::{
    Language, Pattern, PatternError,
    matcher::PatternBuilder,
    tree_sitter::{LanguageExt, StrDoc, TSLanguage},
};

/// The languages guards parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lang {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Go,
    C,
    Cpp,
    Bash,
}

impl Lang {
    /// The language of `path`, by extension.
    pub fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "rs" => Self::Rust,
            "ts" | "mts" | "cts" => Self::TypeScript,
            "tsx" => Self::Tsx,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "py" | "pyi" => Self::Python,
            "go" => Self::Go,
            "c" | "h" => Self::C,
            "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Self::Cpp,
            "sh" | "bash" => Self::Bash,
            _ => return None,
        })
    }

    pub(crate) fn ts(self) -> TSLanguage {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
            Self::C => tree_sitter_c::LANGUAGE.into(),
            Self::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            Self::Bash => tree_sitter_bash::LANGUAGE.into(),
        }
    }
}

impl Language for Lang {
    fn kind_to_id(&self, kind: &str) -> u16 {
        self.ts().id_for_node_kind(kind, true)
    }

    fn field_to_id(&self, field: &str) -> Option<u16> {
        self.ts().field_id_for_name(field).map(|id| id.get())
    }

    fn build_pattern(&self, builder: &PatternBuilder) -> Result<Pattern, PatternError> {
        builder.build(|src| StrDoc::try_new(src, *self))
    }

    /// Languages whose identifiers can't start with `$` read metavariables
    /// as `µ` (ast-grep's convention for them).
    fn expando_char(&self) -> char {
        match self {
            Self::Rust | Self::Python | Self::Go | Self::C | Self::Cpp | Self::Bash => 'µ',
            _ => '$',
        }
    }

    fn pre_process_pattern<'q>(&self, query: &'q str) -> Cow<'q, str> {
        let expando = self.expando_char();
        if expando == '$' {
            return Cow::Borrowed(query);
        }
        Cow::Owned(query.replace('$', &expando.to_string()))
    }
}

impl LanguageExt for Lang {
    fn get_ts_language(&self) -> TSLanguage {
        self.ts()
    }
}

/// The first of `patterns` found in `source`, with its byte range;
/// patterns that don't parse in `lang` are skipped (`errors` says why).
pub(crate) fn find(patterns: &[String], source: &str, lang: Lang, errors: &mut Vec<String>) -> Option<(usize, std::ops::Range<usize>)> {
    if source.trim().is_empty() {
        return None;
    }
    let root = lang.ast_grep(source);
    for (index, text) in patterns.iter().enumerate() {
        let pattern = match Pattern::try_new(text, lang) {
            Ok(pattern) => pattern,
            Err(error) => {
                errors.push(format!("ast pattern `{text}` doesn't parse as {lang:?}: {error}"));
                continue;
            },
        };
        if let Some(found) = root.root().find(&pattern) {
            return Some((index, found.range()));
        }
    }
    None
}
