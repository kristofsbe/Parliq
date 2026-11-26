//! Identifier newtypes (02 · Core types). Opaque persistent IDs are canonical
//! 26-character ULIDs; the rest validate at deserialization.

use serde::{Deserialize, Serialize};
use std::fmt;
use ulid::Ulid;

macro_rules! ulid_id {
    ($($(#[$m:meta])* $name:ident),* $(,)?) => {$(
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Ulid);

        impl $name {
            pub fn new() -> Self { Self(Ulid::generate()) }
        }
        impl Default for $name {
            fn default() -> Self { Self::new() }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.fmt(f) }
        }
    )*};
}

ulid_id!(
    TakeId,
    DumpId,
    AudioArtifactId,
    TranscriptVersionId,
    DraftId,
    DeliveryAttemptId,
    SuggestionId,
    BenchRunId,
    BenchAttemptId,
    JobId,
    RequestId,
    LeaseId,
    InstanceId,
);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum IdError {
    #[error("invalid slug {0:?}: expected 1-64 chars of [a-z0-9._-], starting alphanumeric")]
    Slug(String),
    #[error("settings revision must be positive")]
    ZeroRevision,
}

fn valid_slug(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
        })
}

macro_rules! slug_id {
    ($($(#[$m:meta])* $name:ident),* $(,)?) => {$(
        $(#[$m])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn new(s: impl Into<String>) -> Result<Self, IdError> {
                let s = s.into();
                if valid_slug(&s) { Ok(Self(s)) } else { Err(IdError::Slug(s)) }
            }
            pub fn as_str(&self) -> &str { &self.0 }
        }
        impl TryFrom<String> for $name {
            type Error = IdError;
            fn try_from(s: String) -> Result<Self, IdError> { Self::new(s) }
        }
        impl From<$name> for String {
            fn from(v: $name) -> String { v.0 }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.0) }
        }
    )*};
}

slug_id!(
    /// Validated registry slug, paired with a content digest elsewhere.
    ModelId,
    /// Validated built-in or custom corpus key.
    BenchCorpusId,
);

/// Positive, monotonic SQLite settings revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct SettingsRevision(u64);

impl SettingsRevision {
    pub fn new(v: u64) -> Result<Self, IdError> {
        if v == 0 {
            Err(IdError::ZeroRevision)
        } else {
            Ok(Self(v))
        }
    }
    pub fn get(self) -> u64 {
        self.0
    }
}
impl TryFrom<u64> for SettingsRevision {
    type Error = IdError;
    fn try_from(v: u64) -> Result<Self, IdError> {
        Self::new(v)
    }
}
impl From<SettingsRevision> for u64 {
    fn from(v: SettingsRevision) -> u64 {
        v.0
    }
}

/// Process-scoped physical gesture counter (not persistent).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GestureId(pub u64);

/// SHA-256 digest; lowercase hex in JSON.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha256(pub [u8; 32]);

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256({self})")
    }
}
impl fmt::Display for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("expected 64 lowercase hex characters")]
pub struct Sha256ParseError;

impl std::str::FromStr for Sha256 {
    type Err = Sha256ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let b = s.as_bytes();
        if b.len() != 64 {
            return Err(Sha256ParseError);
        }
        let nib = |c: u8| match c {
            b'0'..=b'9' => Ok(c - b'0'),
            b'a'..=b'f' => Ok(c - b'a' + 10),
            _ => Err(Sha256ParseError),
        };
        let mut out = [0u8; 32];
        for (i, o) in out.iter_mut().enumerate() {
            *o = (nib(b[2 * i])? << 4) | nib(b[2 * i + 1])?;
        }
        Ok(Self(out))
    }
}
impl Serialize for Sha256 {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}
impl<'de> Deserialize<'de> for Sha256 {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 02's rule that IDs validate at deserialization (bad registry slugs never load).
    #[test]
    fn ids_validate_on_deserialize() {
        let cases = [
            (r#""parakeet-unified-en.0_6b""#, true),
            (r#""Parakeet""#, false),
            (r#""""#, false),
            (r#""-lead""#, false),
            (r#""a/b""#, false),
        ];
        for (json, ok) in cases {
            assert_eq!(serde_json::from_str::<ModelId>(json).is_ok(), ok, "{json}");
        }
        assert!(serde_json::from_str::<SettingsRevision>("0").is_err());
        assert!(serde_json::from_str::<Sha256>(&format!("\"{}\"", "A".repeat(64))).is_err());
        let hex = format!("\"{}\"", "0f".repeat(32));
        let d: Sha256 = serde_json::from_str(&hex).unwrap_or(Sha256([0; 32]));
        assert_eq!(serde_json::to_string(&d).ok(), Some(hex));
    }
}
