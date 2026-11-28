//! Preallocated wait-free SPSC raw-block ring (03 · Capture states and buffers).
//!
//! The producer half implements [`RawBlockSink`] and runs on the OS audio
//! callback: `push` never allocates, locks, logs or does I/O. It copies the
//! block into a preallocated slot, publishes the producer index with
//! `Release`, and wakes the consumer only when the atomic coalescer says no
//! wake is already pending. The consumer (the ingress thread) reads with
//! `Acquire` and returns the slot after use.
//!
//! A full ring never overwrites unread slots: the incoming block is dropped,
//! the drop is counted, the sticky overflow flag is set, and the next accepted
//! block carries `discontinuity` so the timeline records a gap.
//!
//! **Wake primitive.** The consumer parks with [`std::thread::park_timeout`]
//! and the producer calls [`Thread::unpark`]. On Darwin, std implements the
//! parker with a dispatch semaphore (an atomic fast path over a Mach
//! semaphore), so `unpark` is lock-free and allocation-free; on Linux it is a
//! futex and on Windows `WakeByAddressSingle`. This stands in for 03's
//! precreated Mach semaphore while staying portable.

use parliq_platform::{RawBlockMeta, RawBlockSink};
use std::cell::UnsafeCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread::Thread;
use std::time::Duration;

/// Ring geometry, fixed at construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingConfig {
    /// Number of block slots. 03 sizes the ring for ≥ 500 ms of raw frames
    /// plus two maximum slices.
    pub slots: usize,
    /// Capacity of one slot in interleaved samples (max frames × channels).
    pub samples_per_slot: usize,
}

impl RingConfig {
    /// Slots for `duration` of audio at `rate_hz` delivered in `slice_frames`
    /// blocks, plus two spare maximum slices (03).
    pub fn for_duration(
        duration: Duration,
        rate_hz: f64,
        slice_frames: usize,
        max_frames: usize,
        channels: usize,
    ) -> Self {
        let frames = duration.as_secs_f64() * rate_hz;
        let blocks = (frames / slice_frames.max(1) as f64).ceil() as usize;
        Self {
            slots: blocks + 2,
            samples_per_slot: max_frames * channels.max(1),
        }
    }
}

/// Counters shared by both halves. All are monotonic except `overflow`, which
/// is sticky until the consumer calls [`RingConsumer::take_overflow`].
#[derive(Debug, Default)]
struct Counters {
    pushed_blocks: AtomicU64,
    dropped_blocks: AtomicU64,
    dropped_frames: AtomicU64,
    oversize_blocks: AtomicU64,
    wakes: AtomicU64,
    overflow: AtomicBool,
}

/// Snapshot of the ring counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingStats {
    pub pushed_blocks: u64,
    pub dropped_blocks: u64,
    pub dropped_frames: u64,
    /// Blocks dropped because they were larger than a slot.
    pub oversize_blocks: u64,
    /// Times the producer actually woke the consumer (after coalescing).
    pub wakes: u64,
    pub overflow: bool,
}

struct Slot {
    meta: UnsafeCell<RawBlockMeta>,
    len: UnsafeCell<usize>,
    samples: UnsafeCell<Box<[f32]>>,
}

struct Shared {
    slots: Box<[Slot]>,
    samples_per_slot: usize,
    /// Count of blocks ever published (producer-owned, read by consumer).
    head: AtomicUsize,
    /// Count of blocks ever consumed (consumer-owned, read by producer).
    tail: AtomicUsize,
    counters: Counters,
    /// Coalescer: set by the producer when it wakes, cleared by the consumer
    /// before draining (03).
    notification_pending: AtomicBool,
    /// When false the producer never wakes the consumer (timer-drained modes).
    notify_enabled: AtomicBool,
    waker: Option<Thread>,
}

// SAFETY: slot contents are only touched under the SPSC protocol: the producer
// writes slot `head % n` only while `head - tail < n` (so the consumer is not
// reading it) and publishes with Release; the consumer reads slot `tail % n`
// only after observing `head > tail` with Acquire and frees it with Release.
unsafe impl Sync for Shared {}
// SAFETY: as above; the raw slot data is plain `f32`/`RawBlockMeta`.
unsafe impl Send for Shared {}

/// Creates a preallocated ring. All memory is allocated here, before the
/// producer is handed to a driver. `waker` is the consumer's thread, woken
/// when blocks arrive; `None` means the consumer polls.
pub fn raw_ring(config: RingConfig, waker: Option<Thread>) -> (RingProducer, RingConsumer) {
    let slots = (0..config.slots.max(1))
        .map(|_| Slot {
            meta: UnsafeCell::new(RawBlockMeta::default()),
            len: UnsafeCell::new(0),
            samples: UnsafeCell::new(vec![0.0; config.samples_per_slot].into_boxed_slice()),
        })
        .collect();
    let shared = Arc::new(Shared {
        slots,
        samples_per_slot: config.samples_per_slot,
        head: AtomicUsize::new(0),
        tail: AtomicUsize::new(0),
        counters: Counters::default(),
        notification_pending: AtomicBool::new(false),
        notify_enabled: AtomicBool::new(true),
        waker,
    });
    (
        RingProducer {
            shared: shared.clone(),
            head: 0,
            pending_discontinuity: false,
        },
        RingConsumer { shared, tail: 0 },
    )
}

