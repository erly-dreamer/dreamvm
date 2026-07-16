//! `dreamvm-bif-os-mon`: native-Rust `/proc` backend for OTP's `:os_mon`.
//!
//! ## What this crate is
//!
//! DREAM ships no C-NIF ABI and no os_mon port executables, so OTP's
//! port-based metrics collection (`cpu_sup`/`memsup`/`disksup`) cannot run as
//! shipped. DREAM instead hosts supervised native workers under OTP's real
//! `os_mon_sup`. The ordinary OTP public modules call those registered workers;
//! this crate supplies their Linux `/proc` readers and term-shaping helpers
//! without reproducing the private port protocols.
//!
//! This supports the OS metrics used by Phoenix LiveDashboard, Prometheus, and
//! PromEx.
//!
//! ## Supported metrics
//!
//! - `cpu_sup:avg1/0`, `avg5/0`, `avg15/0` -> `round(LoadN * 256)` from
//!   `/proc/loadavg`; `cpu_sup:nprocs/0` -> the loadavg `/`-denominator.
//! - `cpu_sup:util/0,1` -> `{Cpus, Busy, NonBusy, []}` (and the `detailed` /
//!   `per_cpu` variants) computed as a delta over `/proc/stat` per-CPU jiffy
//!   counters (`crate::util`; the native `cpu_sup` worker retains one previous
//!   sample per monitored caller).
//! - `memsup:get_system_memory_data/0` -> the `[{atom(), bytes}]` proplist
//!   from `/proc/meminfo`; `memsup:get_memory_data/0` ->
//!   `{Total, Allocated, Worst}`; `memsup:get_os_wordsize/0` -> 32 or 64.
//! - `disksup:get_disk_data/0` -> `[{Id, KiBTotal, Capacity}]`;
//!   `disksup:get_disk_info/0,1` (OTP 26+) -> `[{Id, KiBTotal, KiBAvailable,
//!   Capacity}]`; the memsup/disksup configuration getters and setters use
//!   VM-owned state initialized from the `os_mon` application environment.
//!   Sizes via `/proc/mounts` + `statvfs(2)`
//!   over local mounts (`crate::disksup`).
//!
//! Only `os_mon:init/1` and `os_mon:stop/1` are native BIF callbacks. They
//! install and retire the native workers while the public metric APIs remain
//! ordinary BEAM functions.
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
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, OS_MON_MODULES};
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
