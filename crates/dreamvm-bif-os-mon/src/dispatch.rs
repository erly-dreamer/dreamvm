//! BIF registry and runtime dispatch table for `dreamvm-bif-os-mon`.
//!
//! [`BIF_REGISTRY`] is a static array of the os_mon public-API MFAs DREAM
//! intercepts (`cpu_sup:*` / `memsup:*`). [`BifTable`] is built once at VM
//! startup by walking the registry and indexing by MFA `(module, function,
//! arity)`. The pattern mirrors `dreamvm-bif-password::dispatch` /
//! `dreamvm-bif-crypto::dispatch` exactly so the interpreter can hold this
//! registry alongside the others (it is merged into the aggregate
//! `dreamvm-bif-erlang::BifTable` in `dreamvm::build_bif_table`).

use std::collections::HashMap;

use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

pub use dreamvm_error::BifFn;

use crate::nif::{
    bif_cpu_sup_avg1_0_shim, bif_cpu_sup_avg5_0_shim, bif_cpu_sup_avg15_0_shim,
    bif_cpu_sup_nprocs_0_shim, bif_cpu_sup_util_0_shim, bif_cpu_sup_util_1_shim,
    bif_disksup_get_almost_full_threshold_0_shim, bif_disksup_get_check_interval_0_shim,
    bif_disksup_get_disk_data_0_shim, bif_disksup_get_disk_info_0_shim,
    bif_disksup_get_disk_info_1_shim, bif_disksup_set_almost_full_threshold_1_shim,
    bif_disksup_set_check_interval_1_shim, bif_memsup_get_check_interval_0_shim,
    bif_memsup_get_helper_timeout_0_shim, bif_memsup_get_memory_data_0_shim,
    bif_memsup_get_os_wordsize_0_shim, bif_memsup_get_procmem_high_watermark_0_shim,
    bif_memsup_get_sysmem_high_watermark_0_shim, bif_memsup_get_system_memory_data_0_shim,
    bif_memsup_set_check_interval_1_shim, bif_memsup_set_helper_timeout_1_shim,
    bif_memsup_set_procmem_high_watermark_1_shim, bif_memsup_set_sysmem_high_watermark_1_shim,
    bif_os_mon_init_1_shim, bif_os_mon_stop_1_shim,
};

