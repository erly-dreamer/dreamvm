#![deny(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! # `dreamvm-core-heap` (Layer 11)
//!
//! Generational per-actor memory subsystem and core term engines. Public modules and the
//! boundaries they own:
//! - `origin_alloc`: this crate's sole audited `unsafe impl Allocator` seam
//!   (`OriginAlloc<Processes>`, `OriginAlloc<Ets>`, `OriginAlloc<Code>`,
//!   `OriginAlloc<Binary>`), delegating 1:1 to `std::alloc::Global`; the workspace-wide
//!   allocation-origin provider lives one layer down in `dreamvm-alloc`.
//! - `region` (`#[forbid(unsafe_code)]`): `RegionOwner`, `TurnRead<'a, 'turn>`, `HeapMut<'a>`,
//!   `OffHeapBinTable`, `bin_vheap`, `std::mem::DropGuard` transactional young allocation, and
//!   4-phase Cheney copying Minor GC + `OverflowScratch` DAG relocation.
//! - `flatmap` (`#[forbid(unsafe_code)]`): `FlatMap` with a shared keys tuple, chunked
//!   atom lookup, and a single-slot `MapKeyIC`.
//! - `hamt` (`#[forbid(unsafe_code)]`): Dual-bitmap 32-way CHAMP large-map trie (`datamap` +
//!   `nodemap`, inline `(K, V)` pairs, zero `TAG_CONS` leaf cells) and `FlatMap(32) -> HAMT(33)`.
//! - `portable_hash` (`#[forbid(unsafe_code)]`): `TurnReadHashSource` adapter onto
//!   `erly-term-hash` (`erlang:phash2/1,2` and `erlang:phash/2`).
//! - `binary` (`#[forbid(unsafe_code)]`): `HeapBin`, `RefcBin`, `WritableBin` (`bs_append`), and
//!   4-word `SubBin` with zero-`unsafe` sub-binary windowing.
//! - `bs_create` (`#[forbid(unsafe_code)]`): multi-segment bit-syntax construction.
//! - `bs_match` (`#[forbid(unsafe_code)]`): 4-word inline `HDR_MATCH_CTX` (`0` `ColdSlot`s).
//! - `bigint` (`#[forbid(unsafe_code)]`): normalized inline `HDR_BIG_INT` arithmetic.
//! - `compare` / `term_cmp` (`#[forbid(unsafe_code)]`): BEAM total and exact term comparison.
//! - `term_size` / `term_printer` (`#[forbid(unsafe_code)]`): physical word sizing and printing.
//! - `etf_wire` (`#[forbid(unsafe_code)]`): zero-AST streaming ETF v131 encode/decode.
//! - `clock` (`#[forbid(unsafe_code)]`): VM monotonic/unique/`now` sequences plus per-isolate
//!   `ClockEntropyRealm` clock and entropy policy.
//! - `quota` (`#[forbid(unsafe_code)]`): per-isolate memory quota accounting.
//! - `cold_resources` (`#[forbid(unsafe_code)]`): cold-handle custody, byte-pin slabs, and
//!   resource destructors.
//! - `ets` (`#[forbid(unsafe_code)]`): per-VM `EtsRegistry` identity handle that `dreamvm-ets` re-hosts.
//! - `ets_full` (`#[forbid(unsafe_code)]`): `128 B` cache-aligned lock-striped `DbTableHash` (`Set`,
//!   `Bag`, `DuplicateBag`) with inline scalar keys, `64`-stripe `decentralized_counters`, and
//!   contention-adapting `DbTableCATree` (`OrderedSet`) under `OriginAlloc<Ets>`.
//! - `match_spec` (`#[forbid(unsafe_code)]`): compiled match specifications and their JIT hook.
//! - `grain_snap` (`#[forbid(unsafe_code)]`): `DREAM_GRAIN_SNAP_V1` dual-lane grain snapshots.
//! - `literal_pool` / `literal_release` / `persistent_term` / `app_env`
//!   (`#[forbid(unsafe_code)]`): the global literal arena, its retirement collector,
//!   the `persistent_term` table, and the `{App, Key}` fallback table.

#[allow(unsafe_code)]
pub mod origin_alloc;

