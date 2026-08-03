//! Thread-safe local pid-number generation.
//!
//! DREAM increments BEAM's 28-bit local pid number and advances the serial when
//! that number wraps. VM ownership and wire identity deliberately do not live
//! here: the owning [`dreamvm_term::VmIdentityDomain`] mints the term wrapper
//! from these numeric fields.
//!
//! OTP reference: the internal pid number field is 28 bits wide
//! (`_PID_NUM_SIZE`), and `ERTS_MAX_INTERNAL_PID_NUMBER` is `(1 << 28) - 1`.
//! `create_process` increments the per-node pid counter and wraps after
//! exceeding the limit. DREAM uses a 28-bit `id` counter matching both the
//! internal layout and the `NEW_PID_EXT` wire-format `id` field range.

use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum pid id value before the counter wraps. BEAM's `NEW_PID_EXT` carries
/// a 28-bit id field; we cap there to stay compatible with the wire format.
///
/// OTP: the internal pid number field is 28 bits (`_PID_NUM_SIZE`), and
/// `ERTS_MAX_INTERNAL_PID_NUMBER` is `(1 << 28) - 1`. `NEW_PID_EXT` (tag 88)
/// carries the same 28-bit id on the wire.
const PID_ID_MAX: u32 = (1 << 28) - 1;

/// Pack `(id, serial)` into the generator's counter word: `serial` high, `id`
/// low. Kept next to [`unpack_state`] so the layout is defined in one place.
const fn pack_state(id: u32, serial: u32) -> u64 {
    ((serial as u64) << 32) | (id as u64)
}

/// Inverse of [`pack_state`]: `(id, serial)`.
const fn unpack_state(state: u64) -> (u32, u32) {
    (state as u32, (state >> 32) as u32)
}

/// The numeric fields of one locally allocated pid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PidNumber {
    /// BEAM's 28-bit pid number.
    pub id: u32,
    /// Serial advanced when the pid number wraps.
    pub serial: u32,
}

/// Monotonically-increasing PID-number generator for one VM.
///
/// Thread-safe: the `(id, serial)` counter lives in a single atomic word
/// advanced by one CAS, so the whole advance is indivisible. The generator
/// issues each new process unique numeric fields by incrementing the `id`
/// counter; when it wraps past `PID_ID_MAX`, the `serial` is incremented.
///
/// # Uniqueness guarantee
///
/// PIDs are unique within a single node lifetime. The generator does NOT
/// recycle `(id, serial)` pairs, so a PID is never reused during the node's
/// uptime. After serial overflow (2^32 wraparounds of the 28-bit id space)
/// the generator silently wraps; this edge case does not arise in practice
/// for processes that live shorter than years.
///
pub struct PidGenerator {
    /// The `(id, serial)` counter packed into a single word: `serial` in the
    /// high 32 bits, the next `id` to issue in the low 32 bits. The whole
    /// `(id, serial)` advance is one CAS on this word so no two callers can
    /// ever observe or emit the same pair -- see [`Self::next`]. The `id`
    /// occupies its BEAM-native 28-bit range (`1..=id_wrap_max`); `serial`
    /// bumps when `id` wraps.
    state: AtomicU64,
    /// The id value at which the counter wraps back to 1 and bumps the serial.
    /// Production always uses [`PID_ID_MAX`]; a test constructor lowers it so
    /// the wrap transition can be exercised without minting 2^28 pids.
    id_wrap_max: u32,
}

