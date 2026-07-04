//! `dreamvm-config`: DREAM's configuration surface.
//!
//! ## What this crate is (post-B1 reconciliation)
//!
//! Two concerns that share precedence machinery and CLI wiring:
//!
//! 1. **VM configuration** ([`VmConfig`]): DREAM's own runtime knobs -- node
//!    name, cookie, `[code] paths`, `[logging]`/`[crashdump]`,
//!    scheduler/dist settings -- parsed from `dream.toml` and layered with CLI
//!    flags and environment variables. `dream.toml` configures *the VM*.
//! 2. **OTP application-env ingestion** ([`seed`]): turning parsed
//!    `sys.config` / `.app` resources into `{{env, App, Key}, Val}` ETS
//!    objects written into `ac_tab` before the OTP boot script starts. The
//!    real OTP `application_controller.beam` finds pre-populated env on first
//!    read. `sys.config` configures *the applications running on the VM*.
//!
//! ### The env get/set surface
//!
//! With ADR 0012 (Rust-AC sunset), the OTP `application_controller.beam` runs
//! directly in the interpreter and manages `ac_tab` itself. B2's job is
//! *ingestion only*: pre-seed `ac_tab` via [`seed_sys_config`] /
//! [`seed_app_env`] before the boot script starts, so the OTP controller
//! finds the operator's env on first read. No env BIF is defined here.
//!
//! ## Precedence
//!
//! VM-config fields resolve highest-first: **CLI flags, then environment
//! variables, then `dream.toml`, then built-in defaults**, each field
//! independently. See [`resolve`]. Application-env precedence (highest first)
//! is **`set_env`, then `sys.config`, then `.app` env**; see the
//! [`seed_sys_config`] / [`seed_app_env`] docs.
//!
//! ## CLI flag -> config wiring (the seam `dreamvm-cli` consumes)
//!
//! `dreamvm-cli` owns the clap flag *definitions* and stays a thin shell; this
//! crate owns the *mapping*. The CLI populates a [`CliOverrides`] from its
//! flags (`--name`/`--sname` -> `node`, `--cookie` -> `cookie`,
//! `--log-level` -> `log_level`), an [`EnvOverrides`] via
//! [`EnvOverrides::from_env`], parses `dream.toml` via [`DreamToml::parse`],
//! and calls [`resolve`].
//!
//! **Coordination with D1's code-path flags.** `-pa`/`-pz`/`ERL_LIBS` are
//! D1's territory: the CLI feeds them straight into
//! `dreamvm_code_server::CodePathSources` (`pa`/`pz`/`erl_libs`). They are NOT
//! folded into [`VmConfig::code_paths`]. [`VmConfig::code_paths`] carries only
//! the `dream.toml [code] paths` file-level rung (ADR 0010 precedence rung 3),
//! which the CLI/daemon copies into `CodePathSources::dream_toml_paths` so the
//! one path resolver in `dreamvm-code-server` sees every source in the
//! ADR-0010 order: `-pa` > `ERL_LIBS` > `dream.toml [code] paths` > `.boot
//! {path}`. This crate deliberately does not depend on `dreamvm-code-server`
//! (it only carries the parsed path list forward, per the scope doc's
//! out-of-domain note).
//!
//! `vm.args` (OTP-release compatibility) projects into the same chain at the
//! CLI rung via [`CliOverrides::from_vm_args`]; an explicit flag wins over a
//! `vm.args` entry via [`CliOverrides::merge_over`].
//!
//! ## Logging configure seam
//!
//! The CLI/boot path applies logging config by calling
//! `dreamvm_logging::configure(cfg.logging.ring_capacity, threshold)` at VM
//! start, where `threshold` is `dreamvm_logging::Threshold::from_atom_name`
//! parsed from the resolved level string. This crate does not depend on
//! `dreamvm-logging` and owns no level->int mapping: it surfaces the capacity
//! (`usize`) and the level string from [`VmConfig`]; the boot path owns the
//! `configure` call and `dreamvm-logging` owns the single canonical
//! level->threshold mapping.
//!
//! ## Layer / dependencies
//!
//! Layer 7. Depends on `dreamvm-term` (4), `dreamvm-atom-table` (5),
//! `dreamvm-etf` (5, `erly_etf::Term` -> DREAM-term conversion for seeding),
//! `dreamvm-ets` (7, same-layer DAG -- the `ac_tab` ETS table), plus the
//! sans-io parsers `erly-config` (sys.config/vm.args) and
//! `erly-app-resource` (`.app`). ADR 0012: `dreamvm-application` dep removed;
//! env seeding writes directly to ETS.
//!
//! ## Scope doc
//!
//! `docs/crates/dreamvm-config.md`.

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
    RECOGNIZED_VM_FLAGS, parse_vm_flags, report_unrecognized_vm_flags, resolve_epmd_module,
    validate_mode_flag, vm_arg_value,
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
