//! macOS: Notifications (`UNUserNotificationCenter`), the microphone
//! (`AVCaptureDevice`), Accessibility (`AXIsProcessTrusted`), Screen
//! Recording (`CGPreflightScreenCaptureAccess`), and Full Disk Access, which
//! has no API: whether files only an app with it may open, open.
//!
//! The completion handlers run on the system's threads.

use std::{fs::File, io::ErrorKind, path::PathBuf, process::Command, ptr::NonNull, sync::mpsc, time::Duration};

use block2::RcBlock;
use core_foundation::{base::TCFType, boolean::CFBoolean, dictionary::CFDictionary, string::CFString};
use objc2::{class, msg_send, runtime::Bool};
use objc2_foundation::{NSBundle, NSError, NSString};
use objc2_user_notifications::{UNAuthorizationOptions, UNAuthorizationStatus, UNNotificationSettings, UNUserNotificationCenter};

use super::{Permission, Status};

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    /// `AVMediaTypeAudio`, the microphone's media type.
    static AVMediaTypeAudio: &'static NSString;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: core_foundation::dictionary::CFDictionaryRef) -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

/// `AVAuthorizationStatus`.
const AV_NOT_DETERMINED: isize = 0;
const AV_RESTRICTED: isize = 1;
const AV_DENIED: isize = 2;
const AV_AUTHORIZED: isize = 3;

/// How long the notification check waits for the system's answer.
const NOTIFICATIONS_ANSWER: Duration = Duration::from_secs(2);

pub fn bundle_id() -> Option<String> {
    NSBundle::mainBundle().bundleIdentifier().map(|id| id.to_string())
}

pub fn status(permission: Permission) -> Status {
    match permission {
        Permission::Notifications => notifications(),
        Permission::Microphone => microphone(),
        // SAFETY: takes nothing and reads this process's trust; never prompts.
        Permission::Accessibility => yes_or_no(unsafe { AXIsProcessTrusted() }),
        // SAFETY: as above.
        Permission::ScreenRecording => yes_or_no(unsafe { CGPreflightScreenCaptureAccess() }),
        Permission::FullDiskAccess => full_disk_access(),
        // macOS gives apps no way to read it.
        Permission::DeveloperTools => Status::Unknown,
    }
}

pub fn ask(permission: Permission, done: Box<dyn FnOnce() + Send>) {
    match permission {
        // Outside an app bundle the centre aborts the process (see
        // `crate::notify::supported`): nothing to ask then.
        Permission::Notifications if crate::notify::supported() => {
            let done = std::sync::Mutex::new(Some(done));
            let answered = RcBlock::new(move |_granted: Bool, _error: *mut NSError| {
                if let Some(done) = done.lock().ok().and_then(|mut done| done.take()) {
                    done();
                }
            });
            UNUserNotificationCenter::currentNotificationCenter().requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &answered,
            );
        }
        Permission::Microphone => {
            let done = std::sync::Mutex::new(Some(done));
            let answered = RcBlock::new(move |_granted: Bool| {
                if let Some(done) = done.lock().ok().and_then(|mut done| done.take()) {
                    done();
                }
            });
            // SAFETY: `requestAccessForMediaType:completionHandler:` takes a
            // media type and a `void (^)(BOOL)` block, which it copies.
            let () =
                unsafe { msg_send![class!(AVCaptureDevice), requestAccessForMediaType: AVMediaTypeAudio, completionHandler: &*answered] };
        }
        // On a thread of their own: clearing the old entry runs a command.
        Permission::Accessibility => {
            std::thread::spawn(move || {
                forget_other_build(permission);
                let key = CFString::from_static_string("AXTrustedCheckOptionPrompt");
                let options = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFBoolean::true_value().as_CFType())]);
                // SAFETY: a valid options dictionary; shows the system's dialog
                // (and lists dove in System Settings) when not trusted yet.
                unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
                done();
            });
        }
        Permission::ScreenRecording => {
            std::thread::spawn(move || {
                forget_other_build(permission);
                // SAFETY: takes nothing; prompts the first time only.
                unsafe { CGRequestScreenCaptureAccess() };
                done();
            });
        }
        _ => done(),
    }
}

