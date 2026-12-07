//! Parse and combine the configuration that builds, runs, and boots a DREAM VM.
//!
//! DREAM separates VM and build orchestration from OTP application environment:
//! - `dreamvm.toml` (with `[profiles.<name>]`, `[targets.<target>]`, `dreamvm.local.toml`, and
//!   external `--config` / `DREAMVM_CONFIG`) configures project orchestration, Cargo invocation,
//!   build codegen/tree-shaking, dev-loop behavior, VM schedulers, memory/table limits,
//!   distribution, logging, and observability;
//! - `sys.config` and `.app` files configure the OTP applications running on that VM;
//! - `Cargo.toml` + `Cargo.lock` own Rust crate dependencies, and `mix.exs` / `gleam.toml` /
//!   `rebar.config` own BEAM package dependencies.
//!
//! # Quick start
//!
//! ```
//! use dreamvm_host_runtime::config::{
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
//! # Ok::<(), dreamvm_host_runtime::config::UnifiedConfigError>(())
//! ```
//!
//! # Configuration precedence
//!
//! [`resolve_unified`] resolves every field independently across eight deterministic rungs,
//! highest precedence first:
//!
//! 1. CLI flags (`--schedulers`, `--log-level`, `--name`, ...).
//! 2. Recognized environment variables (`DREAMVM_LOG_LEVEL`, `DREAMVM_MAX_MEMORY`, `DREAMVM_NODE`, ...).
//! 3. External runtime file (`--config <path>` or `DREAMVM_CONFIG=<path>`).
//! 4. Local override (`dreamvm.local.toml` in `dev`, `run`, `test`, and unlocked
//!    `daemon`; ignored in `build` and under `--locked`).
//! 5. Matching `[targets.<triple_or_family>]` tables in `dreamvm.toml`.
//! 6. Active `[profiles.<profile>]` table in `dreamvm.toml` (`--profile` > `DREAMVM_PROFILE` >
//!    subcommand default).
//! 7. Base tables in `dreamvm.toml`.
//! 8. Built-in VM defaults.
//!
//! Unknown keys, malformed human byte/duration strings, partial TLS or rotation policies, and
//! missing explicit `DREAMVM_CONFIG` paths fail loudly rather than silently falling back.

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
    DurationSpec, EffectiveDreamConfig, EffectiveJsonValue, EffectiveSettingEntry, LaunchContext,
    LaunchOverrides, LimitsTable, LoadedConfig, ManifestSearch, MixBuild, NodeTable, NodeTlsTable,
    ObservabilityTable, ProjectApplicationSpec, ProjectRoot, ProjectRuntime, ProjectTable,
    RedactedTomlError, ReleaseConfigDefaults, ReleaseDistribution, ResolvedDreamConfig,
    RustBuildTool, RustTable, SubcommandKind, TestSimScenarioSpec, TestTable, TomlErrorClass,
    ToolchainTable, TreeShakeMode, UnifiedCliOverrides, UnifiedConfigError, UnifiedCrashdumpTable,
    UnifiedDreamToml, UnifiedEnvOverrides, UnifiedEpmdMode, UnifiedLoggingTable,
    UnifiedResolveInputs, VmRuntimeTable, detect_project_layout, discover_project_root,
    generate_starter_dream_toml, host_target_triple, init_dreamvm_toml_in_dir, is_sensitive_field,
    load_and_resolve_launch, load_and_resolve_unified, render_starter_dream_toml, resolve_launch,
    resolve_unified, target_key_specificity,
};
pub use vm_args::{
    FlagSupport, flag_operands_are_text, is_flag_token, launch_node, launcher_operand_count,
    launcher_operand_missing, parse_otp_prefix_i64, parse_vm_flags, parse_vm_flags_checked,
    project_launch_stream, report_unrecognized_vm_flags, resolve_epmd_module, validate_mode_flag,
    vm_arg_value, vm_flag_support,
};
pub use vm_config::{
    BareNameHostError, BootConfig, BootMode, BreakMode, ConfigError, CookieMode, CookieSource,
    CrashdumpConfig, CrashdumpFormat, DEFAULT_SLICE_REDUCTIONS, DistConfig, DistTlsParams,
    DistTlsVerify, EpmdMode, FilenameEncoding, FilenameWarningMode, HealthConfig, LoggingConfig,
    NodeNameMode, NodeTableGcDelay, PrintableRange, ReleaseConfig, SchedulerBindType,
    SchedulerConfig, SchedulerCountOp, SecurityConfig, SlicePolicyConfig, TimeWarpMode, VmConfig,
    VmCoverageMode, VmFlags, WarningMap, bare_name_host_part, node_name_contradicts_domain,
    substitute_env_vars,
};

pub use crate::config_pins::*;

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn re_exports_compose_end_to_end() {
        let base = UnifiedDreamToml::parse("[logging]\nlevel = \"info\"\n").unwrap();
        let resolved = resolve_unified(&UnifiedResolveInputs {
            subcommand: SubcommandKind::Daemon,
            base_file: Some(base),
            ..Default::default()
        })
        .unwrap();
        let cfg = resolved.to_vm_config(Path::new("."), &VmFlags::default(), None);
        assert_eq!(cfg.logging.level, "info");
    }
}
