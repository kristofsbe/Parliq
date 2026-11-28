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

/// A daily model newly selected during a settings update, together with its manifest JSON.
pub type SwitchedModel = (parliq_store::ModelRef, serde_json::Value);

/// Result of applying a queued settings revision at idle.
pub type PendingSettings = (SettingsRevision, Arc<SettingsV1>, Option<SwitchedModel>);

/// Applies the settings the coordinator doesn't own (talk key, engine dwell, daily model)
/// at the same moment it applies its own. Returns the newly switched daily model and its
/// manifest when `engine.daily_model` moved, so the coordinator updates History attribution
/// synchronously before the next press (review 2026-11-28 B15).
pub type SettingsHook = Box<dyn Fn(&SettingsV1) -> Option<SwitchedModel> + Send>;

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

    /// Makes the pending revision current and returns it, for the caller to apply, along
    /// with any daily-model switch produced synchronously by the hook.
    pub fn take_pending(&mut self) -> Option<PendingSettings> {
        let (rev, s) = self.pending.take()?;
        self.revision = Some(rev);
        self.current = s.clone();
        let switched = self.hook.as_ref().and_then(|hook| hook(&s));
        Some((rev, s, switched))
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
            // The take's language hint (02b `engine.language`; null = the model's default),
            // so re-runs and recovery replay with what the live take had.
            "language": s.engine.language,
        })
    }
}

/// The language a replay of a stored take uses (re-run, recovery): the take's own frozen
/// `language` when it recorded one (null included: it ran on the model's default), else
/// `current` (takes stored before the field existed).
pub fn take_language(resolved: &serde_json::Value, current: Option<&str>) -> Option<String> {
    match resolved.get("language") {
        Some(l) => l.as_str().filter(|l| !l.is_empty()).map(str::to_owned),
        None => current.map(str::to_owned),
    }
}

/// 02b `audio.device` / `audio.channel` → the capture owner's input. `SystemDefault`
/// passes `prefer_non_bluetooth` to the platform driver (03 §Device selection); `Auto`
/// takes channel 0 (03 step 2, initial).
pub fn input_cmd(s: &SettingsV1) -> CaptureCmd {
    let (device_uid, prefer_non_bluetooth) = match &s.audio.device {
        DeviceSelection::SystemDefault {
            prefer_non_bluetooth,
        } => (None, *prefer_non_bluetooth),
        DeviceSelection::Explicit { uid } => (Some(uid.clone()), false),
    };
    CaptureCmd::SetInput {
        device_uid,
        prefer_non_bluetooth,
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

    // Protects ADR-110's open item "re-run and recovery replay without the language": a take
    // replays with the language it froze (auto included), and only a take stored before the
    // field existed falls back to the current setting.
    #[test]
    fn replays_use_the_takes_language() {
        let mut l = LiveSettings::default();
        let mut s = SettingsV1::default();
        s.engine.language = Some("nl".into());
        l.offer(SettingsRevision::new(2).unwrap(), Arc::new(s));
        l.take_pending();
        let frozen = l.resolved_json();
        for (resolved, current, want) in [
            (frozen, Some("en"), Some("nl")),
            (
                serde_json::json!({ "v": 1, "language": null }),
                Some("en"),
                None,
            ),
            (serde_json::json!({ "v": 1 }), Some("en"), Some("en")),
            (serde_json::Value::Null, None, None),
        ] {
            assert_eq!(
                take_language(&resolved, current).as_deref(),
                want,
                "{resolved}"
            );
        }
    }

    // review 2026-11-28 #6: audio.device SystemDefault{prefer_non_bluetooth} must reach
    // CaptureCmd::SetInput so the driver can pick built-in over Bluetooth HFP.
    #[test]
    fn input_cmd_preserves_prefer_non_bluetooth() {
        let mut s = SettingsV1::default();
        assert_eq!(
            input_cmd(&s),
            CaptureCmd::SetInput {
                device_uid: None,
                prefer_non_bluetooth: true,
                channel: 0,
            }
        );
        s.audio.device = DeviceSelection::SystemDefault {
            prefer_non_bluetooth: false,
        };
        assert_eq!(
            input_cmd(&s),
            CaptureCmd::SetInput {
                device_uid: None,
                prefer_non_bluetooth: false,
                channel: 0,
            }
        );
        s.audio.device = DeviceSelection::Explicit {
            uid: "AirPods-UID".into(),
        };
        assert_eq!(
            input_cmd(&s),
            CaptureCmd::SetInput {
                device_uid: Some("AirPods-UID".into()),
                prefer_non_bluetooth: false,
                channel: 0,
            }
        );
    }
}
