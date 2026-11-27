//! `dreamvm config`: validate `dreamvm.toml` and inspect effective 8-rung provenance.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use dreamvm_host_runtime::config::unified::{
    SubcommandKind, UnifiedCliOverrides, UnifiedEnvOverrides, load_and_resolve_unified,
};

use crate::{EXIT_SUCCESS, EXIT_USAGE};

/// Arguments for `dreamvm config`.
#[derive(Args, Debug)]
pub struct ConfigArgs {
    /// Selected `config` subcommand (`check` or `effective`).
    #[command(subcommand)]
    pub command: ConfigSubcommand,
}

/// Subcommands under `dreamvm config`.
#[derive(Subcommand, Debug)]
pub enum ConfigSubcommand {
    /// Parse and validate `dreamvm.toml`, profiles, targets, and environment overrides without booting the VM.
    Check {
        /// Project directory containing `dreamvm.toml` (defaults to `.`).
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Explicit operator runtime config file (overrides `DREAMVM_CONFIG`).
        #[arg(long = "config", value_name = "FILE")]
        config: Option<PathBuf>,
        /// Active profile name (overrides `DREAMVM_PROFILE`).
        #[arg(long = "profile", value_name = "NAME")]
        profile: Option<String>,
        /// Target triple or family for `[targets.<target>]` resolution.
        #[arg(long = "target", value_name = "TRIPLE")]
        target: Option<String>,
        /// Ignore `dreamvm.local.toml` as in CI and `--locked` builds.
        #[arg(long = "locked")]
        locked: bool,
    },
    /// Resolve and print every configuration setting alongside its winning 8-rung provenance source.
    ///
    /// Resolution uses the daemon policy: the default profile is `prod`
    /// unless `--profile` or `DREAMVM_PROFILE` selects another.
    Effective {
        /// Project directory containing `dreamvm.toml` (defaults to `.`).
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Explicit operator runtime config file (overrides `DREAMVM_CONFIG`).
        #[arg(long = "config", value_name = "FILE")]
        config: Option<PathBuf>,
        /// Active profile name (overrides `DREAMVM_PROFILE`).
        #[arg(long = "profile", value_name = "NAME")]
        profile: Option<String>,
        /// Target triple or family for `[targets.<target>]` resolution.
        #[arg(long = "target", value_name = "TRIPLE")]
        target: Option<String>,
        /// Ignore `dreamvm.local.toml` as in CI and `--locked` builds.
        #[arg(long = "locked")]
        locked: bool,
        /// Emit structured JSON output instead of a human-readable table.
        #[arg(long = "json")]
        json: bool,
    },
}

/// Dispatches `dreamvm config {check, effective}`.
pub fn run(args: ConfigArgs) -> ExitCode {
    match args.command {
        ConfigSubcommand::Check {
            path,
            config,
            profile,
            target,
            locked,
        } => {
            let env = match UnifiedEnvOverrides::from_process_env() {
                Ok(e) => e,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::from(EXIT_USAGE);
                }
            };
            let base_toml = path.join("dreamvm.toml");
            if config.is_none() && env.config_path.is_none() && !base_toml.is_file() {
                eprintln!(
                    "error: no dreamvm.toml found in {} (run `dreamvm init` to initialize one)",
                    path.display()
                );
                return ExitCode::from(EXIT_USAGE);
            }
            let cli = UnifiedCliOverrides {
                profile,
                target,
                config_path: config,
                locked,
                ..UnifiedCliOverrides::default()
            };
            match load_and_resolve_unified(&path, SubcommandKind::Daemon, &cli, &env) {
                Ok(res) => {
                    let proj = res.effective.project_name.as_deref().unwrap_or("<unnamed>");
                    println!(
                        "ok: dreamvm.toml valid (project={proj}, runtime={}, profile={}, target={})",
                        res.effective.runtime.as_str(),
                        res.active_profile,
                        res.active_target
                    );
                    ExitCode::from(EXIT_SUCCESS)
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::from(EXIT_USAGE)
                }
            }
        }
        ConfigSubcommand::Effective {
            path,
            config,
            profile,
            target,
            locked,
            json,
        } => {
            let env = match UnifiedEnvOverrides::from_process_env() {
                Ok(e) => e,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::from(EXIT_USAGE);
                }
            };
            let cli = UnifiedCliOverrides {
                profile,
                target,
                config_path: config,
                locked,
                ..UnifiedCliOverrides::default()
            };
            match load_and_resolve_unified(&path, SubcommandKind::Daemon, &cli, &env) {
                Ok(res) => {
                    if json {
                        println!("{}", res.format_json());
                    } else {
                        print!("{}", res.format_table());
                    }
                    ExitCode::from(EXIT_SUCCESS)
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::from(EXIT_USAGE)
                }
            }
        }
    }
}
