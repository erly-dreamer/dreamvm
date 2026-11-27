//! `dreamvm config`: validate `dreamvm.toml` and show each setting and where its value came from.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use dreamvm_host_runtime::config::unified::{
    SubcommandKind, UnifiedCliOverrides, UnifiedEnvOverrides, discover_project_root,
    load_and_resolve_unified_from_dir,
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
        /// Project directory or config file to inspect (walks upward up to `.git` from the given directory (or current directory)).
        path: Option<PathBuf>,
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
    /// Show each setting and where its value came from.
    ///
    /// Resolution uses the daemon policy: the default profile is `prod`
    /// unless `--profile` or `DREAMVM_PROFILE` selects another.
    Effective {
        /// Project directory or config file to inspect (walks upward up to `.git` from the given directory (or current directory)).
        path: Option<PathBuf>,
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

fn prepare_config_target(
    path: Option<PathBuf>,
    config: Option<PathBuf>,
    env_config: Option<&std::path::Path>,
) -> Result<(PathBuf, bool, Option<PathBuf>), ExitCode> {
    let has_explicit_override = config.is_some() || env_config.is_some();
    if !has_explicit_override
        && let Some(ref explicit_path) = path
        && !explicit_path.exists()
    {
        eprintln!(
            "error: configuration path does not exist: {}",
            explicit_path.display()
        );
        return Err(ExitCode::from(EXIT_USAGE));
    }
    let explicit_path_given = path.is_some() && !has_explicit_override;
    let (start_dir, effective_cli_config) = match path {
        Some(p) if p.is_file() => {
            let dir = p
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let cfg = config.or(Some(p));
            (dir, cfg)
        }
        Some(p) => (p, config),
        None => (PathBuf::from("."), config),
    };
    ensure_manifest_present_unless_explicit(
        &start_dir,
        effective_cli_config.as_deref(),
        env_config,
    )?;
    Ok((start_dir, explicit_path_given, effective_cli_config))
}

fn ensure_manifest_present_unless_explicit(
    start_dir: &std::path::Path,
    cli_config: Option<&std::path::Path>,
    env_config: Option<&std::path::Path>,
) -> Result<(), ExitCode> {
    if cli_config.is_some() || env_config.is_some() {
        return Ok(());
    }
    match discover_project_root(start_dir) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => {
            eprintln!(
                "error: no dreamvm.toml found in {} or any parent directory (run `dreamvm init` to initialize one)",
                start_dir.display()
            );
            Err(ExitCode::from(EXIT_USAGE))
        }
        Err(err) => {
            eprintln!("error: {err}");
            Err(ExitCode::from(EXIT_USAGE))
        }
    }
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
            let (start_dir, explicit_path_given, config) =
                match prepare_config_target(path, config, env.config_path.as_deref()) {
                    Ok(v) => v,
                    Err(code) => return code,
                };
            let cli = UnifiedCliOverrides {
                profile,
                target,
                config_path: config,
                locked,
                ..UnifiedCliOverrides::default()
            };
            let checked_label = cli
                .config_path
                .as_deref()
                .or(env.config_path.as_deref())
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "dreamvm.toml".to_owned());
            match load_and_resolve_unified_from_dir(
                &start_dir,
                explicit_path_given,
                SubcommandKind::Daemon,
                &cli,
                &env,
            ) {
                Ok((_dir, res)) => {
                    let proj = res.effective.project_name.as_deref().unwrap_or("<unnamed>");
                    println!(
                        "ok: {checked_label} valid (project={proj}, runtime={}, profile={}, target={})",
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
            let (start_dir, explicit_path_given, config) =
                match prepare_config_target(path, config, env.config_path.as_deref()) {
                    Ok(v) => v,
                    Err(code) => return code,
                };
            let cli = UnifiedCliOverrides {
                profile,
                target,
                config_path: config,
                locked,
                ..UnifiedCliOverrides::default()
            };
            match load_and_resolve_unified_from_dir(
                &start_dir,
                explicit_path_given,
                SubcommandKind::Daemon,
                &cli,
                &env,
            ) {
                Ok((_dir, res)) => {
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