/// Producer half; lives on the OS audio callback thread.
pub struct RingProducer {
    shared: Arc<Shared>,
    /// Local copy of `shared.head` (only the producer writes it).
    head: usize,
    /// Set after a drop so the next accepted block reports the gap.
    pending_discontinuity: bool,
}

impl RingProducer {
    fn drop_block(&mut self, frames: u32, oversize: bool) -> bool {
        let c = &self.shared.counters;
        c.dropped_blocks.fetch_add(1, Ordering::Relaxed);
        c.dropped_frames
            .fetch_add(u64::from(frames), Ordering::Relaxed);
        if oversize {
            c.oversize_blocks.fetch_add(1, Ordering::Relaxed);
        }
        c.overflow.store(true, Ordering::Release);
        self.pending_discontinuity = true;
        false
    }
}

impl RawBlockSink for RingProducer {
    fn push(&mut self, mut meta: RawBlockMeta, samples: &[f32]) -> bool {
        let shared = &*self.shared;
        let n = shared.slots.len();
        let tail = shared.tail.load(Ordering::Acquire);
        if self.head.wrapping_sub(tail) >= n {
            return self.drop_block(meta.frames, false);
        }
        if samples.len() > shared.samples_per_slot {
            return self.drop_block(meta.frames, true);
        }
        let slot = &shared.slots[self.head % n];
        meta.discontinuity |= self.pending_discontinuity;
        // SAFETY: SPSC protocol (see `Shared`): this slot is free until we
        // publish `head + 1`, and only the producer writes it.
        unsafe {
            (&mut (*slot.samples.get()))[..samples.len()].copy_from_slice(samples);
            *slot.len.get() = samples.len();
            *slot.meta.get() = meta;
        }
        self.pending_discontinuity = false;
        self.head = self.head.wrapping_add(1);
        shared.head.store(self.head, Ordering::Release);
        shared
            .counters
            .pushed_blocks
            .fetch_add(1, Ordering::Relaxed);
        if shared.notify_enabled.load(Ordering::Relaxed)
            && !shared.notification_pending.swap(true, Ordering::AcqRel)
            && let Some(t) = &shared.waker
        {
            shared.counters.wakes.fetch_add(1, Ordering::Relaxed);
            t.unpark();
        }
        true
    }
}

/// Consumer half; lives on the ingress thread.
pub struct RingConsumer {
    shared: Arc<Shared>,
    tail: usize,
}

impl RingConsumer {
    /// Calls `f` with the oldest unread block, then frees its slot. Returns
    /// `false` when the ring is empty.
    pub fn pop_with(&mut self, f: impl FnOnce(&RawBlockMeta, &[f32])) -> bool {
        let shared = &*self.shared;
        let head = shared.head.load(Ordering::Acquire);
        if head == self.tail {
            return false;
        }
        let slot = &shared.slots[self.tail % shared.slots.len()];
        // SAFETY: SPSC protocol: `head > tail` was observed with Acquire, so the
        // producer finished writing this slot and won't touch it until we
        // publish `tail + 1`.
        unsafe {
            let len = *slot.len.get();
            f(&*slot.meta.get(), &(&(*slot.samples.get()))[..len]);
        }
        self.tail = self.tail.wrapping_add(1);
        shared.tail.store(self.tail, Ordering::Release);
        true
    }

    /// Drains every unread block through `f`; returns how many were read.
    pub fn drain(&mut self, mut f: impl FnMut(&RawBlockMeta, &[f32])) -> usize {
        let mut n = 0;
        while self.pop_with(&mut f) {
            n += 1;
        }
        n
    }

    pub fn is_empty(&self) -> bool {
        self.shared.head.load(Ordering::Acquire) == self.tail
    }

    /// Waits until the producer signals or `timeout` passes (03 coalescer
    /// order: clear the flag, recheck the ring, then wait). Spurious returns
    /// are allowed; callers drain and loop.
    pub fn wait(&self, timeout: Duration) {
        self.shared
            .notification_pending
            .store(false, Ordering::SeqCst);
        if self.is_empty() {
            std::thread::park_timeout(timeout);
        }
    }

    /// Re-arms producer wakes before the owner parks on its own timer (03 coalescer order:
    /// clear the flag, then recheck the ring). Returns whether the ring is empty, i.e.
    /// whether parking now can't miss a block. Without this the flag stays set after the
    /// first block and ingress falls back to polling (review 2026-11-28 A7).
    pub fn arm_wake(&self) -> bool {
        self.shared
            .notification_pending
            .store(false, Ordering::SeqCst);
        self.is_empty()
    }