/// Clear dove's entry for `permission` when it isn't granted. macOS keeps an
/// entry for the build it was given to, by code signature: one left by a
/// build signed differently looks switched on in System Settings, refuses
/// this build, and stays in the way of a new answer. Nothing tells such an
/// entry from a refusal, so call this only when the user asks to allow it.
fn forget_other_build(permission: Permission) {
    let (Some(service), Some(bundle)) = (tcc_service(permission), bundle_id()) else {
        return;
    };
    if status(permission) == Status::Granted {
        return;
    }
    match Command::new("/usr/bin/tccutil").args(["reset", service, &bundle]).output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => eprintln!("dove: tccutil reset {service}: {}", String::from_utf8_lossy(&output.stderr).trim()),
        Err(err) => eprintln!("dove: tccutil reset {service}: {err}"),
    }
}

/// What `tccutil` calls a permission whose old entry Allow clears: those
/// that can't tell an entry of another build from never asked.
fn tcc_service(permission: Permission) -> Option<&'static str> {
    match permission {
        Permission::Accessibility => Some("Accessibility"),
        Permission::ScreenRecording => Some("ScreenCapture"),
        _ => None,
    }
}

fn notifications() -> Status {
    if !crate::notify::supported() {
        return Status::Unknown;
    }
    let (sender, answer) = mpsc::sync_channel(1);
    let read = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
        // SAFETY: the framework hands valid settings for the call.
        let _ = sender.try_send(unsafe { settings.as_ref() }.authorizationStatus());
    });
    UNUserNotificationCenter::currentNotificationCenter().getNotificationSettingsWithCompletionHandler(&read);
    match answer.recv_timeout(NOTIFICATIONS_ANSWER) {
        Ok(UNAuthorizationStatus::NotDetermined) => Status::NotAsked,
        Ok(UNAuthorizationStatus::Denied) => Status::Denied,
        Ok(UNAuthorizationStatus::Authorized | UNAuthorizationStatus::Provisional | UNAuthorizationStatus::Ephemeral) => Status::Granted,
        _ => Status::Unknown,
    }
}

fn microphone() -> Status {
    // SAFETY: `authorizationStatusForMediaType:` takes a media type and
    // returns an `AVAuthorizationStatus` (an NSInteger); it never prompts.
    let status: isize = unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: AVMediaTypeAudio] };
    match status {
        AV_NOT_DETERMINED => Status::NotAsked,
        AV_RESTRICTED | AV_DENIED => Status::Denied,
        AV_AUTHORIZED => Status::Granted,
        _ => Status::Unknown,
    }
}

/// Opens (nothing is read) files only an app with Full Disk Access may
/// open. Not every Mac has every one (Safari may never have run), so
/// several are tried: one that opens means on, one refused with none
/// opening means off, none there means unknown.
fn full_disk_access() -> Status {
    let mut files = vec![PathBuf::from("/Library/Application Support/com.apple.TCC/TCC.db")];
    let mut folders = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        files.push(home.join("Library/Safari/Bookmarks.plist"));
        folders.push(home.join("Library/Containers/com.apple.stocks"));
    }
    let opened =
        files.iter().map(|file| File::open(file).map(drop)).chain(folders.iter().map(|folder| std::fs::read_dir(folder).map(drop)));
    let mut refused = false;
    for result in opened {
        match result {
            Ok(()) => return Status::Granted,
            Err(err) if err.kind() == ErrorKind::PermissionDenied => refused = true,
            Err(_) => {}
        }
    }
    if refused { Status::NotAsked } else { Status::Unknown }
}

/// A check that answers only yes or no: no can't be told from never asked.
fn yes_or_no(granted: bool) -> Status {
    if granted { Status::Granted } else { Status::NotAsked }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_clears_only_the_entries_that_cannot_tell_a_refusal() {
        assert_eq!(tcc_service(Permission::Accessibility), Some("Accessibility"));
        assert_eq!(tcc_service(Permission::ScreenRecording), Some("ScreenCapture"));
        for permission in Permission::ALL {
            assert_eq!(tcc_service(permission).is_some(), permission.has_prompt() && !permission.tells_refused(), "{permission:?}");
        }
    }
}
