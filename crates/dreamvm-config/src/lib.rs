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
//! For releases already shaped around OTP's launcher, this crate consumes
//! parsed `vm.args`, `sys.config` and `.app` resources. The CLI owns file
//! loading and include expansion using `erly-config`'s parsers. The `collect_*` helpers turn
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
//! - [`collect_env_tuples_from_sys_config`] / [`collect_env_tuples_from_app`]
//!   prepare the initial OTP application environment.
//! - [`Releases::read`] reads the installed-release registry.
//!
//! # Related crates
//!
//! - `dreamvm-code-server` owns code-path search and module loading; this
//!   crate carries `[code] paths` but does not resolve them.
//! - `dreamvm-cli` is the composition root that calls `resolve` and threads
//!   the result into the VM boot path.
//! - `erly-config`, `erly-app-resource`, and `erly-erl-term` provide the
//!   sans-io parsers for the OTP formats this crate consumes.
//!
//! # Runtime stance
//!
//! Synchronous and almost entirely sans-I/O. [`DreamToml::parse`] and the
//! `collect_*` helpers perform no file I/O; callers read the bytes and pass
//! them in. [`Releases::read`] and [`read_memory_limit`] provide synchronous filesystem
//! discovery. The CLI owns configuration file
//! and descriptor loading. No async runtime is used: parsing and resolution
//! happen once during VM startup.

#![forbid(unsafe_code)]

mod cgroup;
mod releases;
mod seed;
mod vm_args;
mod vm_config;

pub use cgroup::{
    MemoryLimit, advisory_atom_table_size, advisory_max_processes, read_memory_limit,
};
pub use releases::{AppEntry, ReleaseEntry, ReleaseStatus, Releases, ReleasesError};
pub use seed::{
    EnvTuple, collect_env_tuples_from_app, collect_env_tuples_from_sys_config, kernel_env_value,
};
pub use vm_args::{
    parse_scheduler_arg, parse_scheduler_percentage_arg, parse_vm_flags, parse_vm_flags_checked,
    report_unrecognized_vm_flags, resolve_epmd_module, validate_mode_flag, vm_arg_value,
};
pub use vm_config::{
    BareNameHostError, BootConfig, BootMode, BootTable, BreakMode, CliOverrides, CodeTable,
    ConfigError, CookieMode, CrashdumpConfig, CrashdumpFormat, CrashdumpTable, DistConfig,
    DistTable, DistTlsParams, DistTlsVerify, DreamToml, EnvOverrides, EpmdMode, FilenameEncoding,
    FilenameWarningMode, HealthConfig, HealthTable, LoggingConfig, LoggingTable, NodeNameMode,
    NodeTableGcDelay, PrintableRange, SchedulerBindType, SchedulerConfig, SchedulerTable,
    SecurityConfig, SecurityTable, TimeWarpMode, VmConfig, VmCoverageMode, VmFlags, WarningMap,
    bare_name_host_part, node_name_contradicts_domain, resolve, substitute_env_vars,
};

/// Full OTP release targeted by DREAM's `mise.toml`-pinned compatibility surface.
pub const PINNED_OTP_VERSION: &str = "29.0.5";

/// ERTS release shipped by the `mise.toml`-pinned OTP (`OTP 29.0.5` -> `erts-17.0.5`).
pub const PINNED_ERTS_VERSION: &str = "17.0.5";

/// Return the full `mise.toml`-pinned OTP release string (`"29.0.5"`).
#[must_use]
pub const fn pinned_otp_version() -> &'static str {
    PINNED_OTP_VERSION
}

/// Return the ERTS version string reported by `erlang:system_info(version)` (`"17.0.5"`).
#[must_use]
pub const fn pinned_erts_version() -> &'static str {
    PINNED_ERTS_VERSION
}

/// Return the compiled emulator build type (`"debug"` under `debug_assertions`, `"opt"` otherwise).
#[must_use]
pub const fn compiled_emulator_type() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "opt"
    }
}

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