#[forbid(unsafe_code)]
pub mod app_env;
#[forbid(unsafe_code)]
pub mod bigint;
#[forbid(unsafe_code)]
pub mod binary;
#[forbid(unsafe_code)]
pub mod bs_create;
#[forbid(unsafe_code)]
pub mod bs_match;
#[forbid(unsafe_code)]
pub mod clock {
    use core::cell::Cell;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    static CORE_MONOTONIC_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
    static MONOTONIC_BASE_OFFSET_NS: AtomicU64 = AtomicU64::new(0);
    static NEXT_MONOTONIC_UNIQUE: AtomicI64 = AtomicI64::new(1);
    static LAST_NOW_US: AtomicI64 = AtomicI64::new(0);

    /// Fixed simulation UNIX epoch base (`2023-11-14T22:13:20Z` in nanoseconds) so
    /// `os:system_time/0,1` and `erlang:now/0` are bit-identical across simulation runs.
    pub const VIRTUAL_UNIX_BASE_NS: u128 = 1_700_000_000_000_000_000;

    std::thread_local! {
        static VIRTUAL_ELAPSED_NS: Cell<Option<u64>> = const { Cell::new(None) };
        static VIRTUAL_LAST_NOW_US: Cell<i64> = const { Cell::new(0) };
    }

    /// Thread-bound (`!Send`, `!Sync`) RAII guard restoring the originating thread's
    /// previous virtual-clock state on drop. Nested guards on the same thread must unwind
    /// in LIFO order.
    pub struct VirtualClockGuard {
        prev: Option<u64>,
        _not_send: core::marker::PhantomData<*const ()>,
    }

    impl Drop for VirtualClockGuard {
        fn drop(&mut self) {
            VIRTUAL_ELAPSED_NS.with(|c| c.set(self.prev));
        }
    }

    /// Enters a deterministic virtual-clock scope at `elapsed_ns` nanoseconds from VM boot.
    ///
    /// Entering from no active virtual clock resets the thread's `erlang:now/0` last-value
    /// marker; nested entries restore elapsed state on drop but keep sharing the outer
    /// scope's marker until the outermost entry resets it.
    #[inline]
    pub fn enter_virtual_clock_ns(elapsed_ns: u64) -> VirtualClockGuard {
        let prev = VIRTUAL_ELAPSED_NS.with(|c| {
            let old = c.get();
            c.set(Some(elapsed_ns));
            if old.is_none() {
                VIRTUAL_LAST_NOW_US.with(|u| u.set(0));
            }
            old
        });
        VirtualClockGuard {
            prev,
            _not_send: core::marker::PhantomData,
        }
    }

    /// Updates the current thread's active virtual clock when already inside [`enter_virtual_clock_ns`].
    #[inline]
    pub fn set_virtual_clock_ns(elapsed_ns: u64) {
        VIRTUAL_ELAPSED_NS.with(|c| {
            if c.get().is_some() {
                c.set(Some(elapsed_ns));
            }
        });
    }

    /// Whether the current thread is executing under a deterministic virtual clock.
    #[inline]
    pub fn is_virtual_clock_active() -> bool {
        VIRTUAL_ELAPSED_NS.with(|c| c.get().is_some())
    }

    /// Per-isolate virtualized clock policy (`VirtualIoRealm::clock_entropy`).
    #[derive(Clone, Debug)]
    pub enum ClockRealmMode {
        /// Direct host OS monotonic + wall clock (`TrustedNode` default).
        Host,
        /// Quantizes both monotonic and system time to `quantum_ns` to mitigate
        /// Spectre/cache-timing microarchitectural side channels in untrusted isolates.
        /// Raw non-positive `quantum_ns` values (`<= 0`) are clamped to `1` ns at read time;
        /// prefer [`ClockEntropyRealm::coarsened`] to enforce a `>= 1_000` ns microsecond floor
        /// with saturating conversion.
        Coarsened { quantum_ns: i64 },
        /// Fully deterministic simulated clock (`0` host clock reads).
        /// Callers constructing this variant directly should pass a non-negative `step_ns`
        /// for monotonic progression. All fields are signed `i64`: `current_ns` advances by
        /// wrapping `fetch_add` on every [`monotonic_time_ns`], [`system_time_ns`], and
        /// [`erlang_now_us`] sample taken under the realm.
        DeterministicSim {
            current_ns: Arc<AtomicI64>,
            epoch_offset_ns: i64,
            step_ns: i64,
        },
    }

