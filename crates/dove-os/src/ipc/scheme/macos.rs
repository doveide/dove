//! The bundle's `Info.plist` declares the scheme; the system hands its URLs
//! to the running app as open-URL events, which dove passes to [`deliver`].

use std::{
    collections::VecDeque,
    ffi::{OsStr, OsString},
    sync::{Mutex, PoisonError},
};

use super::scheme_of;
use crate::{Error, Result};

/// The waiting receiver's scheme and the URLs that came for it.
static WAITING: Mutex<Option<(String, VecDeque<String>)>> = Mutex::new(None);

/// URLs come as events, never as a launch argument.
pub fn relay_if_asked(_arg: &OsStr, _rest: impl Iterator<Item = OsString>) -> bool {
    false
}

pub fn deliver(url: &str) -> bool {
    let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
    match (waiting.as_mut(), scheme_of(url)) {
        (Some((scheme, urls)), Some(of)) if scheme.eq_ignore_ascii_case(of) => {
            urls.push_back(url.to_owned());
            true
        },
        _ => false,
    }
}

/// Inside `dove.app`: only a bundle's `Info.plist` can declare the scheme.
fn in_bundle() -> bool {
    std::env::current_exe().is_ok_and(|exe| {
        exe.parent().is_some_and(|dir| dir.ends_with("Contents/MacOS"))
            && exe.ancestors().any(|dir| dir.extension().is_some_and(|ext| ext == "app"))
    })
}

pub struct Receiver;

impl Receiver {
    pub fn start(scheme: &str) -> Result<Option<Self>> {
        if !in_bundle() {
            return Ok(None);
        }
        let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting.is_some() {
            return Err(Error::Os("another dove login is already waiting for its callback".into()));
        }
        *waiting = Some((scheme.to_owned(), VecDeque::new()));
        Ok(Some(Self))
    }

    pub fn take(&self) -> Option<String> {
        WAITING.lock().unwrap_or_else(PoisonError::into_inner).as_mut()?.1.pop_front()
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        *WAITING.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_reach_the_receiver_of_their_scheme() {
        assert!(!deliver("zcode://cb?code=1"));
        *WAITING.lock().unwrap() = Some(("zcode".into(), VecDeque::new()));
        let receiver = Receiver;
        assert!(!deliver("vscode://cb"));
        assert!(deliver("ZCODE://cb?code=2"));
        assert_eq!(receiver.take().as_deref(), Some("ZCODE://cb?code=2"));
        assert_eq!(receiver.take(), None);
        drop(receiver);
        assert!(!deliver("zcode://cb?code=3"));
    }
}
