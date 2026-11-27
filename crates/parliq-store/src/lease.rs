//! Audio read leases (02b §Recovery and retention, rule 2; 02 `lease_audio`).
//!
//! A lease binds a holder (playback, a re-run, a bench run, an export, a worker) to one
//! Take's canonical audio extent and digest, with a monotonic deadline: a wall-clock jump
//! never expires an active lease (rule 3). Leases live in memory, because they end with
//! the process; durable work that outlives a restart (running bench runs, running or
//! paused jobs) is protected by its own rows instead (see `retention`).
//!
//! The retention job decides inside the writer while holding this table's lock, and
//! commits before releasing it. [`AudioLeases::lease_audio`] takes the same lock and then
//! reads committed state, so an acquisition and an expiry never interleave: either the
//! lease exists when retention looks (the audio is kept and renewal is withheld), or the
//! expiry committed first (the acquisition gets [`StoreError::AudioExpired`]).
//!
//! Never taken on the release path: the coordinator holds no lease.

use crate::{StoreError, StoreReader};
use parliq_core::{AudioArtifactId, LeaseId, SampleIndex, Sha256, TakeId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The longest a lease lives without a renewal (02b: bounded, renewable).
pub const MAX_LEASE_TTL: Duration = Duration::from_secs(120);

/// Who holds a lease. Delete revokes every kind; expiry waits for every kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LeaseHolder {
    Playback,
    Rerun,
    Bench,
    Export,
    Worker,
}

/// A granted lease: what the holder may read (02b `AudioLease`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioLease {
    pub id: LeaseId,
    pub take: TakeId,
    pub artifact: AudioArtifactId,
    /// Exclusive end of the readable canonical extent.
    pub end: SampleIndex,
    /// The sealed canonical digest; `None` for a partial prefix.
    pub digest: Option<Sha256>,
    pub holder: LeaseHolder,
}

#[derive(Debug)]
struct Entry {
    take: TakeId,
    deadline: Instant,
    /// Delete won: every read and renewal fails from now on.
    revoked: bool,
    /// Expiry is waiting for this lease: renewal is withheld; reads continue until the
    /// deadline or release (rule 3: drain before release).
    expiry_pending: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Table {
    entries: HashMap<LeaseId, Entry>,
}

impl Table {
    /// A live lease (not revoked, deadline not passed) on `take`.
    pub(crate) fn holds(&self, take: TakeId, now: Instant) -> bool {
        self.entries
            .values()
            .any(|e| e.take == take && !e.revoked && e.deadline > now)
    }

    /// Expiry wants `take`: withhold renewal from its live leases.
    pub(crate) fn request_expiry(&mut self, take: TakeId) {
        for e in self.entries.values_mut().filter(|e| e.take == take) {
            e.expiry_pending = true;
        }
    }

    /// Delete won: revoke every lease on `take`. Returns how many were live.
    pub(crate) fn revoke(&mut self, take: TakeId) -> usize {
        let mut n = 0;
        for e in self.entries.values_mut().filter(|e| e.take == take) {
            n += usize::from(!e.revoked);
            e.revoked = true;
        }
        n
    }

    fn prune(&mut self, now: Instant) {
        self.entries.retain(|_, e| e.deadline > now);
    }
}

/// The agent's lease table. `Clone + Send + Sync`; one per [`crate::Store`].
#[derive(Clone, Debug, Default)]
pub struct AudioLeases {
    table: Arc<Mutex<Table>>,
}

impl AudioLeases {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Table> {
        // A panic while holding the lock leaves only plain bookkeeping behind.
        self.table.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `lease_audio` (02 · parliq-store): acquire a lease on `take`'s audio under a live
    /// metadata check. `ttl` is capped at [`MAX_LEASE_TTL`].
    ///
    /// Errors: [`StoreError::Gone`] for a deleted (tombstoned) or unknown Take,
    /// [`StoreError::AudioExpired`] when retention already expired its audio,
    /// [`StoreError::Stale`] while the audio is still open (capturing or unrecovered).
    pub fn lease_audio(
        &self,
        reader: &StoreReader,
        take: TakeId,
        holder: LeaseHolder,
        ttl: Duration,
    ) -> Result<AudioLease, StoreError> {
        let mut table = self.lock();
        let now = Instant::now();
        table.prune(now);
        let Some(meta) = reader.audio(take)? else {
            return Err(StoreError::Gone("take"));
        };
        let end = match meta.state {
            crate::AudioRowState::Gone => return Err(StoreError::AudioExpired),
            crate::AudioRowState::Open => return Err(StoreError::Stale("audio")),
            crate::AudioRowState::Sealed | crate::AudioRowState::Partial => {
                SampleIndex(meta.samples.unwrap_or(0))
            }
        };
        let id = LeaseId::new();
        table.entries.insert(
            id,
            Entry {
                take,
                deadline: now + ttl.min(MAX_LEASE_TTL),
                revoked: false,
                expiry_pending: false,
            },
        );
        Ok(AudioLease {
            id,
            take,
            artifact: meta.artifact,
            end,
            digest: meta.digest,
            holder,
        })
    }

    /// Readers call this before every bounded read. `LeaseRevoked` after a delete,
    /// `AudioExpired` once the deadline passed.
    pub fn check(&self, id: LeaseId) -> Result<(), StoreError> {
        let table = self.lock();
        match table.entries.get(&id) {
            Some(e) if e.revoked => Err(StoreError::LeaseRevoked),
            Some(e) if e.deadline > Instant::now() => Ok(()),
            _ => Err(StoreError::AudioExpired),
        }
    }

    /// Extend a live lease. Withheld once expiry is waiting for it (`AudioExpired`) or a
    /// delete revoked it (`LeaseRevoked`).
    pub fn renew(&self, id: LeaseId, ttl: Duration) -> Result<(), StoreError> {
        let mut table = self.lock();
        let now = Instant::now();
        match table.entries.get_mut(&id) {
            Some(e) if e.revoked => Err(StoreError::LeaseRevoked),
            Some(e) if e.expiry_pending || e.deadline <= now => Err(StoreError::AudioExpired),
            Some(e) => {
                e.deadline = now + ttl.min(MAX_LEASE_TTL);
                Ok(())
            }
            None => Err(StoreError::AudioExpired),
        }
    }

    /// Close, return or error: the holder is done. Returns false for an unknown lease.
    pub fn release(&self, id: LeaseId) -> bool {
        self.lock().entries.remove(&id).is_some()
    }
}
