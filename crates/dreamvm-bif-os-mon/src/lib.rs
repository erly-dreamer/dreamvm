//! `dreamvm-bif-os-mon`: native-Rust `/proc` backend for OTP's `:os_mon`.
//!
//! ## What this crate is
//!
//! DREAM ships no C-NIF ABI and no os_mon port executables, so OTP's
//! port-based metrics collection (`cpu_sup`/`memsup`/`disksup`) is broken on
//! DREAM by construction. Rather than emulate the C port programs, DREAM
//! intercepts the os_mon public-API MFAs at the interpreter dispatch level
//! (the same posture as `prim_file` / `code` / the password NIFs) and serves
//! them from this crate, which reads the host Linux `/proc` pseudo-files
//! directly. The os_mon gen_servers need not boot.
//!
//! This is the Phoenix LiveDashboard + Prometheus / PromEx VM-metrics unblock.
//!
//! ## Surface (O-2, O-3)
//!
//! - `cpu_sup:avg1/0`, `avg5/0`, `avg15/0` -> `round(LoadN * 256)` from
//!   `/proc/loadavg`; `cpu_sup:nprocs/0` -> the loadavg `/`-denominator.
//! - `memsup:get_system_memory_data/0` -> the `[{atom(), bytes}]` proplist
//!   from `/proc/meminfo`; `memsup:get_memory_data/0` ->
//!   `{Total, Allocated, undefined}`; `memsup:get_os_wordsize/0` -> 64.
//!
//! Authored with the `#[bif]` macro (ADR 0003, `crate::nif`), registered in a
//! hand-rolled `BIF_REGISTRY` / `BifTable` (`crate::dispatch`, mirroring
//! `dreamvm-bif-crypto` / `-password`). `BIF_REGISTRY` is merged into the
//! aggregate `dreamvm-bif-erlang::BifTable` by `dreamvm::build_bif_table`;
//! `dreamvm-interp::try_intercept_os_mon` routes the `OS_MON_MODULES` MFAs to
//! this backend.
//!
//! ## Layer
//!
//! Layer 6. Same tier as `dreamvm-bif-crypto` / `-file` / `-password`. The
//! `/proc` reads use `std::fs` -- bounded, fast kernel reads, no async, no
//! `block_on` (the same posture OTP itself takes; see
//! `docs/design/os-mon.md` Decision 3). Depends downward on `dreamvm-term`
//! (4), `dreamvm-error` (5), `dreamvm-bif-traits` (5).
//!
//! See `docs/crates/dreamvm-bif-os-mon.md` for the full scope + OTP citations.

pub mod dispatch;
pub mod nif;
pub mod proc;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable, OS_MON_MODULES};
pub use proc::{
    LoadAvg, MemInfo, parse_loadavg, parse_meminfo, read_loadavg, read_meminfo, sunify,
};
