//! The typed settings record (02b §Settings and precedence).
//!
//! One immutable [`SettingsV1`] per settings revision. Studio (and `xtask ipc`) replaces
//! whole groups through [`SettingsPatch`]; [`SettingsV1::validate`] runs before the store's
//! compare-and-set. The JSON form is the stored `settings_revisions.settings_json`
//! (format version 1) and the IPC `Settings` payload: snake-case keys, typed options with
//! explicit `keep_hot` / `forever` discriminants instead of sentinel times.

use crate::ids::{ModelId, Sha256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;

/// `settings_revisions.format_version` for [`SettingsV1`].
pub const SETTINGS_FORMAT_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SettingsV1 {
    pub input: InputSettings,
    /// Serialized key prefix `audio.` (e.g. `audio.warm_window`).
    pub audio: AudioSettings,
    pub engine: EngineSettings,
    pub output: OutputSettings,
    pub cleanup: CleanupSettings,
    pub labs: LabsSettings,
    pub retention: RetentionSettings,
}

// ---------------------------------------------------------------- input

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSettings {
    pub talk_key: TalkKey,
    pub gesture: Gesture,
    /// Arming → Held after this long with the key still down (06).
    pub hold_ms: u32,
    /// A second bare press this soon after the first latches (06).
    pub double_tap_ms: u32,
    /// A latched take auto-stops after this long (06).
    pub max_latch_ms: u32,
}

impl Default for InputSettings {
    fn default() -> Self {
        Self {
            talk_key: TalkKey::default(),
            gesture: Gesture::HoldAndDoubleTapLatch,
            hold_ms: 300,
            double_tap_ms: 350,
            max_latch_ms: 900_000,
        }
    }
}

/// Exact key identity: a physical sided modifier, pressed bare (06).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TalkKey {
    pub key: KeyName,
    /// The key event still reaches the focused app (no consumption).
    pub pass_through: bool,
}

