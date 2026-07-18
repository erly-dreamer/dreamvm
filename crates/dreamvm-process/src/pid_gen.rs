//! Thread-safe local pid generation.
//!
//! DREAM increments BEAM's 28-bit local pid number and advances the serial when
//! that number wraps. Every pid also carries the node's current creation value,
//! so a pid from an earlier node incarnation is not mistaken for a live local
//! process.
//!
//! OTP citation: the internal pid number is 28 bits -- `_PID_NUM_SIZE` is `28`
//! (`erl_term.h:646`) and `ERTS_MAX_INTERNAL_PID_NUMBER` is
//! `(1 << _PID_NUM_SIZE) - 1` (`erl_node_container_utils.h:182`).
//! `erl_process.c` -- `create_process` increments the per-node pid counter and
//! wraps after exceeding the limit. DREAM uses a 28-bit `id` counter matching
//! both the internal layout and `NEW_PID_EXT`'s `id` field range.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use erly_symbols::{Atom, Pid as ErlPid};

/// Maximum pid id value before the counter wraps. BEAM's `NEW_PID_EXT` carries
/// a 28-bit id field; we cap there to stay compatible with the wire format.
///
/// OTP: the internal pid number field is 28 bits (`_PID_NUM_SIZE`,
/// `erl_term.h:646`); `ERTS_MAX_INTERNAL_PID_NUMBER` is `(1 << 28) - 1`
/// (`erl_node_container_utils.h:182`). `NEW_PID_EXT` (tag 88) carries the same
/// 28-bit id on the wire.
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

/// Monotonically-increasing PID generator for a single DREAM node.
///
/// Thread-safe: the `(id, serial)` counter lives in a single atomic word
/// advanced by one CAS, so the whole advance is indivisible. The generator
/// issues each new process a unique `erly_symbols::Pid` by incrementing the
/// `id` counter; when it wraps past `PID_ID_MAX`, the `serial` is incremented.
///
/// # Uniqueness guarantee
///
/// PIDs are unique within a single node lifetime. The generator does NOT
/// recycle `(id, serial)` pairs, so a PID is never reused during the node's
/// uptime. After serial overflow (2^32 wraparounds of the 28-bit id space)
/// the generator silently wraps -- this edge case does not arise in practice
/// for processes that live shorter than years.
///
/// # Node incarnation (creation)
///
/// Each minted pid carries the running node's CREATION -- the incarnation
/// value OTP keeps in `erts_this_node->creation` (`erl_node_tables.c`). A
/// non-distributed node has creation `0` (matching `nonode@nohost`'s
/// `am_Noname` / creation `0`); `setnode/2` adopts the EPMD-assigned value.
/// The creation participates in pid IDENTITY: OTP resolves an incoming pid
/// against the node table by `(sysname, creation)`, so a pid bearing this
/// node's name but a DIFFERENT creation is a stale pid from a prior
/// incarnation and is NOT local. The generator carries the live creation so
/// [`is_local`](Self::is_local) can make that distinction.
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
    /// The canonical node atom for this generator.
    node: Atom,
    /// The running node's creation (incarnation). `0` until distribution
    /// starts; set to the EPMD-assigned value by [`Self::set_creation`] at
    /// `setnode/2` time. Interior-mutable so the shared `Arc<PidGenerator>`
    /// can adopt the live creation without re-allocating the generator.
    creation: AtomicU32,
}

impl PidGenerator {
    /// Create a new generator for the given node name.
    ///
    /// The first PID issued will have `id = 1, serial = 0` (BEAM skips pid 0;
    /// OTP reserves it for the "init" process and for internal sentinels).
    pub fn new(node: Atom) -> Self {
        Self {
            // The first PID issued is (id = 1, serial = 0).
            state: AtomicU64::new(pack_state(1, 0)),
            id_wrap_max: PID_ID_MAX,
            node,
            // A freshly-booted node is non-distributed: creation `0`, matching
            // OTP's `erts_this_node->creation == 0` for `nonode@nohost`.
            creation: AtomicU32::new(0),
        }
    }

    /// Create a generator for the standard `nonode@nohost` local node.
    pub fn local() -> Self {
        let node = "nonode@nohost"
            .parse::<Atom>()
            .expect("static node name is a valid atom");
        Self::new(node)
    }

    /// Test-only constructor that seeds the internal counter and lowers the
    /// wrap bound. Seeding near a small `id_wrap_max` lets a multi-threaded test
    /// exercise the wrap transition (where a duplicate `(id, serial)` could be
    /// minted) without generating 2^28 pids first.
    #[cfg(test)]
    fn with_counters(node: Atom, id: u32, serial: u32, id_wrap_max: u32) -> Self {
        Self {
            state: AtomicU64::new(pack_state(id, serial)),
            id_wrap_max,
            node,
            creation: AtomicU32::new(0),
        }
    }

    /// The canonical node atom this generator stamps onto every PID.
    ///
    /// Consumed by `ProcessTable::local_node` so `bif_send` can dispatch by
    /// pid locality.
    pub fn node(&self) -> &Atom {
        &self.node
    }

    /// The running node's creation (incarnation) this generator stamps onto
    /// every PID. `0` for a non-distributed node; the EPMD-assigned value
    /// after [`Self::set_creation`].
    pub fn creation(&self) -> u32 {
        self.creation.load(Ordering::Relaxed)
    }

