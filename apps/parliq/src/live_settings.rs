//! The coordinator's view of the settings record (02b §Settings and precedence).
//!
//! A committed revision arrives as `Event::Settings` and waits here until no gesture is
//! active or in flight, so a change never alters a running take; it then governs the next
//! press. Each accepted take is stamped with the revision it was admitted under.

use parliq_audio::capture::CaptureCmd;
use parliq_core::SettingsRevision;
use parliq_core::settings::{ChannelSelection, DeviceSelection, SettingsV1};
use parliq_deliver::HoldConfig;
use std::sync::Arc;
use std::time::Duration;

const NS_PER_MS: u64 = 1_000_000;

/// Applies the settings the coordinator doesn't own (talk key, engine dwell) at the same
/// moment it applies its own.
pub type SettingsHook = Box<dyn Fn(&SettingsV1) + Send>;

#[derive(Default)]
pub struct LiveSettings {
    /// `None` until History opens (an agent without a store runs on the defaults).
    revision: Option<SettingsRevision>,
    current: Arc<SettingsV1>,
    pending: Option<(SettingsRevision, Arc<SettingsV1>)>,
    hook: Option<SettingsHook>,
}

impl LiveSettings {
    pub fn set_hook(&mut self, hook: SettingsHook) {
        self.hook = Some(hook);
    }

    pub fn revision(&self) -> Option<SettingsRevision> {
        self.revision
    }

    /// Queues a committed revision; [`LiveSettings::take_pending`] hands it out at idle.
    /// An older revision than the newest seen is ignored (out-of-order delivery).
    pub fn offer(&mut self, revision: SettingsRevision, settings: Arc<SettingsV1>) {
        let newest = self
            .pending
            .as_ref()
            .map(|p| p.0)
            .or(self.revision)
            .map_or(0, SettingsRevision::get);
        if revision.get() > newest {
            self.pending = Some((revision, settings));
        }
    }

    /// Makes the pending revision current and returns it, for the caller to apply.
    pub fn take_pending(&mut self) -> Option<(SettingsRevision, Arc<SettingsV1>)> {
        let (rev, s) = self.pending.take()?;
        self.revision = Some(rev);
        self.current = s.clone();
        if let Some(hook) = &self.hook {
            hook(&s);
        }
        Some((rev, s))
    }

    pub fn hold_config(&self) -> HoldConfig {
        hold_config(&self.current)
    }

    pub fn warm_window(&self) -> Option<Duration> {
        self.current.audio.warm_window.duration()
    }

    /// `audio.device` and `audio.channel` for the capture owner (`CaptureCmd::SetInput`).
    pub fn input(&self) -> CaptureCmd {
        input_cmd(&self.current)
    }

    /// The part of 02b `ResolvedTakeSettings` the agent resolves today, versioned. Target
    /// bundle ID, model and cleanup profile digests join as their owners land.
    pub fn resolved_json(&self) -> serde_json::Value {
        let s = &*self.current;
        let style = s.cleanup.style_for(None);
        serde_json::json!({
            "v": 1,
            "settings_revision": self.revision.map(SettingsRevision::get),
            "input": s.input,
            "warm_window": s.audio.warm_window,
            "style": style,
            "lists": s.cleanup.lists_for(style),
            "output": s.output,
        })
    }
}

/// 02b `audio.device` / `audio.channel` → the capture owner's input. `SystemDefault`
/// leaves the choice to the platform default input (`prefer_non_bluetooth` needs device
/// enumeration, which the Settings › Audio picker brings); `Auto` takes channel 0 (03
/// step 2, initial).
pub fn input_cmd(s: &SettingsV1) -> CaptureCmd {
    CaptureCmd::SetInput {
        device_uid: match &s.audio.device {
            DeviceSelection::SystemDefault { .. } => None,
            DeviceSelection::Explicit { uid } => Some(uid.clone()),
        },
        channel: match s.audio.channel {
            ChannelSelection::Auto => 0,
            ChannelSelection::Index(n) => usize::from(n),
        },
    }
}

/// 02b `input` → the hold/latch reducer's thresholds.
pub fn hold_config(s: &SettingsV1) -> HoldConfig {
    HoldConfig {
        intent_ns: u64::from(s.input.hold_ms) * NS_PER_MS,
        double_tap_ns: u64::from(s.input.double_tap_ms) * NS_PER_MS,
        latch_max_ns: u64::from(s.input.max_latch_ms) * NS_PER_MS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 02b: the typed defaults reproduce the reducer's 06 initial thresholds, so
    // reading them from settings changes nothing for an untouched profile.
    #[test]
    fn defaults_match_the_reducer() {
        assert_eq!(hold_config(&SettingsV1::default()), HoldConfig::default());
    }

    // Protects "takes effect for the next take": a revision waits until handed out, and
    // a late older revision never replaces a newer one.
    #[test]
    fn pending_is_newest_only() {
        let rev = |n| SettingsRevision::new(n).unwrap();
        let mut l = LiveSettings::default();
        let mut s = SettingsV1::default();
        s.input.hold_ms = 500;
        l.offer(rev(3), Arc::new(s.clone()));
        l.offer(rev(2), Arc::new(SettingsV1::default()));
        assert_eq!(
            l.hold_config().intent_ns,
            300 * NS_PER_MS,
            "not before idle"
        );
        assert_eq!(l.take_pending().map(|p| p.0), Some(rev(3)));
        assert_eq!(l.hold_config().intent_ns, 500 * NS_PER_MS);
        l.offer(rev(3), Arc::new(SettingsV1::default()));
        assert!(l.take_pending().is_none());
    }
}
