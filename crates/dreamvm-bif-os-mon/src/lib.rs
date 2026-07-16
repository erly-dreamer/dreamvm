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
//! directly. `dreamvm-host-runtime` reuses these readers in supervised native
//! `cpu_sup`, `memsup`, and `disksup` services, preserving OTP's visible
//! lifecycle without reproducing its private port protocols.
//!
//! This is the Phoenix LiveDashboard + Prometheus / PromEx VM-metrics unblock.
//!
//! ## Surface (O-2..O-5)
//!
//! - `cpu_sup:avg1/0`, `avg5/0`, `avg15/0` -> `round(LoadN * 256)` from
//!   `/proc/loadavg`; `cpu_sup:nprocs/0` -> the loadavg `/`-denominator.
//! - `cpu_sup:util/0,1` -> `{Cpus, Busy, NonBusy, []}` (and the `detailed` /
//!   `per_cpu` variants) computed as a delta over `/proc/stat` per-CPU jiffy
//!   counters (`crate::util`; each calling process owns its previous sample).
//! - `memsup:get_system_memory_data/0` -> the `[{atom(), bytes}]` proplist
//!   from `/proc/meminfo`; `memsup:get_memory_data/0` ->
//!   `{Total, Allocated, undefined}`; `memsup:get_os_wordsize/0` -> 64.
//! - `disksup:get_disk_data/0` -> `[{Id, KiBTotal, Capacity}]`;
//!   `disksup:get_disk_info/0,1` (OTP 26+) -> `[{Id, KiBTotal, KiBAvailable,
//!   Capacity}]`; the memsup/disksup configuration getters and setters use
//!   VM-owned state initialized from the `os_mon` application environment.
//!   Sizes via `/proc/mounts` + `statvfs(2)`
//!   over local mounts (`crate::disksup`).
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

pub mod disksup;
pub mod dispatch;
pub mod nif;
pub mod proc;
pub mod util;

pub use disksup::{
    DiskUsage, Mount, df_capacity, enumerate_local_disks, parse_mounts, statvfs_usage,
    usage_from_statvfs,
};
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable, OS_MON_MODULES};
pub use nif::{
    OsMonitorEnv, config_from_env, cpu_sup_util_for_process, disksup_disk_data,
    disksup_disk_data_from, disksup_disk_info, disksup_disk_info_path, memory_total_alloc_bytes,
    memsup_memory_data_tuple, memsup_system_memory_data,
};
pub use proc::{
    CpuStat, LoadAvg, MemInfo, parse_loadavg, parse_meminfo, parse_proc_stat, read_loadavg,
    read_meminfo, read_proc_stat, sunify,
};
pub use util::{
    UtilResult, UtilValue, sample as sample_util, sample_snapshot as sample_util_snapshot,
    sample_snapshot_with_previous as sample_util_snapshot_with_previous,
    sample_with_previous as sample_util_with_previous, util_rel,
};