impl PidGenerator {
    /// Compile-time ownership contract for the VM-local numeric generator.
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self { state, id_wrap_max } = self;
        let _: &AtomicU64 = state;
        let _: &u32 = id_wrap_max;
    }

    /// Create a numeric generator.
    ///
    /// The first PID issued will have `id = 1, serial = 0` (BEAM skips pid 0;
    /// OTP reserves it for the "init" process and for internal sentinels).
    pub fn new() -> Self {
        Self {
            // The first PID issued is (id = 1, serial = 0).
            state: AtomicU64::new(pack_state(1, 0)),
            id_wrap_max: PID_ID_MAX,
        }
    }

    /// Test-only constructor that seeds the internal counter and lowers the
    /// wrap bound. Seeding near a small `id_wrap_max` lets a multi-threaded test
    /// exercise the wrap transition (where a duplicate `(id, serial)` could be
    /// minted) without generating 2^28 pids first.
    #[cfg(test)]
    fn with_counters(id: u32, serial: u32, id_wrap_max: u32) -> Self {
        Self {
            state: AtomicU64::new(pack_state(id, serial)),
            id_wrap_max,
        }
    }

    /// Issue the next unique PID.
    ///
    /// The `(id, serial)` counter advances as a SINGLE atomic CAS on one packed
    /// word: this caller reads the current `(id, serial)`, computes the
    /// successor (bump `id`, or wrap `id` to 1 and bump `serial` when it reaches
    /// `id_wrap_max`), and installs the successor. Only the caller that wins the
    /// CAS emits the pair it read; losers retry with the fresh value. Because the
    /// read-and-advance is indivisible, no two callers can ever observe or emit
    /// the same `(id, serial)`, including across the wrap boundary, where a
    /// split "reset id, then bump serial" would otherwise let a second thread
    /// mint a duplicate.
    ///
    /// `AcqRel` on success orders the transition against sibling schedulers;
    /// `Relaxed` on the failed-CAS reload is sufficient because the retry
    /// re-reads and re-validates.
    pub fn next(&self) -> PidNumber {
        let mut cur = self.state.load(Ordering::Relaxed);
        loop {
            let (id, serial) = unpack_state(cur);
            // The successor pair: wrap id -> 1 and bump serial at the bound,
            // otherwise just advance id. `serial` wraps silently on overflow
            // (2^32 wraps of the id space -- see the type-level docs).
            let next = if id >= self.id_wrap_max {
                pack_state(1, serial.wrapping_add(1))
            } else {
                pack_state(id + 1, serial)
            };
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => return PidNumber { id, serial },
                Err(observed) => cur = observed,
            }
        }
    }
}

impl Default for PidGenerator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn first_pid_has_id_one() {
        let pid_gen = PidGenerator::new();
        let pid = pid_gen.next();
        assert_eq!(pid.id, 1, "first PID id must be 1");
        assert_eq!(pid.serial, 0, "first PID serial must be 0");
    }

    #[test]
    fn successive_pids_have_monotone_ids() {
        let pid_gen = PidGenerator::new();
        let p1 = pid_gen.next();
        let p2 = pid_gen.next();
        let p3 = pid_gen.next();
        assert!(p1.id < p2.id, "successive PIDs must have increasing ids");
        assert!(p2.id < p3.id);
    }

    #[test]
    fn concurrent_mint_across_wrap_has_no_duplicate_pids() {
        use std::sync::Arc;
        use std::sync::Mutex;
        use std::thread;

        // A small wrap bound so continuous minting from several threads crosses
        // the wrap boundary thousands of times per run -- the transition where a
        // racy generator can hand two callers the same (id, serial). Seed one
        // below the bound so the very first mints already straddle a wrap.
        const WRAP_MAX: u32 = 8;
        const THREADS: usize = 8;
        const PER_THREAD: usize = 40_000;

        // Seed the id AT the wrap bound so the very first mint wraps, and keep
        // it there via the small bound so every few mints cross again.
        let seed_id = WRAP_MAX;
        let seed_serial = 0;
        let pid_gen = Arc::new(PidGenerator::with_counters(seed_id, seed_serial, WRAP_MAX));

        let seen: Arc<Mutex<HashSet<(u32, u32)>>> = Arc::new(Mutex::new(HashSet::new()));
        let dup: Arc<Mutex<Option<(u32, u32)>>> = Arc::new(Mutex::new(None));

        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let pid_gen = Arc::clone(&pid_gen);
                let seen = Arc::clone(&seen);
                let dup = Arc::clone(&dup);
                thread::spawn(move || {
                    // Mint into a thread-local batch, then fold into the shared
                    // set. Folding per-pid under the lock would serialise the
                    // threads and hide the race; batching keeps them contending
                    // on the generator, which is the point.
                    let mut local = Vec::with_capacity(PER_THREAD);
                    for _ in 0..PER_THREAD {
                        let pid = pid_gen.next();
                        local.push((pid.id, pid.serial));
                    }
                    let mut seen = seen.lock().expect("seen lock");
                    for key in local {
                        if !seen.insert(key) {
                            *dup.lock().expect("dup lock") = Some(key);
                        }
                    }
                })
            })
            .collect();

        for h in handles {
            h.join().expect("worker thread panicked");
        }

        let dup = *dup.lock().expect("dup lock");
        assert!(
            dup.is_none(),
            "a pid (id, serial) pair was minted twice across the wrap boundary: {dup:?} -- \
             the (id, serial) advance is not a single atomic transition"
        );
    }

    #[test]
    fn pids_are_unique_across_many_generations() {
        let pid_gen = PidGenerator::new();
        let mut seen: HashSet<(u32, u32)> = HashSet::new();
        for _ in 0..1000 {
            let pid = pid_gen.next();
            let key = (pid.id, pid.serial);
            assert!(
                seen.insert(key),
                "PID ({}, {}) was issued twice",
                key.0,
                key.1
            );
        }
    }
}