    /// Per-isolate entropy source (`VirtualIoRealm::clock_entropy`).
    #[derive(Clone, Debug)]
    pub enum EntropyRealmMode {
        /// Host OS CSPRNG (`getrandom` / `SystemRandom`).
        HostOsRng,
        /// Deterministic SplitMix64 PRNG seeded explicitly for reproducible simulation.
        DeterministicSim(Arc<AtomicU64>),
    }

    /// Combined per-isolate clock and entropy realm installed on scheduler turns.
    #[derive(Clone, Debug)]
    pub struct ClockEntropyRealm {
        pub clock: ClockRealmMode,
        pub entropy: EntropyRealmMode,
        last_now_us: Arc<AtomicI64>,
    }

    impl ClockEntropyRealm {
        /// Explicit constructor combining `clock` and `entropy` policies.
        #[must_use]
        pub fn new(clock: ClockRealmMode, entropy: EntropyRealmMode) -> Self {
            Self {
                clock,
                entropy,
                last_now_us: Arc::new(AtomicI64::new(0)),
            }
        }

        /// Coarsened host clock (`quantum_us >= 1`, e.g. `100 µs` default for `SandboxedIsolate`),
        /// saturating `quantum_us` into `1_000..=i64::MAX` ns, paired with host OS CSPRNG entropy.
        #[must_use]
        pub fn coarsened(quantum_us: u64) -> Self {
            let q_ns = i64::try_from(quantum_us.max(1))
                .unwrap_or(i64::MAX)
                .saturating_mul(1_000);
            Self {
                clock: ClockRealmMode::Coarsened { quantum_ns: q_ns },
                entropy: EntropyRealmMode::HostOsRng,
                last_now_us: Arc::new(AtomicI64::new(0)),
            }
        }

        /// Deterministic simulation clock and SplitMix64 PRNG seeded with `seed`.
        #[must_use]
        pub fn deterministic_sim(seed: u64) -> Self {
            Self {
                clock: ClockRealmMode::DeterministicSim {
                    current_ns: Arc::new(AtomicI64::new(0)),
                    epoch_offset_ns: 1_700_000_000_000_000_000,
                    step_ns: 1_000,
                },
                entropy: EntropyRealmMode::DeterministicSim(Arc::new(AtomicU64::new(
                    seed ^ 0x9E37_79B9_7F4A_7C15,
                ))),
                last_now_us: Arc::new(AtomicI64::new(0)),
            }
        }

        /// Advances the simulated clock by `delta_ns` when in [`ClockRealmMode::DeterministicSim`].
        ///
        /// Nonpositive deltas are ignored; positive ones wrap-add onto the shared signed
        /// `i64` counter, so the sequence lifetime is that of the realm's `Arc` state.
        pub fn advance_sim_ns(&self, delta_ns: i64) {
            if let ClockRealmMode::DeterministicSim { current_ns, .. } = &self.clock
                && delta_ns > 0
            {
                current_ns.fetch_add(delta_ns, Ordering::SeqCst);
            }
        }
    }

    thread_local! {
        static HAS_CLOCK_REALM: Cell<bool> = const { Cell::new(false) };
        static ACTIVE_CLOCK_REALM: RefCell<Option<Arc<ClockEntropyRealm>>> = const { RefCell::new(None) };
    }

