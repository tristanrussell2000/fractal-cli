//! The SAP system this process runs against.
//!
//! One command talks to one system, so its selection is process-wide: errors
//! name it, and the commands they suggest carry its profile, without either
//! being passed through every operation in between.

use std::{fmt, sync::OnceLock};

use serde::Serialize;

static SELECTED: OnceLock<SelectedSystem> = OnceLock::new();

#[derive(Debug, Clone, Serialize)]
pub struct SelectedSystem {
    pub profile: String,
    /// Nothing named a profile, so the saved default was used.
    pub is_default_profile: bool,
    pub base_url: String,
    pub client: String,
}

impl SelectedSystem {
    /// Makes this the system every later error and suggestion refers to.
    pub fn select(self) {
        let _ = SELECTED.set(self);
    }

    /// `None` until a command has chosen its profile.
    #[must_use]
    pub fn current() -> Option<&'static Self> {
        SELECTED.get()
    }
}

impl fmt::Display for SelectedSystem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host = self
            .base_url
            .split_once("://")
            .map_or(self.base_url.as_str(), |(_, host)| host)
            .trim_end_matches('/');
        let default = if self.is_default_profile {
            "default profile; "
        } else {
            ""
        };
        write!(
            formatter,
            "{} ({default}{host}, client {})",
            self.profile, self.client
        )
    }
}