    /// Adopt the node's live creation (incarnation), as `setnode/2` does in
    /// OTP (`erts_set_this_node`, `dist.c:5036`). Called when distribution
    /// starts and the EPMD-assigned creation becomes known; from that point
    /// every minted pid carries it, and [`Self::is_local`] rejects pids from a
    /// prior incarnation. Idempotent and safe to call on the shared `Arc`.
    pub fn set_creation(&self, creation: u32) {
        self.creation.store(creation, Ordering::Relaxed);
    }

    /// Classify a pid as local to THIS node incarnation.
    ///
    /// A pid is local iff its node name AND its creation both match this
    /// generator's -- OTP's identity rule (`is_internal_pid` resolves against
    /// `erts_this_node`, which is keyed on `(sysname, creation)`,
    /// `erl_node_tables.c`). A pid bearing this node's name but a DIFFERENT
    /// creation is a stale pid from a prior incarnation and is NOT local.
    pub fn is_local(&self, pid: &ErlPid) -> bool {
        pid.node() == &self.node && pid.creation() == self.creation()
    }

    /// Issue the next unique PID.
    ///
    /// The `(id, serial)` counter advances as a SINGLE atomic CAS on one packed
    /// word: this caller reads the current `(id, serial)`, computes the
    /// successor (bump `id`, or wrap `id` to 1 and bump `serial` when it reaches
    /// `id_wrap_max`), and installs the successor. Only the caller that wins the
    /// CAS emits the pair it read; losers retry with the fresh value. Because the
    /// read-and-advance is indivisible, no two callers can ever observe or emit
    /// the same `(id, serial)` -- including across the wrap boundary, where a
    /// split "reset id, then bump serial" would otherwise let a second thread
    /// mint a duplicate.
    ///
    /// `AcqRel` on success orders the transition against sibling schedulers;
    /// `Relaxed` on the failed-CAS reload is sufficient because the retry
    /// re-reads and re-validates.
    pub fn next(&self) -> ErlPid {
        // Every minted pid carries the node's live creation (incarnation) so
        // it classifies as local to THIS incarnation and not a prior one. A
        // non-distributed node stamps creation `0`, which the distribution
        // ETF encoder still recognises as "locally minted, stamp the live
        // EPMD creation at wire-encode time" (local_identity.rs).
        let creation = self.creation.load(Ordering::Relaxed);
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
                Ok(_) => return ErlPid::new(self.node.clone(), id, serial, creation),
                Err(observed) => cur = observed,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn first_pid_has_id_one() {
        let pid_gen = PidGenerator::local();
        let pid = pid_gen.next();
        assert_eq!(pid.id(), 1, "first PID id must be 1");
        assert_eq!(pid.serial(), 0, "first PID serial must be 0");
    }

    #[test]
    fn successive_pids_have_monotone_ids() {
        let pid_gen = PidGenerator::local();
        let p1 = pid_gen.next();
        let p2 = pid_gen.next();
        let p3 = pid_gen.next();
        assert!(
            p1.id() < p2.id(),
            "successive PIDs must have increasing ids"
        );
        assert!(p2.id() < p3.id());
    }

    #[test]
    fn minted_pid_carries_zero_creation_on_a_fresh_node() {
        let pid_gen = PidGenerator::local();
        assert_eq!(
            pid_gen.creation(),
            0,
            "a non-distributed node has creation 0 (nonode@nohost / am_Noname)"
        );
        assert_eq!(
            pid_gen.next().creation(),
            0,
            "minted pids stamp the generator's creation"
        );
    }

    #[test]
    fn set_creation_is_stamped_onto_subsequent_pids() {
        let pid_gen = PidGenerator::local();
        pid_gen.set_creation(42);
        assert_eq!(pid_gen.creation(), 42);
        assert_eq!(
            pid_gen.next().creation(),
            42,
            "after setnode the generator stamps the EPMD-assigned creation"
        );
    }

    #[test]
    fn is_local_requires_matching_node_and_creation() {
        let pid_gen = PidGenerator::local();
        let mine = pid_gen.next();
        assert!(pid_gen.is_local(&mine), "a freshly-minted pid is local");

        // Same node name, DIFFERENT creation: a stale pid from a prior
        // incarnation. OTP keys node identity on (sysname, creation), so this
        // is NOT local.
        let stale = ErlPid::new(mine.node().clone(), mine.id(), mine.serial(), 1);
        assert!(
            !pid_gen.is_local(&stale),
            "a same-name pid with a different creation is a prior incarnation, not local"
        );

        // A different node name is likewise not local.
        let other_node = "other@host".parse::<Atom>().expect("valid atom");
        let remote = ErlPid::new(other_node, 1, 0, 0);
        assert!(!pid_gen.is_local(&remote), "a remote-node pid is not local");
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

        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        // Seed the id AT the wrap bound so the very first mint wraps, and keep
        // it there via the small bound so every few mints cross again.
        let seed_id = WRAP_MAX;
        let seed_serial = 0;
        let pid_gen = Arc::new(PidGenerator::with_counters(
            node,
            seed_id,
            seed_serial,
            WRAP_MAX,
        ));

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
                        local.push((pid.id(), pid.serial()));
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
        let pid_gen = PidGenerator::local();
        let mut seen: HashSet<(u32, u32)> = HashSet::new();
        for _ in 0..1000 {
            let pid = pid_gen.next();
            let key = (pid.id(), pid.serial());
            assert!(
                seen.insert(key),
                "PID ({}, {}) was issued twice",
                key.0,
                key.1
            );
        }
    }
}
