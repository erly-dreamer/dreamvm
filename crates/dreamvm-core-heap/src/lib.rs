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
//! - `hamt` (`#[forbid(unsafe_code)]`): OTP's large-map hash trie (16-way nodes over the
//!   64-bit `erts_internal_hash`) and `FlatMap(32) -> HAMT(33)` promotion.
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
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    static CORE_MONOTONIC_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
    static NEXT_MONOTONIC_UNIQUE: AtomicI64 = AtomicI64::new(1);
    static LAST_NOW_US: AtomicI64 = AtomicI64::new(0);

    #[inline]
    pub fn core_monotonic_epoch() -> Instant {
        *CORE_MONOTONIC_EPOCH
    }

    /// Erlang monotonic time when the VM starts, in nanoseconds, as OTP reports it
    /// on a 64-bit build (`ERTS_MONOTONIC_TIME_START_EXTERNAL`, erl_time.h): the
    /// `erlang:system_info(start_time)` that every OTP node shares.
    pub const MONOTONIC_START_NS: i64 = -576_460_752_000_000_000;

    /// `erlang:monotonic_time/0` in nanoseconds: OTP's start plus the time since
    /// [`core_monotonic_epoch`].
    pub fn monotonic_time_ns() -> i64 {
        let elapsed =
            i64::try_from(core_monotonic_epoch().elapsed().as_nanos()).unwrap_or(i64::MAX);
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
pub mod region;
#[forbid(unsafe_code)]
pub mod term_cmp;
#[forbid(unsafe_code)]
pub mod term_size;

#[forbid(unsafe_code)]
pub mod term_printer;

pub use origin_alloc::{AllocCategory, Binary, Code, Ets, OriginAlloc, OriginStats, Processes};
pub use region::{
    BinBacking, DEFAULT_BIN_VHEAP_LIMIT, HeaderLayout, HeapErr, HeapMut, MaxHeapSize, MinorGcStats,
    OffHeapBinTable, OverflowScratch, ProcWordVec, RawBifParts, RegionOwner, TrackedBinBox,
    TrackedBinVec, TurnRead, compute_flatmap_flags, decode_header_layout, gc_cost,
    pack_bytes_le_into_proc_vec, pack_bytes_le_into_slice, pack_bytes_le_into_std_vec,
};
