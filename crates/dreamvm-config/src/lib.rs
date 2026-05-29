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
//!    `sys.config` / `.app` resources into env objects and seeding them into
//!    the `ac_tab` table owned by `dreamvm-application` (B1), at boot order.
//!    `sys.config` configures *the applications running on the VM*.
//!
//! ### The env get/set surface is B1's, not a B2 BIF set
//!
//! The original scope contract anticipated this crate owning
//! `application:get_env/set_env/...` as a `#[bif]` set. **B1 subsumed that.**
//! The committed `application.beam` shim delegates `get_env`/`set_env`/
//! `unset_env`/`get_all_env`/`get_key` to `application_controller:*`, and the
//! interpreter intercepts those exports and routes them into
//! [`dreamvm_application::ApplicationController`] (the same interception pattern
//! `ets:*` uses). So the read/write path already works without a B2 BIF crate.
//!
//! B2's job at the env table is therefore *ingestion only*: seed `ac_tab`
//! **through B1's `ApplicationController` API** ([`seed_sys_config`] /
//! [`seed_app_env`]) before each `application:start`. A subsequent
//! `application:get_env` -- routed through B1's interception -- observes the
//! seeded value. No env BIF is defined here.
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
//! [`logging_threshold`] maps a resolved [`LoggingConfig`] level string to the
//! `dreamvm-logging` threshold integer the backend's `configure` takes. The
//! CLI/boot path calls `dreamvm_logging::configure(cfg.logging.ring_capacity,
//! threshold)` at VM start. This crate does not depend on `dreamvm-logging`:
//! the boot path owns the `configure` call and only needs the capacity
//! (a `usize`) and the level string from [`VmConfig`].
//!
//! ## Layer / dependencies
//!
//! Layer 7. Depends on `dreamvm-term` (4), `dreamvm-atom-table` (5),
//! `dreamvm-etf` (5, `erly_etf::Term` -> DREAM-term conversion for seeding),
//! `dreamvm-application` (7, same-layer DAG -- the `ac_tab` accessor), and
//! `dreamvm-ets` (7, the shared registry the controller's env table lives in),
//! plus the sans-io parsers `erly-config` (sys.config/vm.args) and
//! `erly-app-resource` (`.app`).
//!
//! ## Scope doc
//!
//! `docs/crates/dreamvm-config.md`.

#![forbid(unsafe_code)]

mod seed;
mod vm_args;
mod vm_config;

pub use seed::{SeedError, seed_app_env, seed_sys_config};
pub use vm_args::vm_arg_value;
pub use vm_config::{
    CliOverrides, CodeTable, ConfigError, CrashdumpConfig, CrashdumpTable, DistConfig, DistTable,
    DreamToml, EnvOverrides, LoggingConfig, LoggingTable, SchedulerConfig, SchedulerTable,
    VmConfig, resolve,
};

/// The `dreamvm-logging` threshold integer for a resolved log-level string,
/// or `None` for an unrecognised level (the caller keeps the backend default).
///
/// The integer encodes OTP's primary-level threshold the way
/// `dreamvm-logging`'s `Threshold` does: `none` = -1, `all` = 10, and the
/// eight syslog levels by severity (`emergency` = 0 .. `debug` = 7). The boot
/// path maps this onto `dreamvm_logging::Threshold` before calling
/// `configure`, keeping this crate free of a `dreamvm-logging` dependency.
///
/// OTP source: `logger_internal.hrl:72-81` (the threshold integers) and
/// `logger_server.erl:420` (default primary level `notice`).
pub fn logging_threshold(level: &str) -> Option<i8> {
    Some(match level {
        "none" => -1,
        "emergency" => 0,
        "alert" => 1,
        "critical" => 2,
        "error" => 3,
        "warning" => 4,
        "notice" => 5,
        "info" => 6,
        "debug" => 7,
        "all" => 10,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logging_threshold_maps_known_levels() {
        assert_eq!(logging_threshold("notice"), Some(5));
        assert_eq!(logging_threshold("debug"), Some(7));
        assert_eq!(logging_threshold("none"), Some(-1));
        assert_eq!(logging_threshold("all"), Some(10));
    }

    #[test]
    fn logging_threshold_rejects_unknown_level() {
        assert_eq!(logging_threshold("verbose"), None);
    }

    #[test]
    fn re_exports_compose_end_to_end() {
        // Smoke test that the public surface composes: parse a file, resolve,
        // and confirm the resolved level maps to a threshold.
        let file = DreamToml::parse("[logging]\nlevel = \"info\"\n").unwrap();
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &file);
        assert_eq!(cfg.logging.level, "info");
        assert_eq!(logging_threshold(&cfg.logging.level), Some(6));
    }
}