impl Default for TalkKey {
    /// macOS default. M7/M8 seed `right_ctrl`: Right Alt is AltGr on Belgian AZERTY.
    fn default() -> Self {
        Self {
            key: KeyName::RightOption,
            pass_through: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyName {
    RightOption,
    RightCommand,
    RightCtrl,
    RightShift,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gesture {
    /// Hold to talk; a double tap latches (06). Toggle-default mode arrives with its reducer.
    HoldAndDoubleTapLatch,
}

// ---------------------------------------------------------------- audio

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSettings {
    pub device: DeviceSelection,
    pub channel: ChannelSelection,
    pub warm_window: WarmWindow,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            device: DeviceSelection::SystemDefault {
                prefer_non_bluetooth: true,
            },
            channel: ChannelSelection::Auto,
            warm_window: WarmWindow::Secs120,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum DeviceSelection {
    SystemDefault { prefer_non_bluetooth: bool },
    Explicit { uid: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelSelection {
    /// From the route geometry (03 step 2).
    Auto,
    Index(u16),
}

/// `audio.warm_window` (03 · warm window). Bluetooth input makes the effective value
/// `off` without changing the stored choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarmWindow {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "120s")]
    Secs120,
    /// Keeps the input unit running while the session is unlocked.
    #[serde(rename = "always")]
    Always,
}

impl WarmWindow {
    /// The window after an accepted take; `None` = off, `Duration::MAX` = always.
    pub fn duration(self) -> Option<Duration> {
        match self {
            WarmWindow::Off => None,
            WarmWindow::Secs120 => Some(Duration::from_secs(120)),
            WarmWindow::Always => Some(Duration::MAX),
        }
    }
}

// ---------------------------------------------------------------- engine

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineSettings {
    /// Selected in onboarding; `None` = the registry's default model.
    pub daily_model: Option<ModelChoice>,
    pub language: Option<String>,
    pub engine_profile: Option<String>,
    pub vocabulary_bias: bool,
    /// The residency dwell after the daily lease releases (04 §7.1).
    pub warm_dwell: WarmDwell,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            daily_model: None,
            language: None,
            engine_profile: None,
            vocabulary_bias: true,
            warm_dwell: WarmDwell::Ms(WarmDwell::DEFAULT_MS),
        }
    }
}

/// A verified model ID + digest (02 `ModelKey`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    pub id: ModelId,
    pub sha256: Sha256,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum WarmDwell {
    Ms(u32),
    KeepHot,
}

impl WarmDwell {
    pub const DEFAULT_MS: u32 = 180_000;
    /// 02b: 1/3/5/10/30 min or Keep Hot.
    pub const CHOICES_MS: [u32; 5] = [60_000, 180_000, 300_000, 600_000, 1_800_000];
}

// ---------------------------------------------------------------- output

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputSettings {
    pub destination: Destination,
    pub realtime_visible: bool,
    pub sounds: Sounds,
    pub copy_unconfirmed: bool,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self {
            destination: Destination::Paste,
            realtime_visible: false,
            sounds: Sounds::Off,
            copy_unconfirmed: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    Paste,
    /// The editor (M6b). Until it exists the agent keeps the text as a draft.
    Editor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sounds {
    Off,
    /// Stop sound and cancel click, only after capture has closed.
    StopAndCancel,
}

// ---------------------------------------------------------------- cleanup

/// 07's output style (§6.7), the one definition: `parliq_clean::Style` re-exports it and
/// 02b's `OutputStyle` is its name on the wire. Snake-case wire names; the PascalCase
/// names `parliq_clean::Style` serialized before the two were merged still deserialize.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputStyle {
    #[serde(alias = "Light")]
    Light,
    #[serde(alias = "AsIType")]
    AsIType,
    #[serde(alias = "Verbatim")]
    Verbatim,
}

/// `cleanup.lists` (07 §S5L), the one definition (`parliq_clean::Lists` re-exports it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ListsSetting {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "labels")]
    Labels,
    #[serde(rename = "labels+commands")]
    LabelsCommands,
}

impl ListsSetting {
    /// Per-style default: Light `labels+commands`, As I type `labels`, Verbatim `off`.
    pub fn default_for(style: OutputStyle) -> Self {
        match style {
            OutputStyle::Light => ListsSetting::LabelsCommands,
            OutputStyle::AsIType => ListsSetting::Labels,
            OutputStyle::Verbatim => ListsSetting::Off,
        }
    }
}

/// Per-stage toggles S2–S8 (07), all on by default; the style and locale still decide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupStages {
    pub s2: bool,
    pub s3: bool,
    pub s4: bool,
    pub s5: bool,
    pub s6: bool,
    pub s7: bool,
    pub s8: bool,
}

impl Default for CleanupStages {
    fn default() -> Self {
        Self {
            s2: true,
            s3: true,
            s4: true,
            s5: true,
            s6: true,
            s7: true,
            s8: true,
        }
    }
}

/// The initial exact bundle-ID rules (02b): As I type in terminals and chat apps.
pub const DEFAULT_AS_I_TYPE_APPS: [&str; 6] = [
    "com.mitchellh.ghostty",
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.t3tools.t3code",
    "com.openai.chat",
    "com.anthropic.claudefordesktop",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupSettings {
    pub default_style: OutputStyle,
    /// Exact bundle ID → style. Never a prefix or display-name match.
    pub per_app_style: BTreeMap<String, OutputStyle>,
    #[serde(default)]
    pub stages: CleanupStages,
    pub show_held_badge: bool,
    /// `None` = the style's default ([`ListsSetting::default_for`]).
    pub lists: Option<ListsSetting>,
    /// 07's validated `CleanConfig` with its version; typed by the cleanup owner.
    pub clean_profile: Option<serde_json::Value>,
}

impl Default for CleanupSettings {
    fn default() -> Self {
        Self {
            default_style: OutputStyle::Light,
            per_app_style: DEFAULT_AS_I_TYPE_APPS
                .iter()
                .map(|id| ((*id).to_owned(), OutputStyle::AsIType))
                .collect(),
            stages: CleanupStages::default(),
            show_held_badge: true,
            lists: None,
            clean_profile: None,
        }
    }
}

impl CleanupSettings {
    /// The saved exact app rule, else the global style (02b precedence below explicit
    /// per-take and rerun choices, which the caller applies first).
    pub fn style_for(&self, bundle_id: Option<&str>) -> OutputStyle {
        bundle_id
            .and_then(|id| self.per_app_style.get(id).copied())
            .unwrap_or(self.default_style)
    }

    /// A saved explicit `cleanup.lists` wins over the style default.
    pub fn lists_for(&self, style: OutputStyle) -> ListsSetting {
        self.lists
            .unwrap_or_else(|| ListsSetting::default_for(style))
    }
}

// ---------------------------------------------------------------- labs, retention

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LabsSettings {
    pub correction_watch: bool,
    pub words_on_screen: bool,
    pub phrase_repair_r3: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionSettings {
    pub audio: RetentionPeriod,
    pub text: RetentionPeriod,
    pub pinned_audio: RetentionPeriod,
}

impl Default for RetentionSettings {
    /// ADR-020: audio 30 days, text and pinned audio forever.
    fn default() -> Self {
        Self {
            audio: RetentionPeriod::Days(30),
            text: RetentionPeriod::Forever,
            pinned_audio: RetentionPeriod::Forever,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RetentionPeriod {
    Days(u16),
    Forever,
}

impl RetentionPeriod {
    /// 02b lists 30/90/180/365; 13 §3.3.4 adds 7 days for audio.
    pub const CHOICES_DAYS: [u16; 5] = [7, 30, 90, 180, 365];
}

// ---------------------------------------------------------------- patch, validation

/// Zero or one complete replacement per group (02b `SettingsPatch`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<InputSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<EngineSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<OutputSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<CleanupSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labs: Option<LabsSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<RetentionSettings>,
}

impl SettingsPatch {
    pub fn is_empty(&self) -> bool {
        *self == SettingsPatch::default()
    }
}

/// Which setting failed validation, and why. `field` is the serialized dotted path.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{field}: {reason}")]
pub struct SettingsError {
    pub field: String,
    pub reason: String,
}

fn bad(field: impl Into<String>, reason: impl Into<String>) -> SettingsError {
    SettingsError {
        field: field.into(),
        reason: reason.into(),
    }
}

/// Bundle-ID rules accepted in `cleanup.per_app_style`.
pub const MAX_APP_RULES: usize = 256;

fn valid_bundle_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && !id.starts_with('.')
        && !id.ends_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
}

impl SettingsV1 {
    /// This record with `patch`'s groups replaced, validated.
    pub fn patched(&self, patch: &SettingsPatch) -> Result<SettingsV1, SettingsError> {
        let mut s = self.clone();
        if let Some(g) = &patch.input {
            s.input = g.clone();
        }
        if let Some(g) = &patch.audio {
            s.audio = g.clone();
        }
        if let Some(g) = &patch.engine {
            s.engine = g.clone();
        }
        if let Some(g) = &patch.output {
            s.output = g.clone();
        }
        if let Some(g) = &patch.cleanup {
            s.cleanup = g.clone();
        }
        if let Some(g) = &patch.labs {
            s.labs = *g;
        }
        if let Some(g) = &patch.retention {
            s.retention = *g;
        }
        s.validate()?;
        Ok(s)
    }

    /// Every bound 02b and 13 §3.3.4 name. Ranges for the input timings are the
    /// recorder's limits (ADR in 15): wide enough for any hand, never zero.
    pub fn validate(&self) -> Result<(), SettingsError> {
        let i = &self.input;
        if !(100..=2_000).contains(&i.hold_ms) {
            return Err(bad("input.hold_ms", "must be 100..=2000"));
        }
        if !(150..=1_000).contains(&i.double_tap_ms) {
            return Err(bad("input.double_tap_ms", "must be 150..=1000"));
        }
        if !(60_000..=3_600_000).contains(&i.max_latch_ms) {
            return Err(bad("input.max_latch_ms", "must be 60000..=3600000"));
        }
        if let DeviceSelection::Explicit { uid } = &self.audio.device
            && (uid.is_empty() || uid.len() > 512)
        {
            return Err(bad("audio.device.uid", "must be 1..=512 bytes"));
        }
        if let ChannelSelection::Index(n) = self.audio.channel
            && n >= 64
        {
            return Err(bad("audio.channel", "index must be < 64"));
        }
        let e = &self.engine;
        if let WarmDwell::Ms(ms) = e.warm_dwell
            && !WarmDwell::CHOICES_MS.contains(&ms)
        {
            return Err(bad(
                "engine.warm_dwell",
                "must be 1, 3, 5, 10 or 30 min, or keep_hot",
            ));
        }
        if let Some(l) = &e.language
            && (l.is_empty()
                || l.len() > 35
                || !l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        {
            return Err(bad("engine.language", "must be a BCP 47 tag"));
        }
        if let Some(p) = &e.engine_profile
            && (p.is_empty() || p.len() > 128)
        {
            return Err(bad("engine.engine_profile", "must be 1..=128 bytes"));
        }
        let c = &self.cleanup;
        if c.per_app_style.len() > MAX_APP_RULES {
            return Err(bad(
                "cleanup.per_app_style",
                format!("at most {MAX_APP_RULES} rules"),
            ));
        }
        if let Some(id) = c.per_app_style.keys().find(|id| !valid_bundle_id(id)) {
            return Err(bad(
                format!("cleanup.per_app_style.{id}"),
                "not an exact bundle ID",
            ));
        }
        let r = &self.retention;
        for (field, p) in [
            ("retention.audio", r.audio),
            ("retention.text", r.text),
            ("retention.pinned_audio", r.pinned_audio),
        ] {
            if let RetentionPeriod::Days(d) = p
                && !RetentionPeriod::CHOICES_DAYS.contains(&d)
            {
                return Err(bad(field, "must be 7, 30, 90, 180 or 365 days, or forever"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The untyped revision-1 seed every M1–M2 store was bootstrapped with
    /// (`parliq_store::default_settings_v1` before the typed codec).
    fn legacy_seed() -> serde_json::Value {
        let ait = serde_json::json!("as_i_type");
        serde_json::json!({
            "input": {
                "talk_key": { "key": "right_option", "pass_through": true },
                "gesture": "hold_and_double_tap_latch",
                "hold_ms": 300, "double_tap_ms": 350, "max_latch_ms": 900_000
            },
            "audio": {
                "device": { "type": "system_default", "data": { "prefer_non_bluetooth": true } },
                "channel": "auto",
                "warm_window": "120s"
            },
            "engine": {
                "daily_model": null, "language": null, "engine_profile": null,
                "vocabulary_bias": true,
                "warm_dwell": { "type": "ms", "data": 180_000 }
            },
            "output": {
                "destination": "paste", "realtime_visible": false,
                "sounds": "off", "copy_unconfirmed": false
            },
            "cleanup": {
                "default_style": "light",
                "per_app_style": {
                    "com.mitchellh.ghostty": ait, "com.apple.Terminal": ait,
                    "com.googlecode.iterm2": ait, "com.t3tools.t3code": ait,
                    "com.openai.chat": ait, "com.anthropic.claudefordesktop": ait
                },
                "show_held_badge": true, "lists": null, "clean_profile": null
            },
            "labs": { "correction_watch": false, "words_on_screen": false, "phrase_repair_r3": false },
            "retention": {
                "audio": { "type": "days", "data": 30 },
                "text": { "type": "forever" },
                "pinned_audio": { "type": "forever" }
            }
        })
    }

    // Protects existing stores: revision 1 written by M1–M2 (untyped seed) reads back as
    // exactly the typed 02b defaults, so no data migration is needed.
    #[test]
    fn legacy_seed_is_the_typed_default() {
        let s: SettingsV1 = serde_json::from_value(legacy_seed()).unwrap();
        assert_eq!(s, SettingsV1::default());
        s.validate().unwrap();
    }

    // Protects the 02b wire names Studio and the store share: `audio.warm_window` values,
    // explicit `keep_hot` / `forever` discriminants and `labels+commands`.
    #[test]
    fn wire_names() {
        let cases: &[(serde_json::Value, serde_json::Value)] = &[
            (serde_json::to_value(WarmWindow::Off).unwrap(), "off".into()),
            (
                serde_json::to_value(WarmWindow::Always).unwrap(),
                "always".into(),
            ),
            (
                serde_json::to_value(WarmDwell::KeepHot).unwrap(),
                serde_json::json!({ "type": "keep_hot" }),
            ),
            (
                serde_json::to_value(RetentionPeriod::Forever).unwrap(),
                serde_json::json!({ "type": "forever" }),
            ),
            (
                serde_json::to_value(ListsSetting::LabelsCommands).unwrap(),
                "labels+commands".into(),
            ),
            (
                serde_json::to_value(KeyName::RightCtrl).unwrap(),
                "right_ctrl".into(),
            ),
        ];
        for (got, want) in cases {
            assert_eq!(got, want);
        }
    }

    // Protects 02b validation: each named out-of-range value is refused with its field.
    #[test]
    fn validation_table() {
        type Edit = fn(&mut SettingsV1);
        let cases: &[(&str, Edit)] = &[
            ("input.hold_ms", |s| s.input.hold_ms = 0),
            ("input.double_tap_ms", |s| s.input.double_tap_ms = 5_000),
            ("input.max_latch_ms", |s| s.input.max_latch_ms = 1_000),
            ("engine.warm_dwell", |s| {
                s.engine.warm_dwell = WarmDwell::Ms(1234)
            }),
            ("retention.audio", |s| {
                s.retention.audio = RetentionPeriod::Days(3)
            }),
            ("audio.device.uid", |s| {
                s.audio.device = DeviceSelection::Explicit { uid: String::new() }
            }),
            ("cleanup.per_app_style.com.apple", |s| {
                s.cleanup
                    .per_app_style
                    .insert("com.apple*".into(), OutputStyle::Verbatim);
            }),
        ];
        for (field, edit) in cases {
            let mut s = SettingsV1::default();
            edit(&mut s);
            let err = s.validate().unwrap_err();
            assert!(err.field.starts_with(field), "{field}: got {err}");
        }
        let mut ok = SettingsV1::default();
        ok.engine.warm_dwell = WarmDwell::KeepHot;
        ok.audio.warm_window = WarmWindow::Off;
        ok.validate().unwrap();
    }

    // Protects 02b `SettingsPatch`: a supplied group replaces the whole group, others stay;
    // an invalid group refuses the whole patch.
    #[test]
    fn patch_replaces_groups() {
        let base = SettingsV1::default();
        let mut audio = base.audio.clone();
        audio.warm_window = WarmWindow::Off;
        let patch = SettingsPatch {
            audio: Some(audio),
            ..SettingsPatch::default()
        };
        let next = base.patched(&patch).unwrap();
        assert_eq!(next.audio.warm_window, WarmWindow::Off);
        assert_eq!(next.engine, base.engine);
        let mut input = base.input.clone();
        input.hold_ms = 1;
        let refused = base.patched(&SettingsPatch {
            input: Some(input),
            ..SettingsPatch::default()
        });
        assert_eq!(refused.unwrap_err().field, "input.hold_ms");
    }

    // Protects 02b precedence: an exact app rule beats the global style, a prefix never
    // matches, and an explicit `cleanup.lists` beats the style default.
    #[test]
    fn style_and_lists_resolution() {
        let mut c = CleanupSettings::default();
        assert_eq!(
            c.style_for(Some("com.apple.Terminal")),
            OutputStyle::AsIType
        );
        assert_eq!(c.style_for(Some("com.apple")), OutputStyle::Light);
        assert_eq!(c.style_for(None), OutputStyle::Light);
        assert_eq!(c.lists_for(OutputStyle::AsIType), ListsSetting::Labels);
        c.lists = Some(ListsSetting::Off);
        assert_eq!(c.lists_for(OutputStyle::Light), ListsSetting::Off);
    }
}
