//! Native Rust readers for OTP's `os_mon` system-monitoring BIFs.
//!
//! Back OTP's `cpu_sup`, `memsup`, and `disksup` APIs with direct `/proc`
//! and `statvfs(2)` reads so an embedded DREAM runtime needs neither OTP's
//! private `cpu_sup`/`memsup` port programs nor a host `df` command. The
//! same APIs back Phoenix LiveDashboard, PromEx, and other monitoring
//! tools that read OS metrics through `os_mon`.
//!
//! ## Quick start
//!
//! ```no_run
//! # fn main() -> std::io::Result<()> {
//! use dreamvm_bif_os_mon::proc::{read_loadavg, sunify};
//!
//! let avg = read_loadavg()?;
//! // `cpu_sup:avg1/0` reports the 1-minute load as `round(Load * 256)`.
//! let avg1 = sunify(avg.load1);
//! assert!(avg1 >= 0);
//! # Ok(())
//! # }
//! ```
//!
//! ## Background: `os_mon` on the BEAM
//!
//! OTP's `os_mon` application runs three registered gen_servers: `cpu_sup`
//! (load averages and per-CPU utilization), `memsup` (system and
//! per-process memory), and `disksup` (local filesystem usage). On a
//! stock BEAM those workers talk to private port programs (`cpu_sup`,
//! `memsup`) or shell out to `df` (`disksup`). DREAM ships none of those
//! ports. Instead, the host-runtime crates spawn native Rust gen_servers
//! under OTP's real `os_mon_sup`, and those workers call the readers and
//! term-shaping helpers in this crate. The ordinary OTP public modules
//! (`cpu_sup:avg1/0`, `memsup:get_system_memory_data/0`,
//! `disksup:get_disk_data/0`, ...) remain BEAM bytecode and reach the
//! native workers through `os_mon:call/3`, so existing dashboards keep
//! working unchanged.
//!
//! ## Main entry points
//!
//! - [`proc`] parses `/proc/loadavg`, `/proc/meminfo`, and the per-CPU
//!   rows of `/proc/stat` into [`LoadAvg`], [`MemInfo`], and [`CpuStat`];
//!   the `read_*` helpers do the live host read.
//! - [`disksup`] enumerates `/proc/mounts` and reports each local mount's
//!   KiB total, KiB available, and `df`-style capacity percent via
//!   `statvfs(2)`. Mount decoding preserves UTF-8 names while translating the
//!   four escapes documented by `/proc/mounts`.
//! - [`util`] computes `cpu_sup:util/0,1` as a delta over `/proc/stat`
//!   jiffy counters, in the four OTP shapes (aggregate, detailed,
//!   `per_cpu`, and combined).
//! - [`nif`] shapes reader output into the terms OTP's gen_servers return
//!   (proplists, `{Total, Allocated, Worst}`, etc.) and supplies the
//!   `os_mon:init/1` and `os_mon:stop/1` application callbacks.
//!   Counter arithmetic uses wide intermediates and promotes visible disk and
//!   extended-memory sizes to bignums when they exceed an immediate integer.
//!
//! ## Related crates
//!
//! - `dreamvm-host-runtime` owns the registered `cpu_sup`, `memsup`, and
//!   `disksup` gen_servers, including per-caller state, periodic timers,
//!   and `alarm_handler` integration.
//! - `erly-etf` for the portable values these readers shape for native workers.
//! - `dreamvm-resources` for the per-VM monitoring configuration
//!   (`OsMonitorConfig`, `OsMonitorState`) the application callbacks
//!   install and the CPU-snapshot fallback used by direct callers.
//!
//! ## Runtime stance and limitations
//!
//! Linux is the only metrics backend. `/proc` is read with synchronous
//! `std::fs` (bounded, kernel-generated pseudo-files; the same posture
//! OTP itself takes), and `statvfs(2)` goes through the workspace
//! `rustix` crate. There is no async runtime dependency and no
//! `block_on`. On a non-Linux host the readers return OTP's documented
//! dummy shapes (`0`, `[]`, `{0, 0, undefined}`), so the application
//! still starts and registers; only platform-independent configuration
//! and pointer-width values remain live.
//!
//! Only `os_mon:init/1` and `os_mon:stop/1` are registered as native BIF
//! callbacks. The public metric MFAs (`cpu_sup:avg1/0`,
//! `memsup:get_system_memory_data/0`, ...) are not registered here:
//! they fall through to OTP bytecode and reach the native workers through
//! the ordinary client/server path.

pub mod disksup;
pub mod dispatch;
pub mod nif;
pub mod proc;
pub mod util;

pub use disksup::{
    DiskUsage, Mount, df_capacity, enumerate_local_disks, enumerate_local_disks_cancellable,
    parse_mounts, statvfs_usage, usage_from_statvfs,
};
pub use dispatch::OS_MON_MODULES;
pub use nif::{
    OsMonitorEnv, config_from_env, cpu_sup_util_for_process, disksup_disk_data,
    disksup_disk_data_from, disksup_disk_info, disksup_disk_info_from, disksup_disk_info_path,
    disksup_disk_info_path_from, memory_total_alloc_bytes, memsup_memory_data_tuple,
    memsup_system_memory_data,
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

/// Retain the selected `os_mon` application callbacks in the final binary.
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        nif::bif_os_mon_init_1_shim as *const (),
        nif::bif_os_mon_stop_1_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}
