//! `dreamvm config`: validate `dreamvm.toml` and show each setting and where its value came from.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use dreamvm_host_runtime::config::unified::{ResolvedDreamConfig, UnifiedCliOverrides};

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
    /// unless `--profile` or `DREAMVM_PROFILE` selects another. An OTP release
    /// found as `dreamvm daemon` finds it (`DREAMVM_RELEASE_ROOT`, or the tree
    /// around this executable) supplies its `vm.args`, `sys.config`, and cookie.
    Effective {
        /// Configuration file and resolution options.
        #[command(flatten)]
        selection: ConfigSelection,
        /// Emit structured JSON output instead of a human-readable table.
        #[arg(long = "json")]
        json: bool,
    },
}

/// Resolve the selected configuration, returning the checked file name and the
/// result. `read_cookie` also reads a configured cookie file.
fn resolve(
    selection: ConfigSelection,
    read_cookie: bool,
) -> Result<(String, ResolvedDreamConfig), ExitCode> {
    let cli = UnifiedCliOverrides {
        profile: selection.profile,
        target: selection.target,
        manifest_path: selection.manifest,
        config_path: selection.config,
        locked: selection.locked,
        ..UnifiedCliOverrides::default()
    };
    let loaded =
        crate::daemon_cmd::config::resolve_for_inspection(cli, read_cookie).map_err(|err| {
            eprintln!("error: {err}");
            ExitCode::from(EXIT_USAGE)
        })?;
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
        ConfigSubcommand::Check { selection } => match resolve(selection, false) {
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
        ConfigSubcommand::Effective { selection, json } => match resolve(selection, true) {
            Ok((_, res)) => {
                let rendered = if json {
                    format!("{}\n", res.format_json())
                } else {
                    res.format_table()
                };
                if let Err(error) = crate::write_stdout_report(rendered.as_bytes()) {
                    eprintln!("error: cannot write the effective configuration to stdout: {error}");
                    return ExitCode::FAILURE;
                }
                ExitCode::from(EXIT_SUCCESS)
            }
            Err(code) => code,
        },
    }
}
