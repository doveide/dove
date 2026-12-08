//! The macOS side of [`super::Permissions`]: where each permission stands
//! and macOS's own prompt for the ones that have one.
//!
//! The completion handlers run on threads of the system's; they send their
//! answer over a channel the awaiting task (on the main thread) reads.

use std::{fs::File, io::ErrorKind, path::PathBuf, ptr::NonNull};

use block2::RcBlock;
use objc2::{class, msg_send, rc::Retained, runtime::Bool};
use objc2_foundation::{NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNNotificationSettings, UNUserNotificationCenter,
};

use super::model::{Permission, Status};

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    /// `AVMediaTypeAudio`, the microphone's media type.
    static AVMediaTypeAudio: &'static NSString;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    /// A `Boolean` (an unsigned char).
    fn AXIsProcessTrusted() -> u8;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
}

/// `AVAuthorizationStatus`.
const AV_NOT_DETERMINED: isize = 0;
const AV_RESTRICTED: isize = 1;
const AV_DENIED: isize = 2;
const AV_AUTHORIZED: isize = 3;

/// dove's bundle id: `io.github.doveide.dove`, the dev bundle's
/// `io.github.doveide.dove.dev`, none outside a bundle (tests, a bare
/// binary).
pub fn bundle_id() -> Option<String> {
    NSBundle::mainBundle().bundleIdentifier().map(|id| id.to_string())
}

/// Where `permission` stands now.
pub async fn status(permission: Permission) -> Status {
    match permission {
        Permission::Notifications => notifications().await,
        Permission::Microphone => microphone(),
        Permission::FullDiskAccess => full_disk_access(),
        // macOS gives apps no way to read it.
        Permission::DeveloperTools => Status::Unknown,
        // SAFETY: takes nothing and only reads this process's trust.
        Permission::Accessibility => granted_or_not(unsafe { AXIsProcessTrusted() } != 0),
        // SAFETY: as above; the preflight never prompts.
        Permission::ScreenRecording => granted_or_not(unsafe { CGPreflightScreenCaptureAccess() }),
    }
}

/// Show macOS's prompt for `permission`, done once it is answered. Nothing
/// for a permission without a prompt.
pub async fn ask(permission: Permission) {
    let (sender, answered) = smol::channel::bounded::<()>(1);
    match permission {
        Permission::Notifications => {
            let Some(center) = center() else { return };
            let completion = RcBlock::new(move |_granted: Bool, _error: *mut NSError| {
                let _ = sender.try_send(());
            });
            center.requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &completion,
            );
        }
        Permission::Microphone => {
            let completion = RcBlock::new(move |_granted: Bool| {
                let _ = sender.try_send(());
            });
            // SAFETY: `requestAccessForMediaType:completionHandler:` takes a
            // media type and a block of `void (^)(BOOL)`; the block is
            // copied by the callee.
            let () = unsafe {
                msg_send![class!(AVCaptureDevice), requestAccessForMediaType: AVMediaTypeAudio, completionHandler: &*completion]
            };
        }
        _ => return,
    }
    let _ = answered.recv().await;
}

/// The notification center, or none outside an app bundle: there
/// `UNUserNotificationCenter` raises "bundleProxyForCurrentProcess is nil"
/// and aborts the process, so it is never touched (the guard gpui's
/// `NotificationCenter::new` uses).
fn center() -> Option<Retained<UNUserNotificationCenter>> {
    bundle_id()?;
    Some(UNUserNotificationCenter::currentNotificationCenter())
}

async fn notifications() -> Status {
    let (sender, settings) = smol::channel::bounded(1);
    {
        let Some(center) = center() else { return Status::Unknown };
        let completion = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // SAFETY: the settings object is valid for the call.
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            let _ = sender.try_send(status);
        });
        center.getNotificationSettingsWithCompletionHandler(&completion);
    }
    match settings.recv().await {
        Ok(UNAuthorizationStatus::NotDetermined) => Status::NotAsked,
        Ok(UNAuthorizationStatus::Denied) => Status::Denied,
        Ok(UNAuthorizationStatus::Authorized | UNAuthorizationStatus::Provisional | UNAuthorizationStatus::Ephemeral) => {
            Status::Granted
        }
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

/// Full Disk Access has no API: whether files only an app with it may open
/// open for reading. Nothing is read. Not every Mac has every file (the
/// per-user TCC database is gone on recent macOS, Safari may never have
/// run), so several are tried: one that opens means on, one that is
/// refused with none opening means off, and none found means unknown.
fn full_disk_access() -> Status {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut files = vec![PathBuf::from("/Library/Application Support/com.apple.TCC/TCC.db")];
    let mut folders = Vec::new();
    if let Some(home) = home {
        files.push(home.join("Library/Safari/Bookmarks.plist"));
        folders.push(home.join("Library/Containers/com.apple.stocks"));
    }
    let opened = files
        .iter()
        .map(|file| File::open(file).map(drop))
        .chain(folders.iter().map(|folder| std::fs::read_dir(folder).map(drop)));
    let mut refused = false;
    for result in opened {
        match result {
            Ok(()) => return Status::Granted,
            // EPERM and EACCES; not switched on can't be told from switched off.
            Err(err) if err.kind() == ErrorKind::PermissionDenied => refused = true,
            Err(_) => {}
        }
    }
    if refused { Status::NotAsked } else { Status::Unknown }
}

/// A permission macOS answers with yes or no: no can't be told from never
/// asked.
fn granted_or_not(granted: bool) -> Status {
    if granted { Status::Granted } else { Status::NotAsked }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests run outside an app bundle: the notification check must answer
    /// Unknown without touching `UNUserNotificationCenter`, which would
    /// abort the test binary.
    #[test]
    fn outside_a_bundle_notifications_are_unknown_and_nothing_aborts() {
        assert_eq!(bundle_id(), None);
        assert_eq!(smol::block_on(status(Permission::Notifications)), Status::Unknown);
        smol::block_on(ask(Permission::Notifications));
    }
}
