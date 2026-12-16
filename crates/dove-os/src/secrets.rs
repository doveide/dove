//! What this OS calls the place keys are kept, for the words in the UI, and
//! a sign-in another app keeps where it can be read.

/// Whether the OS keyring keeps a secret for good without prompting across
/// updates and rebuilds:
/// - Windows: Credential Manager does.
/// - macOS: only Apple Developer ID–signed builds do. Self-signed releases,
///   `make install`, `cargo run`, and ad-hoc or unsigned builds are not
///   anchored to a trusted CA, so `securityd` prompts for the `login` keychain
///   password after every rebuild or update; those builds keep the master key
///   in a private `auth.key` beside `auth.db` instead.
/// - Linux: the keyring crate's store is the kernel's keyutils, gone at the
///   next boot, and many sessions lack a desktop Secret Service, so a key is
///   better kept in a private file.
pub fn keyring_keeps() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(target_os = "macos")]
    {
        macos::developer_id_signed()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

/// Where dove's saved keys are, in words that follow "Stored in": Windows
/// Credential Manager, the macOS Keychain (for Developer ID–signed builds),
/// and elsewhere the encrypted file in dove's settings folder (dove-llm keeps
/// the key to it in a file there: [`keyring_keeps`]).
pub fn keychain_label() -> String {
    if !keyring_keeps() {
        let folder = crate::paths::config_dir().map(|config| config.join("dove"));
        match folder {
            Some(folder) => format!("an encrypted file in {}", tilde(&folder)),
            None => "an encrypted file in dove's settings folder".to_owned(),
        }
    } else if cfg!(windows) {
        "Windows Credential Manager".to_owned()
    } else {
        "the macOS Keychain".to_owned()
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::{ffi::c_void, ptr, sync::OnceLock};

    use core_foundation::{
        base::{CFRelease, CFTypeRef, OSStatus, TCFType},
        string::{CFString, CFStringRef},
    };

    type SecCodeRef = *mut c_void;
    type SecRequirementRef = *mut c_void;
    type SecCSFlags = u32;

    const ERR_SEC_SUCCESS: OSStatus = 0;
    const K_SEC_CS_DEFAULT_FLAGS: SecCSFlags = 0;

    /// Apple Developer ID Application code requirement: chains to Apple's root
    /// CA (`anchor apple generic`) through the Developer ID Certification
    /// Authority intermediate (`1.2.840.113635.100.6.2.6`) and a Developer ID
    /// Application leaf certificate (`1.2.840.113635.100.6.1.13`). Self-signed,
    /// ad-hoc, and unsigned builds fail this check.
    const DEVELOPER_ID_REQUIREMENT: &str =
        "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13]";

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecCodeCopySelf(flags: SecCSFlags, self_code: *mut SecCodeRef) -> OSStatus;
        fn SecRequirementCreateWithString(text: CFStringRef, flags: SecCSFlags, requirement: *mut SecRequirementRef) -> OSStatus;
        fn SecCodeCheckValidity(code: SecCodeRef, flags: SecCSFlags, requirement: SecRequirementRef) -> OSStatus;
    }

    struct CfGuard(CFTypeRef);

    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned with a +1 retain count by a
                // CoreFoundation / Security Create or Copy function.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    pub(super) fn developer_id_signed() -> bool {
        static SIGNED: OnceLock<bool> = OnceLock::new();
        *SIGNED.get_or_init(check_self_developer_id)
    }

    pub(super) fn check_self_developer_id() -> bool {
        let mut self_code: SecCodeRef = ptr::null_mut();
        // SAFETY: `self_code` is a valid out-pointer; on success we own the
        // returned `SecCodeRef` and release it via `CfGuard`.
        let status = unsafe { SecCodeCopySelf(K_SEC_CS_DEFAULT_FLAGS, &raw mut self_code) };
        if status != ERR_SEC_SUCCESS || self_code.is_null() {
            return false;
        }
        let _code_guard = CfGuard(self_code.cast());

        let Some(req) = developer_id_requirement() else {
            return false;
        };
        // SAFETY: both `self_code` and `req.0` are valid non-null Security refs.
        let status = unsafe { SecCodeCheckValidity(self_code, K_SEC_CS_DEFAULT_FLAGS, req.0.cast_mut()) };
        status == ERR_SEC_SUCCESS
    }

    fn developer_id_requirement() -> Option<CfGuard> {
        let text = CFString::new(DEVELOPER_ID_REQUIREMENT);
        let mut req: SecRequirementRef = ptr::null_mut();
        // SAFETY: `text` is a valid `CFStringRef` and `req` is a valid
        // out-pointer; on success we own the returned `SecRequirementRef`.
        let status = unsafe { SecRequirementCreateWithString(text.as_concrete_TypeRef(), K_SEC_CS_DEFAULT_FLAGS, &raw mut req) };
        if status != ERR_SEC_SUCCESS || req.is_null() {
            return None;
        }
        Some(CfGuard(req.cast()))
    }

    #[cfg(test)]
    pub(super) fn developer_id_requirement_compiles() -> bool {
        developer_id_requirement().is_some()
    }
}

/// The value `key` app `app` keeps in its preferences, for picking up a
/// sign-in it already has: macOS' user defaults (`defaults read <app>
/// <key>`), `None` when unset. Elsewhere apps share no such store: `None`.
pub fn app_preference(app: &str, key: &str) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut command = std::process::Command::new("/usr/bin/defaults");
    command.args(["read", app, key]).stdin(std::process::Stdio::null());
    let output = crate::spawn::quiet(&mut command).output().ok()?;
    let value = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !value.is_empty() && value != "(null)").then_some(value)
}

/// `path` with the home folder written as `~`.
fn tilde(path: &std::path::Path) -> String {
    match crate::paths::home_dir().and_then(|home| path.strip_prefix(home).ok().map(std::path::Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.to_string_lossy()),
        None => path.to_string_lossy().into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_home_folder_is_written_as_a_tilde() {
        let Some(home) = crate::paths::home_dir() else { return };
        assert_eq!(
            tilde(&home.join(".config").join("dove")),
            format!("~/{}", std::path::Path::new(".config").join("dove").to_string_lossy())
        );
        let elsewhere = std::path::Path::new("/elsewhere/dove");
        assert_eq!(tilde(elsewhere), elsewhere.to_string_lossy());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn developer_id_requirement_compiles_and_rejects_test_binary() {
        assert!(macos::developer_id_requirement_compiles(), "Developer ID requirement syntax must compile");
        assert!(!macos::check_self_developer_id(), "cargo test binary is not Developer ID signed");
        assert!(!keyring_keeps());
        assert!(keychain_label().starts_with("an encrypted file in "));
    }

    #[cfg(windows)]
    #[test]
    fn windows_uses_credential_manager() {
        assert!(keyring_keeps());
        assert_eq!(keychain_label(), "Windows Credential Manager");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_uses_key_file() {
        assert!(!keyring_keeps());
        assert!(keychain_label().starts_with("an encrypted file in "));
    }
}
