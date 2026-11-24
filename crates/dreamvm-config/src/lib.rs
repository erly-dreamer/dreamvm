//! Parse and combine the configuration that builds, runs, and boots a DREAM VM.
//!
//! DREAM separates VM and build orchestration from OTP application environment:
//! - `dream.toml` (with `[profiles.<name>]`, `[targets.<target>]`, `dream.local.toml`, and
//!   external `--config` / `DREAM_CONFIG`) configures project orchestration, Cargo invocation,
//!   build codegen/tree-shaking, dev-loop behavior, VM schedulers, memory/table limits,
//!   distribution, logging, and observability;
//! - `sys.config` and `.app` files configure the OTP applications running on that VM;
//! - `Cargo.toml` + `Cargo.lock` own Rust crate dependencies, and `mix.exs` / `gleam.toml` /
//!   `rebar.config` own BEAM package dependencies.
//!
//! # Quick start
//!
//! ```
//! use dreamvm_config::{
//!     SubcommandKind, UnifiedDreamToml, UnifiedResolveInputs, resolve_unified,
//! };
//!
//! let base = UnifiedDreamToml::parse(
//!     r#"
//!     [project]
//!     name = "demo"
//!     runtime = "elixir"
//!
//!     [limits]
//!     max_memory = "2GiB"
//!
//!     [profiles.prod]
//!     logging = { format = "json" }
//!     "#,
//! )?;
//!
//! let resolved = resolve_unified(&UnifiedResolveInputs {
//!     subcommand: SubcommandKind::Daemon,
//!     base_file: Some(base),
//!     ..Default::default()
//! })?;
//!
//! assert_eq!(resolved.effective.log_format, "json");
//! # Ok::<(), dreamvm_config::UnifiedConfigError>(())
//! ```
//!
//! # Configuration precedence
//!
//! [`resolve_unified`] resolves every field independently across eight deterministic rungs,
//! highest precedence first:
//!
//! 1. CLI flags (`--schedulers`, `--log-level`, `--name`, ...).
//! 2. Recognized environment variables (`DREAM_LOG_LEVEL`, `DREAM_MAX_MEMORY`, `DREAM_NODE`, ...).
//! 3. External runtime file (`--config <path>` or `DREAM_CONFIG=<path>`).
//! 4. Local override (`dream.local.toml` in `dev` / `run`; ignored in `build` and `--locked`).
//! 5. Matching `[targets.<triple_or_family>]` tables in `dream.toml`.
//! 6. Active `[profiles.<profile>]` table in `dream.toml` (`--profile` > `DREAM_PROFILE` >
//!    subcommand default).
//! 7. Base tables in `dream.toml`.
//! 8. Built-in VM defaults.
//!
//! Unknown keys, malformed human byte/duration strings, partial TLS or rotation policies, and
//! missing explicit `DREAM_CONFIG` paths fail loudly rather than silently falling back.

#![forbid(unsafe_code)]

mod seed;
pub mod unified;
mod vm_args;
mod vm_config;

pub use erly_release::{
    LibEntry as AppEntry, ReleaseEntry, ReleaseError as ReleasesError, ReleaseStatus,
    ensure_releases, parse_releases, print_releases, read_releases, write_releases,
    write_releases_atomic,
};
pub use seed::{
    EnvTuple, collect_env_tuples_from_app, collect_env_tuples_from_sys_config, kernel_env_value,
};
pub use unified::{
    BeamBuildSpec, BeamProjectKind, BuildAllocator, BuildCodegen, BuildTable, ByteSize,
    ClusterTopology, ConfigOverlay, ConfigRung, DetectedProjectLayout, DevTable, DistTransport,
    DurationSpec, EffectiveDreamConfig, EffectiveJsonValue, EffectiveSettingEntry, LimitsTable,
    NodeTable, NodeTlsTable, ObservabilityTable, ProjectApplicationSpec, ProjectRuntime,
    ProjectTable, ResolvedDreamConfig, RustBuildTool, RustTable, SubcommandKind, TreeShakeMode,
    UnifiedCliOverrides, UnifiedConfigError, UnifiedCrashdumpTable, UnifiedDreamToml,
    UnifiedEnvOverrides, UnifiedEpmdMode, UnifiedLoggingTable, UnifiedResolveInputs,
    VmRuntimeTable, detect_project_layout, generate_starter_dream_toml, host_target_triple,
    init_dream_toml_in_dir, load_and_resolve_unified, render_starter_dream_toml, resolve_unified,
    target_key_specificity,
};
pub use vm_args::{
    parse_scheduler_arg, parse_scheduler_percentage_arg, parse_vm_flags, parse_vm_flags_checked,
    report_unrecognized_vm_flags, resolve_epmd_module, validate_mode_flag, vm_arg_value,
};
pub use vm_config::{
    BareNameHostError, BootConfig, BootMode, BootTable, BreakMode, CliOverrides, CodeTable,
    ConfigError, CookieMode, CrashdumpConfig, CrashdumpFormat, CrashdumpTable,
    DEFAULT_SLICE_REDUCTIONS, DistConfig, DistTable, DistTlsParams, DistTlsVerify, DreamToml,
    EnvOverrides, EpmdMode, FilenameEncoding, FilenameWarningMode, HealthConfig, HealthTable,
    LoggingConfig, LoggingTable, NodeNameMode, NodeTableGcDelay, PrintableRange, SchedulerBindType,
    SchedulerConfig, SchedulerTable, SecurityConfig, SecurityTable, SlicePolicyConfig,
    TimeWarpMode, VmConfig, VmCoverageMode, VmFlags, WarningMap, bare_name_host_part,
    node_name_contradicts_domain, resolve, substitute_env_vars,
};

/// Full OTP release targeted by DREAM's `mise.toml`-pinned compatibility surface.
pub const PINNED_OTP_VERSION: &str = "29.1.2";

/// ERTS release shipped by the `mise.toml`-pinned OTP (`OTP 29.1.2` -> `erts-17.1.1`).
pub const PINNED_ERTS_VERSION: &str = "17.1.1";

/// Return the full `mise.toml`-pinned OTP release string (`"29.1.2"`).
#[must_use]
pub const fn pinned_otp_version() -> &'static str {
    PINNED_OTP_VERSION
}

/// Return the ERTS version string reported by `erlang:system_info(version)` (`"17.1.1"`).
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
