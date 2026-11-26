//! The single profile configuration (08 · Packaging and identities).
//!
//! Bundle IDs, install paths, the store directory and the signpost subsystem are
//! all derived from here, so packaging (`xtask`), the app and S9 diagnostics agree.

/// Normal or development build identity. Frozen before the first signed use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Profile {
    Normal,
    Dev,
}

impl Profile {
    pub const ALL: [Profile; 2] = [Profile::Normal, Profile::Dev];

    const fn dev(self) -> bool {
        matches!(self, Profile::Dev)
    }

    /// Outer bundle display name, e.g. `Parliq Dev`.
    pub const fn app_name(self) -> &'static str {
        if self.dev() { "Parliq Dev" } else { "Parliq" }
    }
    pub const fn studio_name(self) -> &'static str {
        if self.dev() {
            "Parliq Studio Dev"
        } else {
            "Parliq Studio"
        }
    }
    pub const fn agent_bundle_id(self) -> &'static str {
        if self.dev() {
            "app.parliq.agent.dev"
        } else {
            "app.parliq.agent"
        }
    }
    pub const fn studio_bundle_id(self) -> &'static str {
        if self.dev() {
            "app.parliq.studio.dev"
        } else {
            "app.parliq.studio"
        }
    }
    pub const fn worker_identifier(self) -> &'static str {
        if self.dev() {
            "app.parliq.worker.dev"
        } else {
            "app.parliq.worker"
        }
    }
    /// Directory name under the per-user application-support root.
    pub const fn store_dir_name(self) -> &'static str {
        self.app_name()
    }
    /// `OSSignposter` subsystem: the full profile-specific agent bundle ID.
    pub const fn signpost_subsystem(self) -> &'static str {
        self.agent_bundle_id()
    }

    /// Inverse of [`Profile::agent_bundle_id`], used by a running binary to learn
    /// which identity it was packaged as.
    pub fn from_agent_bundle_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.agent_bundle_id() == id)
    }
}
