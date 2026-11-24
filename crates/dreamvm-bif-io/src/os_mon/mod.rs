//! Native Rust readers for OTP's `os_mon` system-monitoring BIFs.

#[doc(hidden)]
pub mod core_bifs;
pub mod disksup;
#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;
pub mod proc;
pub mod util;

pub use disksup::{
    DiskUsage, Mount, df_capacity, enumerate_local_disks, enumerate_local_disks_cancellable,
    parse_mounts, statvfs_usage, usage_from_statvfs,
};
pub use proc::{
    CpuStat, LoadAvg, MemInfo, parse_loadavg, parse_meminfo, parse_proc_stat, read_loadavg,
    read_meminfo, read_proc_stat, sunify,
};
pub use util::{
    OsMonOptionError, OsMonitorEnv, UtilResult, UtilValue, config_from_env,
    cpu_sup_util_for_process, disksup_disk_data, disksup_disk_data_from, disksup_disk_info,
    disksup_disk_info_from, disksup_disk_info_path, disksup_disk_info_path_from,
    memory_total_alloc_bytes, memsup_memory_data_tuple, memsup_system_memory_data,
    sample_snapshot as sample_util_snapshot, util_rel,
};
