//! Parse and combine DREAM and OTP configuration.
//!
//! `dream.toml` configures the virtual machine itself: its node identity,
//! scheduler limits, code paths, logging, crash dumps, distribution, and boot
//! behavior. `sys.config` and `.app` files configure applications running on
//! that VM. Keeping those two jobs distinct makes it clear which component
//! owns a setting.
//!
//! # Resolving VM configuration
//!
//! ```
//! use dreamvm_config::{CliOverrides, DreamToml, EnvOverrides, VmFlags, resolve};
//!
//! let file = DreamToml::parse(
//!     r#"
//!     node = "demo@127.0.0.1"
//!     [logging]
//!     level = "info"
//!     "#,
//! )?;
//! let config = resolve(
//!     &CliOverrides::default(),
//!     &EnvOverrides::default(),
//!     &file,
//!     &VmFlags::default(),
//! );
//!
//! assert_eq!(config.node.as_deref(), Some("demo@127.0.0.1"));
//! assert_eq!(config.logging.level, "info");
//! # Ok::<(), dreamvm_config::ConfigError>(())
//! ```
//!
//! Each field resolves independently. Explicit CLI options win over validated
//! environment variables, which win over `dream.toml`, which wins over the
//! built-in default. Parsed `vm.args` values join the CLI rung; use
//! [`CliOverrides::merge_over`] when an explicit CLI option and `vm.args` both
//! provide a value.
//!
//! [`EnvOverrides::from_env`] reports malformed recognized variables rather
//! than quietly choosing a lower-precedence value. [`DreamToml::parse`] also
//! rejects unknown keys and invalid values.
//!
//! # OTP application configuration
//!
//! [`load_sys_config`] expands `sys.config` includes. The `collect_*` helpers
//! turn `sys.config` and `.app` environment entries into the tuples the boot
//! path inserts into `ac_tab`. OTP's `application_controller` owns the table
//! and the application environment API; this crate only prepares the initial
//! entries.
//!
//! Code-path resolution remains in `dreamvm-code-server`. This crate carries
//! `[code] paths`; the CLI passes `-pa`, `-pz`, and `ERL_LIBS` directly to the
//! code-path resolver.

#![forbid(unsafe_code)]

mod cgroup;
mod hosts_erlang;
mod releases;
mod seed;
mod sys_config_include;
mod vm_args;
mod vm_args_include;
mod vm_config;

pub use cgroup::{
    MemoryLimit, advisory_atom_table_size, advisory_max_processes, read_memory_limit,
};
pub use hosts_erlang::{HostsErlangError, parse_hosts_erlang, read_hosts_erlang};
pub use releases::{AppEntry, ReleaseEntry, ReleaseStatus, Releases, ReleasesError};
pub use seed::{
    BadSyncOpt, EnvTuple, LoadAppError, SeedError, collect_env_tuples_from_app,
    collect_env_tuples_from_sys_config, extract_kernel_format_depth, extract_kernel_sync_nodes,
    seed_app_env, seed_sys_config,
};
pub use sys_config_include::{SysConfigIncludeError, load_sys_config};
pub use vm_args::{
    RECOGNIZED_VM_FLAGS, parse_scheduler_arg, parse_vm_flags, parse_vm_flags_checked,
    report_unrecognized_vm_flags, resolve_epmd_module, validate_mode_flag, vm_arg_value,
};
pub use vm_args_include::{VmArgsIncludeError, load_vm_args};
pub use vm_config::{
    BootConfig, BootMode, BootTable, BreakMode, CliOverrides, CodeTable, ConfigError, CookieMode,
    CrashdumpConfig, CrashdumpFormat, CrashdumpTable, DistConfig, DistTable, DistTlsParams,
    DistTlsVerify, DreamToml, EnvOverrides, EpmdMode, FilenameEncoding, FilenameWarningMode,
    HealthConfig, HealthTable, LoggingConfig, LoggingTable, PrintableRange, SchedulerBindType,
    SchedulerConfig, SchedulerTable, SecurityConfig, SecurityTable, SyncNodesConfig, TimeWarpMode,
    VmConfig, VmFlags, WarningMap, resolve, substitute_env_vars,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn re_exports_compose_end_to_end() {
        // Smoke test that the public surface composes: parse a file and
        // resolve, confirming the resolved level reflects the file.
        let file = DreamToml::parse("[logging]\nlevel = \"info\"\n").unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.logging.level, "info");
    }
}