/// A single BIF registration entry (mirrors `dreamvm-bif-crypto::BifEntry`).
pub struct BifEntry {
    /// The Erlang module (e.g. `"cpu_sup"`).
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

/// The static BIF registry for the intercepted os_mon public-API MFAs.
///
/// Each MFA + return shape is pinned to OTP source -- see `crate::nif` for the
/// citations (`cpu_sup.erl` / `memsup.erl` / `memsup.c`).
pub static BIF_REGISTRY: &[BifEntry] = &[
    // cpu_sup -- load averages from /proc/loadavg (cpu_sup.erl, the
    // {unix,linux} get_uint32_measurement clause + sunify/1).
    BifEntry {
        module: "cpu_sup",
        function: "avg1",
        arity: 0,
        cost: 5,
        func: bif_cpu_sup_avg1_0_shim,
    },
    BifEntry {
        module: "cpu_sup",
        function: "avg5",
        arity: 0,
        cost: 5,
        func: bif_cpu_sup_avg5_0_shim,
    },
    BifEntry {
        module: "cpu_sup",
        function: "avg15",
        arity: 0,
        cost: 5,
        func: bif_cpu_sup_avg15_0_shim,
    },
    BifEntry {
        module: "cpu_sup",
        function: "nprocs",
        arity: 0,
        cost: 5,
        func: bif_cpu_sup_nprocs_0_shim,
    },
    // cpu_sup -- utilization deltas over /proc/stat (cpu_sup.erl cpu_util_diff
    // / cpu_util_rel; one baseline per calling process -- see crate::util).
    BifEntry {
        module: "cpu_sup",
        function: "util",
        arity: 0,
        cost: 20,
        func: bif_cpu_sup_util_0_shim,
    },
    BifEntry {
        module: "cpu_sup",
        function: "util",
        arity: 1,
        cost: 20,
        func: bif_cpu_sup_util_1_shim,
    },
    // memsup -- memory facts from /proc/meminfo (memsup.erl ?EXT_MEM_MAP +
    // memsup.c extended_show_mem / get_basic_mem).
    BifEntry {
        module: "memsup",
        function: "get_system_memory_data",
        arity: 0,
        cost: 10,
        func: bif_memsup_get_system_memory_data_0_shim,
    },
    BifEntry {
        module: "memsup",
        function: "get_memory_data",
        arity: 0,
        cost: 10,
        func: bif_memsup_get_memory_data_0_shim,
    },
    BifEntry {
        module: "memsup",
        function: "get_os_wordsize",
        arity: 0,
        cost: 1,
        func: bif_memsup_get_os_wordsize_0_shim,
    },
    // DREAM's empty supervisor has no memsup process. The native entries below
    // preserve its public configuration API with VM-owned state.
    BifEntry {
        module: "memsup",
        function: "get_check_interval",
        arity: 0,
        cost: 1,
        func: bif_memsup_get_check_interval_0_shim,
    },
    BifEntry {
        module: "memsup",
        function: "set_check_interval",
        arity: 1,
        cost: 1,
        func: bif_memsup_set_check_interval_1_shim,
    },
    // Watermarks and helper timeout share that native configuration service.
    BifEntry {
        module: "memsup",
        function: "get_sysmem_high_watermark",
        arity: 0,
        cost: 1,
        func: bif_memsup_get_sysmem_high_watermark_0_shim,
    },
    BifEntry {
        module: "memsup",
        function: "get_procmem_high_watermark",
        arity: 0,
        cost: 1,
        func: bif_memsup_get_procmem_high_watermark_0_shim,
    },
    BifEntry {
        module: "memsup",
        function: "get_helper_timeout",
        arity: 0,
        cost: 1,
        func: bif_memsup_get_helper_timeout_0_shim,
    },
    BifEntry {
        module: "memsup",
        function: "set_sysmem_high_watermark",
        arity: 1,
        cost: 1,
        func: bif_memsup_set_sysmem_high_watermark_1_shim,
    },
    BifEntry {
        module: "memsup",
        function: "set_procmem_high_watermark",
        arity: 1,
        cost: 1,
        func: bif_memsup_set_procmem_high_watermark_1_shim,
    },
    BifEntry {
        module: "memsup",
        function: "set_helper_timeout",
        arity: 1,
        cost: 1,
        func: bif_memsup_set_helper_timeout_1_shim,
    },
    // disksup -- local disk usage via /proc/mounts + statvfs(2) (disksup.erl
    // get_disk_data/get_disk_info; native equivalent of `df -lk -x squashfs`).
    BifEntry {
        module: "disksup",
        function: "get_disk_data",
        arity: 0,
        cost: 50,
        func: bif_disksup_get_disk_data_0_shim,
    },
    BifEntry {
        module: "disksup",
        function: "get_disk_info",
        arity: 0,
        cost: 50,
        func: bif_disksup_get_disk_info_0_shim,
    },
    BifEntry {
        module: "disksup",
        function: "get_disk_info",
        arity: 1,
        cost: 50,
        func: bif_disksup_get_disk_info_1_shim,
    },
    BifEntry {
        module: "disksup",
        function: "get_check_interval",
        arity: 0,
        cost: 1,
        func: bif_disksup_get_check_interval_0_shim,
    },
    BifEntry {
        module: "disksup",
        function: "get_almost_full_threshold",
        arity: 0,
        cost: 1,
        func: bif_disksup_get_almost_full_threshold_0_shim,
    },
    BifEntry {
        module: "disksup",
        function: "set_check_interval",
        arity: 1,
        cost: 1,
        func: bif_disksup_set_check_interval_1_shim,
    },
    BifEntry {
        module: "disksup",
        function: "set_almost_full_threshold",
        arity: 1,
        cost: 1,
        func: bif_disksup_set_almost_full_threshold_1_shim,
    },
    // os_mon -- the application's supervisor init callback. Returns the OTP
    // unix SupFlags with an EMPTY child list so `application:start(os_mon)`
    // succeeds without the cpu_sup/memsup/disksup C-port gen_servers (whose
    // public API is served by the dispatch intercept). See `nif::bif_os_mon_init_1`.
    BifEntry {
        module: "os_mon",
        function: "init",
        arity: 1,
        cost: 1,
        func: bif_os_mon_init_1_shim,
    },
    BifEntry {
        module: "os_mon",
        function: "stop",
        arity: 1,
        cost: 1,
        func: bif_os_mon_stop_1_shim,
    },
];

/// The runtime BIF dispatch table for the os_mon MFAs.
///
/// Built once at VM startup from [`BIF_REGISTRY`]; maps MFA triples to
/// [`BifRef`] handles.
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// Panics in debug builds if the same MFA appears twice.
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(BIF_REGISTRY.len());
        for (idx, entry) in BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            let bif_ref = BifRef::new(idx as u32);
            let existing = by_mfa.insert(key, bif_ref);
            debug_assert!(
                existing.is_none(),
                "duplicate os_mon BIF registration for {}:{}/{} at index {idx}",
                entry.module,
                entry.function,
                entry.arity,
            );
        }
        Self { by_mfa }
    }

    /// Look up a BIF by MFA.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Retrieve the `BifEntry` for a resolved [`BifRef`].
    pub fn entry(&self, bif: BifRef) -> Option<&'static BifEntry> {
        BIF_REGISTRY.get(bif.index() as usize)
    }

    /// Dispatch a BIF call by [`BifRef`].
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::NativeOutcome, dreamvm_error::Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (os_mon registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
        match (entry.func)(args) {
            dreamvm_error::NativeOutcome::Except(e) => Err(e),
            other => Ok(other),
        }
    }
}

impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BifResolver for BifTable {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }
}

/// The os_mon modules DREAM serves natively via the dispatch-level intercept.
/// Used by `dreamvm-interp::try_intercept_os_mon` to distinguish "an os_mon
/// MFA we back" from any other module.
///
/// `cpu_sup`, `memsup` and `disksup` have their public-API MFAs served
/// natively (the /proc + statvfs backend). `os_mon` itself appears here only
/// for its `init/1` supervisor callback (the application no-op, O-6) -- all
/// other `os_mon` functions (`call/3`, `get_env/2`, `open_port/2`) are not in
/// the registry, so the intercept falls through to the real `os_mon.beam`.
pub const OS_MON_MODULES: &[&str] = &["cpu_sup", "memsup", "disksup", "os_mon"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_builds_without_duplicate_mfas() {
        let table = BifTable::new();
        // Every registered MFA resolves.
        for entry in BIF_REGISTRY {
            assert!(
                table
                    .lookup(entry.module, entry.function, entry.arity)
                    .is_some(),
                "{}:{}/{} did not resolve",
                entry.module,
                entry.function,
                entry.arity
            );
        }
    }

    #[test]
    fn os_mon_modules_match_the_registry() {
        // Every module in the registry is named in OS_MON_MODULES.
        for entry in BIF_REGISTRY {
            assert!(
                OS_MON_MODULES.contains(&entry.module),
                "{} is in the registry but not OS_MON_MODULES",
                entry.module
            );
        }
    }
}