    /// Turns producer wakes on or off. Off suits a timer-drained warm window,
    /// where the ring itself absorbs blocks between drains.
    pub fn set_notify(&self, enabled: bool) {
        self.shared.notify_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Returns and clears the sticky overflow flag.
    pub fn take_overflow(&self) -> bool {
        self.shared.counters.overflow.swap(false, Ordering::AcqRel)
    }

    pub fn stats(&self) -> RingStats {
        let c = &self.shared.counters;
        RingStats {
            pushed_blocks: c.pushed_blocks.load(Ordering::Relaxed),
            dropped_blocks: c.dropped_blocks.load(Ordering::Relaxed),
            dropped_frames: c.dropped_frames.load(Ordering::Relaxed),
            oversize_blocks: c.oversize_blocks.load(Ordering::Relaxed),
            wakes: c.wakes.load(Ordering::Relaxed),
            overflow: c.overflow.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(frames: u32, device_sample: u64) -> RawBlockMeta {
        RawBlockMeta {
            frames,
            channels: 1,
            device_sample,
            sample_time_valid: true,
            ..RawBlockMeta::default()
        }
    }

    fn cfg(slots: usize, samples: usize) -> RingConfig {
        RingConfig {
            slots,
            samples_per_slot: samples,
        }
    }

    // Protects 03 "Never overwrite unread slots" across index wrap: blocks come
    // out in order with their own samples after many laps of a small ring.
    #[test]
    fn wraps_in_order_without_overwriting() {
        let (mut p, mut c) = raw_ring(cfg(3, 4), None);
        let mut next_read = 0u64;
        for i in 0..50u64 {
            let s = [i as f32; 4];
            assert!(p.push(meta(4, i * 4), &s));
            if i % 2 == 1 {
                c.drain(|m, s| {
                    assert_eq!(m.device_sample, next_read * 4);
                    assert!(s.iter().all(|&x| x == next_read as f32));
                    assert!(!m.discontinuity);
                    next_read += 1;
                });
            }
        }
        assert_eq!(next_read, 50);
        assert_eq!(c.stats().dropped_blocks, 0);
    }

    // Protects 03 "A full Ring records ... a sequence discontinuity and a sticky
    // overflow before dropping the incoming block": the dropped block is lost,
    // unread blocks survive, and the next accepted block is flagged.
    #[test]
    fn overrun_drops_incoming_and_flags_next() {
        let (mut p, mut c) = raw_ring(cfg(2, 2), None);
        assert!(p.push(meta(2, 0), &[0.0, 0.0]));
        assert!(p.push(meta(2, 2), &[1.0, 1.0]));
        assert!(!p.push(meta(2, 4), &[2.0, 2.0]), "third block must drop");
        let mut seen = Vec::new();
        c.drain(|m, s| seen.push((m.device_sample, s[0], m.discontinuity)));
        assert_eq!(seen, vec![(0, 0.0, false), (2, 1.0, false)]);
        assert!(p.push(meta(2, 6), &[3.0, 3.0]));
        c.drain(|m, _| seen.push((m.device_sample, 0.0, m.discontinuity)));
        assert_eq!(seen.last(), Some(&(6, 0.0, true)));
        let st = c.stats();
        assert_eq!((st.dropped_blocks, st.dropped_frames), (1, 2));
        assert!(c.take_overflow());
        assert!(!c.take_overflow(), "overflow clears once taken");
    }

    // Protects 03 "If the driver supplies bigger blocks than allocated, signal a
    // discontinuity": an oversize block is dropped, never truncated.
    #[test]
    fn oversize_block_is_dropped_not_truncated() {
        let (mut p, mut c) = raw_ring(cfg(4, 2), None);
        assert!(!p.push(meta(3, 0), &[1.0, 1.0, 1.0]));
        assert!(p.push(meta(2, 3), &[2.0, 2.0]));
        let mut flagged = None;
        c.drain(|m, s| flagged = Some((m.discontinuity, s.len())));
        assert_eq!(flagged, Some((true, 2)));
        assert_eq!(c.stats().oversize_blocks, 1);
    }

    // Protects the 03 coalescer: many pushes before the consumer drains cost
    // one wake, and a push after the consumer re-arms wakes it again.
    #[test]
    fn coalesces_wakes() {
        let (mut p, mut c) = raw_ring(cfg(8, 1), Some(std::thread::current()));
        for i in 0..5 {
            p.push(meta(1, i), &[0.0]);
        }
        assert_eq!(c.stats().wakes, 1);
        c.wait(Duration::from_millis(0));
        c.drain(|_, _| {});
        p.push(meta(1, 5), &[0.0]);
        assert_eq!(c.stats().wakes, 2);
    }

    // review 2026-11-28 A7: an owner that parks on its own timer re-arms wakes with
    // `arm_wake`, so every block after the first still wakes it (no 20 ms polling).
    #[test]
    fn arm_wake_rearms_and_reports_pending_blocks() {
        let (mut p, mut c) = raw_ring(cfg(8, 1), Some(std::thread::current()));
        p.push(meta(1, 0), &[0.0]);
        assert!(!c.arm_wake(), "an unread block means don't park");
        c.drain(|_, _| {});
        assert!(c.arm_wake());
        p.push(meta(1, 1), &[0.0]);
        assert_eq!(c.stats().wakes, 2);
    }
}
