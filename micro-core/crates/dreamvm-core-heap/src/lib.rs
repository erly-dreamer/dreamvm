#![deny(unsafe_code)]

//! # `dreamvm-core-heap` (Layer 5)
//!
//! Generational per-actor memory subsystem built on Rust `1.100.0` `std::alloc::Allocator`:
//! - `origin_alloc`: sole audited `unsafe impl Allocator` module (`OriginAlloc<Processes>`,
//!   `OriginAlloc<Ets>`, `OriginAlloc<Code>`, `OriginAlloc<Binary>`).
//! - `region` (`#[forbid(unsafe_code)]`): `RegionOwner`, `TurnRead<'a, 'turn>`, `OffHeapBinTable`,
//!   `bin_vheap` GC pressure tracking, `std::mem::DropGuard` transactional young allocation, and
//!   4-phase Cheney copying Minor GC + `OverflowScratch` DAG relocation.

#[allow(unsafe_code)]
pub mod origin_alloc;

#[forbid(unsafe_code)]
pub mod region;

pub use origin_alloc::{AllocCategory, Binary, Code, Ets, OriginAlloc, OriginStats, Processes};
pub use region::{
    BinBacking, DEFAULT_BIN_VHEAP_LIMIT, HeaderLayout, MinorGcStats, OffHeapBinTable,
    OverflowScratch, ProcWordVec, RawBifParts, RegionOwner, TrackedBinBox, TrackedBinVec, TurnRead,
    compute_key_tuple_flags, decode_header_layout, pack_bytes_le_into_proc_vec,
    pack_bytes_le_into_slice, pack_bytes_le_into_std_vec,
};
