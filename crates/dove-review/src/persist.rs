//! Saving a review with its session.
//!
//! The saved form is JSON with a `version` number beside the review's
//! fields. A reader accepts the versions it knows and refuses the rest with
//! the number it found, so a newer dove's sessions are not misread by an
//! older one.

use std::fmt;

use serde::Serialize;

use crate::review::Review;

/// The version of the saved form this build writes.
pub const FORMAT_VERSION: u32 = 1;

/// Why a saved review could not be read.
#[derive(Debug)]
pub enum LoadError {
    /// The text is not JSON, or not a review.
    Json(serde_json::Error),
    /// The review was saved in a version this build does not read.
    Version(u64),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Json(error) => write!(f, "the saved review cannot be read: {error}"),
            LoadError::Version(version) => write!(f, "the saved review is version {version}; this build reads version {FORMAT_VERSION}"),
        }
    }
}

impl std::error::Error for LoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LoadError::Json(error) => Some(error),
            LoadError::Version(_) => None,
        }
    }
}

#[derive(Serialize)]
struct Saved<'a> {
    version: u32,
    #[serde(flatten)]
    review: &'a Review,
}

impl Review {
    /// The review as JSON, to store beside its session.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&Saved { version: FORMAT_VERSION, review: self })
    }

    /// Read a review saved by [`Review::to_json`].
    pub fn from_json(json: &str) -> Result<Self, LoadError> {
        // A missing version reads as 0, which no build ever wrote.
        let value: serde_json::Value = serde_json::from_str(json).map_err(LoadError::Json)?;
        match value.get("version").and_then(serde_json::Value::as_u64).unwrap_or(0) {
            version if version == u64::from(FORMAT_VERSION) => serde_json::from_value(value).map_err(LoadError::Json),
            version => Err(LoadError::Version(version)),
        }
    }
}