    /// Runs `f` with `realm` installed as the thread-local clock/entropy provider.
    pub fn with_clock_entropy_realm<R>(
        realm: Option<&Arc<ClockEntropyRealm>>,
        f: impl FnOnce() -> R,
    ) -> R {
        struct Guard {
            prev_has: bool,
            prev_realm: Option<Arc<ClockEntropyRealm>>,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                HAS_CLOCK_REALM.with(|c| c.set(self.prev_has));
                ACTIVE_CLOCK_REALM.with(|r| *r.borrow_mut() = self.prev_realm.take());
            }
        }
        let prev_has = HAS_CLOCK_REALM.with(|c| {
            let prev = c.get();
            c.set(realm.is_some());
            prev
        });
        let prev_realm = ACTIVE_CLOCK_REALM.with(|r| r.replace(realm.cloned()));
        let _guard = Guard {
            prev_has,
            prev_realm,
        };
        f()
    }

    #[inline]
    pub fn core_monotonic_epoch() -> Instant {
        *CORE_MONOTONIC_EPOCH
    }

    /// Additional monotonic nanoseconds added to [`core_monotonic_epoch`]'s elapsed time so
    /// boot-snapshot restores advance past the captured monotonic watermark without subtracting
    /// from host [`Instant`] (which can underflow in freshly booted containers).
    #[inline]
    #[must_use]
    pub fn monotonic_base_offset_ns() -> u64 {
        MONOTONIC_BASE_OFFSET_NS.load(Ordering::Acquire)
    }

    /// Host monotonic duration since VM boot, including any snapshot watermark offset.
    #[inline]
    #[must_use]
    pub fn monotonic_elapsed_duration() -> std::time::Duration {
        core_monotonic_epoch()
            .elapsed()
            .saturating_add(std::time::Duration::from_nanos(monotonic_base_offset_ns()))
    }

    /// Current monotonic elapsed watermark in nanoseconds (`1..=i64::MAX / 2`) for snapshot capture.
    #[inline]
    #[must_use]
    pub fn monotonic_elapsed_watermark_ns() -> u64 {
        u64::try_from(monotonic_elapsed_duration().as_nanos())
            .unwrap_or(i64::MAX as u64 / 2)
            .clamp(1, i64::MAX as u64 / 2)
    }

    /// Ensures the process-wide monotonic elapsed clock is at least `min_ns` nanoseconds
    /// without ever moving backward or calling `Instant::checked_sub`.
    pub fn advance_monotonic_past_ns(min_ns: u64) {
        let clamped = min_ns.min(i64::MAX as u64 / 2);
        let raw_now =
            u64::try_from(core_monotonic_epoch().elapsed().as_nanos()).unwrap_or(u64::MAX);
        let needed = clamped.saturating_sub(raw_now);
        if needed > 0 {
            MONOTONIC_BASE_OFFSET_NS.fetch_max(needed, Ordering::AcqRel);
        }
    }

    /// Elapsed monotonic nanoseconds since VM boot (`ClockEntropyRealm`, `VIRTUAL_ELAPSED_NS`,
    /// or [`monotonic_elapsed_duration`] on `RealDriver`), in that precedence order.
    ///
    /// Under an active [`ClockEntropyRealm`] this delegates to [`monotonic_time_ns`], so in
    /// the `DeterministicSim` mode every observation advances the realm's clock by `step_ns`.
    /// `Host` and `Coarsened` realms read an active legacy virtual clock
    /// ([`enter_virtual_clock_ns`]) first and fall back to the host clock; neither realm
    /// advances anything, and a `Coarsened` realm quantizes whichever source it reads.
    /// Cloning a realm shares its `current_ns`, entropy, and last-now atomics, so assigning
    /// samples to concurrent callers depends on driver order, not on per-caller isolation.
    #[inline]
    pub fn elapsed_monotonic_ns() -> u128 {
        if HAS_CLOCK_REALM.with(Cell::get) {
            let ns = monotonic_time_ns().saturating_sub(MONOTONIC_START_NS);
            return ns.max(0) as u128;
        }
        if let Some(v_ns) = VIRTUAL_ELAPSED_NS.with(Cell::get) {
            return u128::from(v_ns);
        }
        monotonic_elapsed_duration().as_nanos()
    }

    /// Erlang monotonic time when the VM starts, in nanoseconds, as OTP reports it
    /// on a 64-bit build (`ERTS_MONOTONIC_TIME_START_EXTERNAL`, erl_time.h): the
    /// `erlang:system_info(start_time)` that every OTP node shares.
    pub const MONOTONIC_START_NS: i64 = -576_460_752_000_000_000;

    #[inline]
    fn raw_host_monotonic_elapsed_ns() -> i64 {
        if let Some(v_ns) = VIRTUAL_ELAPSED_NS.with(Cell::get) {
            return i64::try_from(v_ns).unwrap_or(i64::MAX);
        }
        i64::try_from(monotonic_elapsed_duration().as_nanos()).unwrap_or(i64::MAX)
    }

    #[inline]
    fn raw_host_system_ns() -> i64 {
        if let Some(v_ns) = VIRTUAL_ELAPSED_NS.with(Cell::get) {
            let total = VIRTUAL_UNIX_BASE_NS.saturating_add(u128::from(v_ns));
            return i64::try_from(total).unwrap_or(i64::MAX);
        }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }

    /// `erlang:monotonic_time/0` in nanoseconds, respecting any active [`ClockEntropyRealm`]
    /// or simulation [`VirtualClockGuard`].
    pub fn monotonic_time_ns() -> i64 {
        if HAS_CLOCK_REALM.with(Cell::get)
            && let Some(ns) = ACTIVE_CLOCK_REALM.with(|r| {
                let guard = r.borrow();
                let realm = guard.as_ref()?;
                Some(match &realm.clock {
                    ClockRealmMode::Host => {
                        MONOTONIC_START_NS.saturating_add(raw_host_monotonic_elapsed_ns())
                    }
                    ClockRealmMode::Coarsened { quantum_ns } => {
                        let q = (*quantum_ns).max(1);
                        let elapsed = (raw_host_monotonic_elapsed_ns() / q) * q;
                        MONOTONIC_START_NS.saturating_add(elapsed)
                    }
                    ClockRealmMode::DeterministicSim {
                        current_ns,
                        step_ns,
                        ..
                    } => {
                        let cur = current_ns.fetch_add(*step_ns, Ordering::SeqCst);
                        MONOTONIC_START_NS.saturating_add(cur)
                    }
                })
            })
        {
            return ns;
        }
        MONOTONIC_START_NS.saturating_add(raw_host_monotonic_elapsed_ns())
    }

    /// `erlang:system_time/0` and `os:system_time/0` in nanoseconds since Unix epoch,
    /// respecting any active [`ClockEntropyRealm`] or simulation [`VirtualClockGuard`].
    pub fn system_time_ns() -> i64 {
        if HAS_CLOCK_REALM.with(Cell::get)
            && let Some(ns) = ACTIVE_CLOCK_REALM.with(|r| {
                let guard = r.borrow();
                let realm = guard.as_ref()?;
                Some(match &realm.clock {
                    ClockRealmMode::Host => raw_host_system_ns(),
                    ClockRealmMode::Coarsened { quantum_ns } => {
                        let q = (*quantum_ns).max(1);
                        (raw_host_system_ns() / q) * q
                    }
                    ClockRealmMode::DeterministicSim {
                        current_ns,
                        epoch_offset_ns,
                        step_ns,
                    } => {
                        let cur = current_ns.fetch_add(*step_ns, Ordering::SeqCst);
                        epoch_offset_ns.saturating_add(cur)
                    }
                })
            })
        {
            return ns;
        }
        raw_host_system_ns()
    }

    /// Fills `dst` from the deterministic simulation PRNG when active; returns `false`
    /// when the caller should draw from the host OS CSPRNG instead.
    pub fn try_fill_deterministic_entropy(dst: &mut [u8]) -> bool {
        if !HAS_CLOCK_REALM.with(Cell::get) {
            return false;
        }
        ACTIVE_CLOCK_REALM.with(|r| {
            let guard = r.borrow();
            let Some(realm) = guard.as_ref() else {
                return false;
            };
            let EntropyRealmMode::DeterministicSim(state) = &realm.entropy else {
                return false;
            };
            for chunk in dst.chunks_mut(8) {
                let prev = state.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::SeqCst);
                let mut z = prev.wrapping_add(0x9E37_79B9_7F4A_7C15);
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                let word = z ^ (z >> 31);
                let le = word.to_le_bytes();
                chunk.copy_from_slice(&le[..chunk.len()]);
            }
            true
        })
    }

    /// The next value of the VM's strictly increasing unique-integer sequence, shared by
    /// every `erlang:unique_integer/0,1` form and the NIF `enif_make_unique_integer`.
    ///
    /// Issues `i64` values by wrapping `fetch_add`, so the sequence's lifetime is the
    /// process's: values are unique among those this VM has issued, never after `i64`
    /// wraps.
    pub fn next_monotonic_unique() -> i64 {
        NEXT_MONOTONIC_UNIQUE.fetch_add(1, Ordering::SeqCst)
    }

    /// The value [`next_monotonic_unique`] issues next; every value it issued is below it.
    #[must_use]
    pub fn unique_watermark() -> i64 {
        NEXT_MONOTONIC_UNIQUE.load(Ordering::SeqCst)
    }

    /// Moves the unique-integer sequence to at least `min_next`, so a restored snapshot,
    /// whose processes may hold values issued before its capture, never sees them again.
    pub fn advance_unique_past(min_next: i64) {
        NEXT_MONOTONIC_UNIQUE.fetch_max(min_next, Ordering::SeqCst);
    }

    /// `erlang:now/0`'s microseconds since the epoch: the system time, made strictly
    /// increasing across all callers (and partitioned per isolate when virtualized).
    pub fn erlang_now_us() -> i64 {
        if HAS_CLOCK_REALM.with(Cell::get)
            && let Some(us) = ACTIVE_CLOCK_REALM.with(|r| {
                let guard = r.borrow();
                let realm = guard.as_ref()?;
                let sample = match &realm.clock {
                    ClockRealmMode::Host => raw_host_system_ns() / 1_000,
                    ClockRealmMode::Coarsened { quantum_ns } => {
                        let q = (*quantum_ns).max(1);
                        ((raw_host_system_ns() / q) * q) / 1_000
                    }
                    ClockRealmMode::DeterministicSim {
                        current_ns,
                        epoch_offset_ns,
                        step_ns,
                    } => {
                        let cur = current_ns.fetch_add(*step_ns, Ordering::SeqCst);
                        epoch_offset_ns.saturating_add(cur) / 1_000
                    }
                };
                let mut prev = realm.last_now_us.load(Ordering::Relaxed);
                loop {
                    let next = sample.max(prev + 1);
                    match realm.last_now_us.compare_exchange_weak(
                        prev,
                        next,
                        Ordering::SeqCst,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => return Some(next),
                        Err(actual) => prev = actual,
                    }
                }
            })
        {
            return us;
        }
        if let Some(v_ns) = VIRTUAL_ELAPSED_NS.with(Cell::get) {
            let sample = ((VIRTUAL_UNIX_BASE_NS / 1_000) as i64)
                .saturating_add(i64::try_from(v_ns / 1_000).unwrap_or(i64::MAX));
            return VIRTUAL_LAST_NOW_US.with(|u| {
                let next = sample.max(u.get() + 1);
                u.set(next);
                next
            });
        }
        let sample = raw_host_system_ns() / 1_000;
        let mut prev = LAST_NOW_US.load(Ordering::Relaxed);
        loop {
            let next = sample.max(prev + 1);
            match LAST_NOW_US.compare_exchange_weak(prev, next, Ordering::SeqCst, Ordering::Relaxed)
            {
                Ok(_) => return next,
                Err(actual) => prev = actual,
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        trait IsNotSend {
            const IS_SEND: bool = false;
        }
        struct CheckSend<T: ?Sized>(core::marker::PhantomData<T>);
        impl<T: ?Sized> IsNotSend for CheckSend<T> {}
        impl<T: Send + ?Sized> CheckSend<T> {
            const IS_SEND: bool = true;
        }

        #[test]
        fn virtual_clock_guard_is_thread_bound_and_restores_nested_scopes() {
            const { assert!(CheckSend::<u64>::IS_SEND) };
            const { assert!(!CheckSend::<VirtualClockGuard>::IS_SEND) };
            assert!(!is_virtual_clock_active());
            {
                let _outer = enter_virtual_clock_ns(1_000);
                assert!(is_virtual_clock_active());
                assert_eq!(elapsed_monotonic_ns(), 1_000);
                {
                    let _inner = enter_virtual_clock_ns(5_000);
                    assert_eq!(elapsed_monotonic_ns(), 5_000);
                }
                assert_eq!(elapsed_monotonic_ns(), 1_000);
            }
            assert!(!is_virtual_clock_active());
        }

        #[test]
        fn coarsened_clock_saturates_large_unsigned_quanta() {
            let cases = [
                (0u64, 1_000i64),
                (1u64, 1_000i64),
                (100u64, 100_000i64),
                (i64::MAX as u64, i64::MAX),
                ((i64::MAX as u64) + 1, i64::MAX),
                (u64::MAX, i64::MAX),
            ];
            for (quantum_us, expected_ns) in cases {
                let realm = ClockEntropyRealm::coarsened(quantum_us);
                match realm.clock {
                    ClockRealmMode::Coarsened { quantum_ns } => {
                        assert_eq!(quantum_ns, expected_ns, "quantum_us={quantum_us}");
                        assert!(quantum_ns >= 1_000);
                    }
                    other => panic!("expected Coarsened, got {other:?}"),
                }
            }
        }
    }
}
#[forbid(unsafe_code)]
pub mod cold_resources;
#[forbid(unsafe_code)]
pub mod compare;
#[forbid(unsafe_code)]
pub mod etf_wire;
#[forbid(unsafe_code)]
pub mod ets;
#[forbid(unsafe_code)]
pub mod ets_full;
#[forbid(unsafe_code)]
pub mod flatmap;
#[forbid(unsafe_code)]
pub mod grain_snap;
#[forbid(unsafe_code)]
pub mod hamt;
#[forbid(unsafe_code)]
pub mod literal_pool;
#[forbid(unsafe_code)]
pub mod literal_release;
#[forbid(unsafe_code)]
pub mod match_spec;
#[forbid(unsafe_code)]
pub mod persistent_term;
#[forbid(unsafe_code)]
pub mod portable_hash;
#[forbid(unsafe_code)]
pub mod quota;
#[forbid(unsafe_code)]
pub mod region;
#[forbid(unsafe_code)]
pub mod term_cmp;
#[forbid(unsafe_code)]
pub mod term_size;

#[forbid(unsafe_code)]
pub mod term_printer;

pub use binary::{MapLookupErr, binary_eq_bytes};
pub use compare::{beam_eq_exact, beam_eq_exact_in_heap};
pub use ets_full::hash_term_exact;
pub use hamt::{
    hamt_get, hamt_get_in_heap, hamt_insert_raw, hamt_remove_raw, map_get_binary_in_turn,
};
pub use term_cmp::term_eq_exact;

pub use match_spec::{
    CompiledMatchSpecAccel, MATCH_SPEC_JIT_HOT_THRESHOLD, MS_JIT_FALLBACK_INTERP,
    MS_JIT_MATCH_ALL_BINDINGS, MS_JIT_MATCH_TRUE, MS_JIT_MATCH_TUPLE, MS_JIT_MATCH_WHOLE_ROW,
    MS_JIT_MATCH_WORD, MS_JIT_MAX_SLOTS, MS_JIT_NO_MATCH, MatchSpecJitCompilerFn,
    register_match_spec_jit_compiler,
};
pub use origin_alloc::{AllocCategory, Binary, Code, Ets, OriginAlloc, OriginStats, Processes};
pub use quota::{
    ExhaustionPolicy, IsolateMemoryQuota, IsolateMemorySnapshot, IsolateQuotaAccount,
    IsolateQuotaAuditEvent, IsolateQuotaAuditFn, IsolateQuotaKind, has_active_isolate_quota,
    install_thread_isolate_quota, with_current_isolate_quota, with_isolate_quota,
};
pub use region::{
    BinBacking, DEFAULT_BIN_VHEAP_LIMIT, HeaderLayout, HeapCheckpoint, HeapErr, HeapMut,
    MaxHeapSize, MinorGcStats, OffHeapBinTable, OldSpace, OverflowScratch, ProcWordVec,
    RegionOwner, TrackedBinBox, TrackedBinVec, TurnRead, compute_flatmap_flags,
    decode_header_layout, gc_cost, pack_bytes_le_into_proc_vec, pack_bytes_le_into_slice,
    pack_bytes_le_into_std_vec, validate_no_match_ctx_in_old_slice,
};
