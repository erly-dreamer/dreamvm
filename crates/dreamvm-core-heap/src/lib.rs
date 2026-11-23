#![deny(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! # `dreamvm-core-heap` (Layer 5)
//!
//! Generational per-actor memory subsystem and data engines built on Rust `1.100.0`:
//! - `origin_alloc`: sole audited `unsafe impl Allocator` module (`OriginAlloc<Processes>`,
//!   `OriginAlloc<Ets>`, `OriginAlloc<Code>`, `OriginAlloc<Binary>`).
//! - `region` (`#[forbid(unsafe_code)]`): `RegionOwner`, `TurnRead<'a, 'turn>`, `HeapMut<'a>`,
//!   `OffHeapBinTable`, `bin_vheap`, `std::mem::DropGuard` transactional young allocation, and
//!   4-phase Cheney copying Minor GC + `OverflowScratch` DAG relocation.
//! - `flatmap` (`#[forbid(unsafe_code)]`): `FlatMap` + shared keys tuple, 100% safe SSE4.1 value-SIMD
//!   atom scan (`find_atom_key_simd_sse41`), 1-slot `MapKeyIC`, and XMM `update_map_exact_raw`.
//! - `hamt` (`#[forbid(unsafe_code)]`): Dual-bitmap 32-way CHAMP large-map trie (`datamap` +
//!   `nodemap`, inline `(K, V)` pairs, zero `TAG_CONS` leaf cells) and `FlatMap(32) -> HAMT(33)`.
//! - `portable_hash` (`#[forbid(unsafe_code)]`): Zero-copy `TurnReadHashSource` adapter onto
//!   `erly-term-hash` (`erlang:phash2/1,2` and `erlang:phash/2`).
//! - `binary` (`#[forbid(unsafe_code)]`): `HeapBin`, `RefcBin`, `WritableBin` (`bs_append`), and
//!   4-word `SubBin` with Rust `1.98` `[u8]::subslice_range` zero-`unsafe` windowing.
//! - `bs_match` (`#[forbid(unsafe_code)]`): 4-word inline `HDR_MATCH_CTX` (`0` `ColdSlot`s).
//! - `ets` (`#[forbid(unsafe_code)]`): thin compatibility facade and `EtsRegistry` over `ets_full`.
//! - `ets_full` (`#[forbid(unsafe_code)]`): `128 B` cache-aligned lock-striped `DbTableHash` (`Set`,
//!   `Bag`, `DuplicateBag`) with inline scalar keys, `64`-stripe `decentralized_counters`, and
//!   contention-adapting `DbTableCATree` (`OrderedSet`) under `OriginAlloc<Ets>`.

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
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    static CORE_MONOTONIC_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
    static NEXT_MONOTONIC_UNIQUE: AtomicI64 = AtomicI64::new(1);
    static LAST_NOW_US: AtomicI64 = AtomicI64::new(0);

    /// Fixed simulation UNIX epoch base (`2023-11-14T22:13:20Z` in nanoseconds) so
    /// `os:system_time/0,1` and `erlang:now/0` are bit-identical across simulation runs.
    pub const VIRTUAL_UNIX_BASE_NS: u128 = 1_700_000_000_000_000_000;

    std::thread_local! {
        static VIRTUAL_ELAPSED_NS: Cell<Option<u64>> = const { Cell::new(None) };
        static VIRTUAL_LAST_NOW_US: Cell<i64> = const { Cell::new(0) };
    }

    /// RAII guard restoring the previous virtual-clock state on drop.
    pub struct VirtualClockGuard {
        prev: Option<u64>,
    }

    impl Drop for VirtualClockGuard {
        fn drop(&mut self) {
            VIRTUAL_ELAPSED_NS.with(|c| c.set(self.prev));
        }
    }

    /// Enters a deterministic virtual-clock scope at `elapsed_ns` nanoseconds from VM boot.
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
        VirtualClockGuard { prev }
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

    #[inline]
    pub fn core_monotonic_epoch() -> Instant {
        *CORE_MONOTONIC_EPOCH
    }

    /// Elapsed monotonic nanoseconds since VM boot (`VIRTUAL_ELAPSED_NS` in simulation,
    /// or `core_monotonic_epoch().elapsed()` on `RealDriver`).
    #[inline]
    pub fn elapsed_monotonic_ns() -> u128 {
        if let Some(v_ns) = VIRTUAL_ELAPSED_NS.with(Cell::get) {
            return u128::from(v_ns);
        }
        core_monotonic_epoch().elapsed().as_nanos()
    }

    /// System wall-clock time in nanoseconds since `UNIX_EPOCH` (deterministic in simulation).
    #[inline]
    pub fn system_time_ns() -> u128 {
        if let Some(v_ns) = VIRTUAL_ELAPSED_NS.with(Cell::get) {
            return VIRTUAL_UNIX_BASE_NS.saturating_add(u128::from(v_ns));
        }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    }

    /// Erlang monotonic time when the VM starts, in nanoseconds, as OTP reports it
    /// on a 64-bit build (`ERTS_MONOTONIC_TIME_START_EXTERNAL`, erl_time.h): the
    /// `erlang:system_info(start_time)` that every OTP node shares.
    pub const MONOTONIC_START_NS: i64 = -576_460_752_000_000_000;

    /// `erlang:monotonic_time/0` in nanoseconds: OTP's start plus the time since
    /// [`core_monotonic_epoch`] (or virtual elapsed time in simulation).
    pub fn monotonic_time_ns() -> i64 {
        let elapsed = i64::try_from(elapsed_monotonic_ns()).unwrap_or(i64::MAX);
        MONOTONIC_START_NS.saturating_add(elapsed)
    }

    /// The next value of the VM's strictly increasing unique-integer sequence, shared by
    /// `erlang:unique_integer([monotonic | _])` and the NIF `enif_make_unique_integer`.
    pub fn next_monotonic_unique() -> i64 {
        NEXT_MONOTONIC_UNIQUE.fetch_add(1, Ordering::SeqCst)
    }

    /// `erlang:now/0`'s microseconds since the epoch: the system time, made strictly
    /// increasing across all callers.
    pub fn erlang_now_us() -> i64 {
        if let Some(v_ns) = VIRTUAL_ELAPSED_NS.with(Cell::get) {
            let sample = ((VIRTUAL_UNIX_BASE_NS / 1_000) as i64)
                .saturating_add(i64::try_from(v_ns / 1_000).unwrap_or(i64::MAX));
            return VIRTUAL_LAST_NOW_US.with(|u| {
                let next = sample.max(u.get() + 1);
                u.set(next);
                next
            });
        }
        let sample = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as i64)
            .unwrap_or(0);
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

pub use origin_alloc::{AllocCategory, Binary, Code, Ets, OriginAlloc, OriginStats, Processes};
pub use quota::{
    ExhaustionPolicy, IsolateMemoryQuota, IsolateMemorySnapshot, IsolateQuotaAccount,
    IsolateQuotaAuditEvent, IsolateQuotaAuditFn, IsolateQuotaKind, has_active_isolate_quota,
    with_current_isolate_quota, with_isolate_quota,
};
pub use region::{
    BinBacking, DEFAULT_BIN_VHEAP_LIMIT, HeaderLayout, HeapErr, HeapMut, MaxHeapSize, MinorGcStats,
    OffHeapBinTable, OldSpace, OverflowScratch, ProcWordVec, RawBifParts, RegionOwner,
    TrackedBinBox, TrackedBinVec, TurnRead, compute_flatmap_flags, decode_header_layout, gc_cost,
    pack_bytes_le_into_proc_vec, pack_bytes_le_into_slice, pack_bytes_le_into_std_vec,
    validate_no_match_ctx_in_old_slice,
};
