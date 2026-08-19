//! Parse and combine the configuration that starts a DREAM VM.
//!
//! DREAM keeps two configuration jobs separate. `dream.toml` configures the
//! VM itself (node identity, scheduler limits, code paths, logging, crash
//! dumps, distribution, boot behavior). `sys.config` and `.app` files
//! configure the OTP applications that run on that VM. This crate parses both,
//! validates them, and folds them into a single resolved [`VmConfig`].
//!
//! # Quick start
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
//! # Background: configuration precedence
//!
//! Each field of [`VmConfig`] resolves independently from four layered
//! sources, highest precedence first:
//!
//! 1. CLI flags and `vm.args` values (the CLI rung, via [`CliOverrides`] and
//!    [`VmFlags`]). A `+P` in `vm.args` is as authoritative as a CLI flag;
//!    use [`CliOverrides::merge_over`] when an explicit CLI option and a
//!    `vm.args` entry both set the same knob.
//! 2. Recognized environment variables ([`EnvOverrides`], e.g. `DREAM_NODE`,
//!    `ERL_CRASH_DUMP`).
//! 3. `dream.toml` ([`DreamToml`]).
//! 4. Built-in defaults that mirror OTP.
//!
//! [`DreamToml::parse`] rejects unknown keys, wrong types, and invalid values
//! so an operator typo is a loud error rather than a silently ignored
//! setting. [`EnvOverrides::from_env`] reports malformed recognized variables
//! instead of quietly choosing a lower-precedence value.
//!
//! # OTP compatibility formats
//!
//! For releases already shaped around OTP's launcher, this crate also parses
//! the formats `erl` consumes: [`load_vm_args`] reads `vm.args` (expanding
//! nested `-args_file`), [`load_sys_config`] reads `sys.config` (expanding
//! `{config, Path}` and string includes), and the `collect_*` helpers turn
//! `sys.config` and `.app` environment entries into the tuples the boot path
//! inserts into `ac_tab`. OTP's `application_controller` owns that table and
//! the application environment API; this crate only prepares the initial
//! entries.
//!
//! # Main entry points
//!
//! - [`resolve`] folds the four sources into a concrete [`VmConfig`].
//! - [`DreamToml::parse`] validates a `dream.toml` file body.
//! - [`EnvOverrides::from_env`] reads and validates recognized environment
//!   variables.
//! - [`CliOverrides`] / [`VmFlags`] carry CLI and `vm.args` values.
//! - [`load_vm_args`] / [`load_sys_config`] load OTP-format files with include
//!   expansion.
//!
//! # Related crates
//!
//! - `dreamvm-code-server` owns code-path search and module loading; this
//!   crate carries `[code] paths` but does not resolve them.
//! - `dreamvm-cli` is the composition root that calls `resolve` and threads
//!   the result into the VM boot path.
//! - `erly-config`, `erly-app-resource`, and `erly-erl-term` provide the
//!   sans-io parsers for the OTP formats this crate loads.
//!
//! # Runtime stance
//!
//! Synchronous and almost entirely sans-I/O. [`DreamToml::parse`] and the
//! `collect_*` helpers perform no file I/O; callers read the bytes and pass
//! them in. The I/O-aware loaders ([`load_vm_args`], [`load_sys_config`],
//! [`Releases::read`]) are confined to where the OTP format itself includes
//! other files. No async runtime is used: parsing and resolution happen once
//! during VM startup.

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
    BadSyncOpt, EnvTuple, collect_env_tuples_from_app, collect_env_tuples_from_sys_config,
    extract_kernel_format_depth, extract_kernel_sync_nodes,
};
pub use sys_config_include::{SysConfigIncludeError, load_sys_config};
pub use vm_args::{
    RECOGNIZED_VM_FLAGS, parse_scheduler_arg, parse_vm_flags, parse_vm_flags_checked,
    report_unrecognized_vm_flags, resolve_epmd_module, validate_mode_flag, vm_arg_value,
};
pub use vm_args_include::{VmArgsIncludeError, load_vm_args};
pub use vm_config::{
    BareNameHostError, BootConfig, BootMode, BootTable, BreakMode, CliOverrides, CodeTable,
    ConfigError, CookieMode, CrashdumpConfig, CrashdumpFormat, CrashdumpTable, DistConfig,
    DistTable, DistTlsParams, DistTlsVerify, DreamToml, EnvOverrides, EpmdMode, FilenameEncoding,
    FilenameWarningMode, HealthConfig, HealthTable, LoggingConfig, LoggingTable, NodeNameMode,
    PrintableRange, SchedulerBindType, SchedulerConfig, SchedulerTable, SecurityConfig,
    SecurityTable, SyncNodesConfig, TimeWarpMode, VmConfig, VmFlags, WarningMap,
    bare_name_host_part, node_name_contradicts_domain, resolve, substitute_env_vars,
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
