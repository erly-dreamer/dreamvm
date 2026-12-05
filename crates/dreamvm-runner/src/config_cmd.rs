//! `dreamvm config`: validate `dreamvm.toml` and show each setting and where its value came from.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Subcommand};
use dreamvm_host_runtime::config::unified::{
    ManifestSearch, ResolvedDreamConfig, SubcommandKind, UnifiedCliOverrides, UnifiedEnvOverrides,
    load_and_resolve_unified,
};

use crate::{EXIT_SUCCESS, EXIT_USAGE};

/// Arguments for `dreamvm config`.
#[derive(Args, Debug)]
pub struct ConfigArgs {
    /// Selected `config` subcommand (`check` or `effective`).
    #[command(subcommand)]
    pub command: ConfigSubcommand,
}

/// Configuration selection shared by `dreamvm config check` and `dreamvm config effective`.
#[derive(Args, Debug)]
pub struct ConfigSelection {
    /// Project `dreamvm.toml` manifest path (Rung 7 base file; replaces upward discovery).
    #[arg(
        long = "manifest",
        visible_alias = "manifest-path",
        value_name = "FILE"
    )]
    manifest: Option<PathBuf>,
    /// Operator runtime configuration overlay (Rung 3; overrides `DREAMVM_CONFIG`).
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
}

/// Subcommands under `dreamvm config`.
#[derive(Subcommand, Debug)]
pub enum ConfigSubcommand {
    /// Parse and validate `dreamvm.toml`, profiles, targets, and environment overrides without booting the VM.
    ///
    /// Resolution uses the daemon policy, the same one `config effective`
    /// documents.
    Check {
        /// Configuration file and resolution options.
        #[command(flatten)]
        selection: ConfigSelection,
    },
    /// Show each setting and where its value came from.
    ///
    /// Resolution uses the daemon policy: the default profile is `prod`
    /// unless `--profile` or `DREAMVM_PROFILE` selects another.
    Effective {
        /// Configuration file and resolution options.
        #[command(flatten)]
        selection: ConfigSelection,
        /// Emit structured JSON output instead of a human-readable table.
        #[arg(long = "json")]
        json: bool,
    },
}

/// Resolve the selected configuration, returning the checked file name and the result.
fn resolve(selection: ConfigSelection) -> Result<(String, ResolvedDreamConfig), ExitCode> {
    let usage_error = |err: &dyn std::fmt::Display| {
        eprintln!("error: {err}");
        ExitCode::from(EXIT_USAGE)
    };
    let env = UnifiedEnvOverrides::from_process_env().map_err(|e| usage_error(&e))?;
    let cli = UnifiedCliOverrides {
        profile: selection.profile,
        target: selection.target,
        manifest_path: selection.manifest,
        config_path: selection.config,
        locked: selection.locked,
        ..UnifiedCliOverrides::default()
    };
    let loaded = load_and_resolve_unified(
        Path::new("."),
        ManifestSearch::Upward,
        SubcommandKind::Daemon,
        &cli,
        &env,
    )
    .map_err(|e| usage_error(&e))?;
    let Some(file) = loaded.file else {
        eprintln!(
            "error: no dreamvm.toml found in the current directory or any parent directory (run `dreamvm init` to create one, or pass --manifest FILE)"
        );
        return Err(ExitCode::from(EXIT_USAGE));
    };
    let checked = file.file_name().map_or_else(
        || file.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let resolved = loaded.resolved;
    Ok((checked, resolved))
}

/// Dispatches `dreamvm config {check, effective}`.
pub fn run(args: ConfigArgs) -> ExitCode {
    match args.command {
        ConfigSubcommand::Check { selection } => match resolve(selection) {
            Ok((checked, res)) => {
                let proj = res.effective.project_name.as_deref().unwrap_or("<unnamed>");
                println!(
                    "ok: {checked} valid (project={proj}, runtime={}, profile={}, target={})",
                    res.effective.runtime.as_str(),
                    res.active_profile,
                    res.active_target
                );
                ExitCode::from(EXIT_SUCCESS)
            }
            Err(code) => code,
        },
        ConfigSubcommand::Effective { selection, json } => match resolve(selection) {
            Ok((_, res)) => {
                if json {
                    println!("{}", res.format_json());
                } else {
                    print!("{}", res.format_table());
                }
                ExitCode::from(EXIT_SUCCESS)
            }
            Err(code) => code,
        },
    }
}
