//! `dreamvm check`: static cross-module spec and behaviour verification (`--specs`).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;
use dreamvm_build::{SpecDiagnosticKind, discover_beam_artifacts, verify_beam_artifacts};
use dreamvm_host_runtime::config::{
    BeamProjectKind, SubcommandKind, UnifiedDreamToml, UnifiedResolveInputs, resolve_unified,
};
use serde::Serialize;

use crate::{EXIT_SUCCESS, EXIT_USAGE};

/// Exit status 1 when `--specs` finds spec/behaviour mismatches.
const EXIT_CHECK_FAILED: u8 = 1;

/// Arguments for `dreamvm check`.
#[derive(Args, Debug)]
pub struct CheckArgs {
    /// Run cross-module static spec and behaviour verification over compiled `.beam` artifacts.
    #[arg(long = "specs")]
    pub specs: bool,
    /// Optional `dreamvm.toml` manifest path used to locate BEAM application roots.
    #[arg(
        long = "manifest-path",
        visible_alias = "manifest",
        value_name = "FILE"
    )]
    pub manifest_path: Option<PathBuf>,
    /// Emit machine-readable JSON diagnostics.
    #[arg(long = "json")]
    pub json: bool,
    /// Stamp `-dreamvm_spec_verified(true)` onto verified clean `.beam` files on disk.
    #[arg(long = "stamp")]
    pub stamp: bool,
    /// Explicit `.beam` files or directories to inspect (defaults to project build directories).
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,
}

#[derive(Serialize)]
struct JsonCheckReport {
    clean: bool,
    checked_modules: usize,
    checked_specs: usize,
    checked_behaviours: usize,
    stamped_modules: Vec<String>,
    diagnostics: Vec<JsonCheckDiag>,
}

#[derive(Serialize)]
struct JsonCheckDiag {
    module: String,
    function: String,
    arity: u8,
    kind: &'static str,
    message: String,
}

