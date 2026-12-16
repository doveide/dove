//! The parameter names of a library function, from the engine's own
//! prototype tables (Win32, the NT API and the C runtime for PE; libc and
//! POSIX for ELF and Mach-O): what the decompile names a call's arguments
//! by, for the assembly's argument comments (`; lpSecurityAttributes`).

use zword::decompile::protos::{self, Family};

use super::text;

/// The parameter names of `symbol` (an import's name, possibly decorated),
/// in order, for a binary of `format` (`PE`, `ELF`, `Mach-O`, any case);
/// none when the tables don't know it. An unnamed parameter is `""`.
pub fn parameter_names(format: &str, symbol: &str) -> Option<Vec<String>> {
    let family = match format.to_ascii_lowercase().replace('-', "").as_str() {
        "pe" => Family::Windows,
        "elf" | "macho" => Family::Posix,
        _ => return None,
    };
    let found = protos::lookup(family, None, symbol)?;
    Some(found.prototype.params().map(|param| param.name.map(text::label).unwrap_or_default()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_imports_name_their_parameters() {
        let names = parameter_names("PE", "CreateFileW").expect("CreateFileW is known");
        assert_eq!(
            names,
            [
                "lpFileName",
                "dwDesiredAccess",
                "dwShareMode",
                "lpSecurityAttributes",
                "dwCreationDisposition",
                "dwFlagsAndAttributes",
                "hTemplateFile"
            ]
        );
        assert_eq!(parameter_names("PE", "ReadFile").map(|names| names.len()), Some(5));
        assert!(parameter_names("ELF", "read").is_some_and(|names| names.len() == 3));
        assert_eq!(parameter_names("PE", "no_such_function_anywhere"), None);
        assert_eq!(parameter_names("raw", "CreateFileW"), None);
    }
}
