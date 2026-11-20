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
//! - `flatmap` (`#[forbid(unsafe_code)]`): `FlatMap` + `KeyTuple`, 100% safe SSE4.1 value-SIMD
//!   atom scan (`find_atom_key_simd_sse41`), 1-slot `MapKeyIC`, and XMM `update_map_exact_raw`.
//! - `hamt` (`#[forbid(unsafe_code)]`): 32-way bitmap-compressed `HAMT` (`popcnt`, `lowest_one`,
//!   `isolate_lowest_one`) + seamless `FlatMap(32) -> HAMT(33)` promotion.
//! - `binary` (`#[forbid(unsafe_code)]`): `HeapBin`, `RefcBin`, `WritableBin` (`bs_append`), and
//!   4-word `SubBin` with Rust `1.98` `[u8]::subslice_range` zero-`unsafe` windowing.
//! - `bs_match` (`#[forbid(unsafe_code)]`): 4-word inline `HDR_MATCH_CTX` (`0` `ColdSlot`s).
//! - `ets` (`#[forbid(unsafe_code)]`): 16-shard `SPACE_DETACHED` `ShardedEtsSet` (`OriginAlloc<Ets>`).

#[allow(unsafe_code)]
pub mod origin_alloc;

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
    use std::time::Instant;

    static CORE_MONOTONIC_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

    #[inline]
    pub fn core_monotonic_epoch() -> Instant {
        *CORE_MONOTONIC_EPOCH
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
pub mod persistent_term;
#[forbid(unsafe_code)]
pub mod region;
#[forbid(unsafe_code)]
pub mod term_cmp;

pub use origin_alloc::{AllocCategory, Binary, Code, Ets, OriginAlloc, OriginStats, Processes};
pub use region::{
    BinBacking, DEFAULT_BIN_VHEAP_LIMIT, HeaderLayout, HeapErr, HeapMut, MaxHeapSize, MinorGcStats,
    OffHeapBinTable, OverflowScratch, ProcWordVec, RawBifParts, RegionOwner, TrackedBinBox,
    TrackedBinVec, TurnRead, compute_key_tuple_flags, decode_header_layout,
    pack_bytes_le_into_proc_vec, pack_bytes_le_into_slice, pack_bytes_le_into_std_vec,
};