/// Executes `dreamvm check`.
pub fn run(args: CheckArgs) -> ExitCode {
    if !args.specs && args.paths.is_empty() && !args.stamp && !args.json {
        eprintln!(
            "dreamvm check: specify `--specs` (e.g. `dreamvm check --specs [--stamp] [--json] [PATH...]`)"
        );
        return ExitCode::from(EXIT_USAGE);
    }

    let roots = match resolve_check_roots(&args) {
        Ok(r) => r,
        Err(msg) => {
            eprintln!("dreamvm check: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let artifacts = match discover_beam_artifacts(&roots) {
        Ok(a) => a,
        Err(err) => {
            eprintln!("dreamvm check: {err}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let report = match verify_beam_artifacts(&artifacts, args.stamp) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("dreamvm check: {err}");
            return ExitCode::from(EXIT_CHECK_FAILED);
        }
    };

    let stamped_modules: Vec<String> = report
        .artifacts
        .iter()
        .filter(|a| a.stamped_on_disk)
        .map(|a| a.module.clone())
        .collect();

    if args.json {
        let json_report = JsonCheckReport {
            clean: report.summary.is_clean(),
            checked_modules: report.summary.checked_modules,
            checked_specs: report.summary.checked_specs,
            checked_behaviours: report.summary.checked_behaviours,
            stamped_modules,
            diagnostics: report
                .summary
                .diagnostics
                .iter()
                .map(|d| JsonCheckDiag {
                    module: d.module.as_str().to_owned(),
                    function: d.function.as_str().to_owned(),
                    arity: d.arity,
                    kind: diagnostic_kind_str(d.kind),
                    message: d.message.clone(),
                })
                .collect(),
        };
        match serde_json::to_string_pretty(&json_report) {
            Ok(text) => println!("{text}"),
            Err(err) => {
                eprintln!("dreamvm check: JSON encode error: {err}");
                return ExitCode::from(crate::EXIT_INTERNAL);
            }
        }
    } else {
        for diag in &report.summary.diagnostics {
            eprintln!(
                "error[{}]: {}:{}/{}: {}",
                diagnostic_kind_str(diag.kind),
                diag.module.as_str(),
                diag.function.as_str(),
                diag.arity,
                diag.message
            );
        }
        println!(
            "dreamvm check --specs: checked {} module(s), {} diagnostic(s), {} stamped",
            report.summary.checked_modules,
            report.summary.diagnostics.len(),
            stamped_modules.len()
        );
    }

    if report.summary.is_clean() {
        ExitCode::from(EXIT_SUCCESS)
    } else {
        ExitCode::from(EXIT_CHECK_FAILED)
    }
}

fn diagnostic_kind_str(kind: SpecDiagnosticKind) -> &'static str {
    match kind {
        SpecDiagnosticKind::MissingCallback => "missing_callback",
        SpecDiagnosticKind::CallbackSpecMismatch => "callback_spec_mismatch",
        SpecDiagnosticKind::UnresolvedRemoteType => "unresolved_remote_type",
        SpecDiagnosticKind::EmptySpecDomain => "empty_spec_domain",
    }
}

fn resolve_check_roots(args: &CheckArgs) -> Result<Vec<PathBuf>, String> {
    if !args.paths.is_empty() {
        for p in &args.paths {
            if !p.exists() {
                return Err(format!("path `{}` does not exist", p.display()));
            }
        }
        return Ok(args.paths.clone());
    }

    let manifest_path = match &args.manifest_path {
        Some(p) => {
            if !p.is_file() {
                return Err(format!("manifest `{}` does not exist", p.display()));
            }
            Some(p.clone())
        }
        None => {
            let default = PathBuf::from("dreamvm.toml");
            default.is_file().then_some(default)
        }
    };

    let mut roots = Vec::new();
    let project_root = if let Some(ref mp) = manifest_path {
        let raw = std::fs::read_to_string(mp)
            .map_err(|e| format!("cannot read {}: {e}", mp.display()))?;
        let base_dir = mp
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if let Ok(doc) = UnifiedDreamToml::parse(&raw)
            && let Ok(resolved) = resolve_unified(&UnifiedResolveInputs {
                subcommand: SubcommandKind::Build,
                cli: Default::default(),
                env: Default::default(),
                runtime_file: None,
                local_file: None,
                base_file: Some(doc),
                host_target: None,
            })
        {
            let eff = &resolved.effective;
            for app in &eff.applications {
                let p = if app.path.is_absolute() {
                    app.path.clone()
                } else {
                    base_dir.join(&app.path)
                };
                if p.exists() {
                    roots.push(p);
                }
            }
            for bp in &eff.beam_projects {
                if !matches!(
                    bp.kind,
                    BeamProjectKind::Mix | BeamProjectKind::Rebar3 | BeamProjectKind::Gleam
                ) {
                    continue;
                }
                let proj_path = bp
                    .project
                    .clone()
                    .or_else(|| {
                        bp.manifest
                            .as_deref()
                            .and_then(Path::parent)
                            .filter(|p| !p.as_os_str().is_empty())
                            .map(Path::to_path_buf)
                    })
                    .unwrap_or_else(|| PathBuf::from("."));
                let abs = if proj_path.is_absolute() {
                    proj_path
                } else {
                    base_dir.join(proj_path)
                };
                push_standard_beam_subdirs(&abs, &mut roots);
            }
        }
        base_dir.to_path_buf()
    } else {
        PathBuf::from(".")
    };

    push_standard_beam_subdirs(&project_root, &mut roots);
    if roots.is_empty() {
        roots.push(project_root);
    }
    Ok(roots)
}

fn push_standard_beam_subdirs(base: &Path, out: &mut Vec<PathBuf>) {
    for rel in [
        "_build/dev/lib",
        "_build/prod/lib",
        "_build/default/lib",
        "build/dev/erlang",
        "build/erlang-shipment",
        "ebin",
    ] {
        let candidate = base.join(rel);
        if candidate.is_dir() && !out.contains(&candidate) {
            out.push(candidate);
        }
    }
}
