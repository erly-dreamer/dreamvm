//! `dreamvm check`: validate the project configuration, lint native Rust, and
//! verify BEAM specs and behaviours.
//!
//! With no phase flag inside a project, every applicable phase runs:
//! configuration, Rust lints plus `cargo check`, and BEAM compilation plus
//! spec verification. `--config`, `--lint`, and `--specs` select phases;
//! `--lint` and `--specs` given explicit paths need no manifest and build
//! nothing.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::Args;
use dreamvm_build::spec_check::{
    SpecDiagnosticKind, discover_beam_artifacts, verify_beam_artifacts_with_resolver,
};
use dreamvm_host_runtime::config::unified::{BeamProjectKind, SubcommandKind};
use serde::Serialize;

use crate::project::Project;
use crate::{EXIT_SUCCESS, EXIT_USAGE};

/// Exit status 1 when a phase finds errors.
const EXIT_CHECK_FAILED: u8 = 1;

/// Arguments for `dreamvm check`.
#[derive(Args, Debug)]
pub struct CheckArgs {
    /// Path to the `dreamvm.toml` manifest (Rung 7 base file).
    #[arg(
        long = "manifest",
        visible_alias = "manifest-path",
        value_name = "FILE"
    )]
    pub manifest_path: Option<PathBuf>,
    /// Path to an operator runtime configuration overlay (Rung 3; overrides `DREAMVM_CONFIG`).
    #[arg(long = "config", value_name = "FILE")]
    pub config_path: Option<PathBuf>,
    /// Active profile (overrides `DREAMVM_PROFILE`).
    #[arg(long = "profile", value_name = "NAME")]
    pub profile: Option<String>,
    /// Ignore `dreamvm.local.toml` (matches CI and release builds).
    #[arg(long = "locked")]
    pub locked: bool,
    /// Run only the `dreamvm.toml` configuration phase.
    #[arg(long = "only-config")]
    pub only_config: bool,
    /// Run only the native Rust lint phase (`DVM-L0xx`).
    #[arg(long = "lint")]
    pub only_lint: bool,
    /// Run only the BEAM cross-module spec and behaviour phase.
    #[arg(long = "specs")]
    pub only_specs: bool,
    /// Fail on lint findings (exit 1), and when any input was skipped (exit 3), so an
    /// unchecked tree is never a clean CI pass. Skipped inputs that leave no Rust file
    /// scanned exit 3 without it; a readable tree with no Rust files is not skipped.
    #[arg(long = "deny-lints")]
    pub deny_lints: bool,
    /// Include allow-by-default advisory lints.
    #[arg(long = "advisory")]
    pub advisory: bool,
    /// Print the explanation for a lint ID or slug (such as `DVM-L001`) and exit.
    #[arg(long = "explain-lint", visible_alias = "explain", value_name = "ID")]
    pub explain_lint: Option<String>,
    /// List the native lint catalog and exit.
    #[arg(long = "list-lints")]
    pub list_lints: bool,
    /// Stamp `-dreamvm_spec_verified(true)` onto verified clean `.beam` files on disk.
    #[arg(long = "stamp")]
    pub stamp: bool,
    /// Check existing artifacts only; skip BEAM compilation and `cargo check`.
    #[arg(long = "no-compile")]
    pub no_compile: bool,
    /// Emit machine-readable JSON spec diagnostics on stdout.
    #[arg(long = "json")]
    pub json: bool,
    /// `.rs` or `.beam` files or directories to check (no manifest needed).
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
    if args.list_lints {
        print!("{}", crate::lint_cmd::render_catalog());
        return ExitCode::from(EXIT_SUCCESS);
    }
    if let Some(query) = &args.explain_lint {
        return match crate::lint_cmd::explain(query) {
            Some(page) => {
                print!("{page}");
                ExitCode::from(EXIT_SUCCESS)
            }
            None => {
                eprintln!(
                    "dreamvm check: unknown lint {query:?}; `dreamvm check --list-lints` shows the catalog"
                );
                ExitCode::from(EXIT_USAGE)
            }
        };
    }
    match check(&args) {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("dreamvm check: {message}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn check(args: &CheckArgs) -> Result<u8, String> {
    let selected = args.only_config || args.only_lint || args.only_specs;
    let (config, lint, specs) = if selected {
        (args.only_config, args.only_lint, args.only_specs)
    } else if !args.paths.is_empty() {
        (false, true, true)
    } else {
        (true, true, true)
    };
    for path in &args.paths {
        check_path(path, lint, specs)?;
    }
    let path_only = !args.paths.is_empty() && !config;

    let project = if path_only {
        None
    } else {
        let found = Project::discover(
            args.manifest_path.as_deref(),
            args.config_path.as_deref(),
            args.profile.as_deref(),
            args.locked,
            SubcommandKind::Dev,
        )?;
        if found.is_none() && (config || !selected) {
            return Err(
                "no `dreamvm.toml` found in this directory or any parent directory; run \
                 `dreamvm init`, or check files directly with `dreamvm check --lint PATH` or \
                 `dreamvm check --specs PATH`"
                    .to_owned(),
            );
        }
        found
    };

    let mut status = EXIT_SUCCESS;
    if config && let Some(project) = &project {
        eprintln!(
            "dreamvm check: config ok ({}, profile `{}`)",
            project.manifest_path.display(),
            project.profile()
        );
    }
    if lint {
        status = status.max(lint_phase(args, project.as_ref())?);
    }
    if specs {
        status = status.max(specs_phase(args, project.as_ref())?);
    }
    Ok(status)
}

/// Admits a named path that a selected phase reads: a directory, a `.rs`
/// file when linting, or a `.beam` file when checking specs.
fn check_path(path: &Path, lint: bool, specs: bool) -> Result<(), String> {
    let shown = path.display();
    let metadata = std::fs::metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!("path `{shown}` does not exist")
        } else {
            format!("cannot read path `{shown}`: {error}")
        }
    })?;
    if metadata.is_dir() {
        return Ok(());
    }
    if !metadata.is_file() {
        return Err(format!(
            "path `{shown}` is not a regular file or a directory"
        ));
    }
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("rs") if lint => Ok(()),
        Some("beam") if specs => Ok(()),
        Some("rs") => Err(format!(
            "`{shown}` is Rust source, which only `--lint` checks; add `--lint` or name a `.beam` file or directory"
        )),
        Some("beam") => Err(format!(
            "`{shown}` is a compiled BEAM module, which only `--specs` checks; add `--specs` or name a `.rs` file or directory"
        )),
        _ => Err(format!(
            "path `{shown}` is not a `.rs` file, a `.beam` file, or a directory"
        )),
    }
}

fn lint_phase(args: &CheckArgs, project: Option<&Project>) -> Result<u8, String> {
    let (paths, manifest) = match project {
        _ if !args.paths.is_empty() => (args.paths.clone(), None),
        Some(project) => {
            let libs: Vec<PathBuf> = project
                .leaf_crates()?
                .into_iter()
                .flat_map(|leaf| lib_scan_inputs(&leaf.lib_root, &leaf.crate_dir))
                .collect();
            let manifest = project.rust_manifest();
            let dirs = lint_source_roots(libs, manifest.as_deref());
            (dirs, manifest.filter(|_| !args.no_compile))
        }
        None => (vec![PathBuf::from(".")], None),
    };
    // The scanner needs source directories and `cargo check` needs a manifest;
    // a virtual workspace root has the second without the first.
    let mut status = if paths.is_empty() {
        EXIT_SUCCESS
    } else {
        crate::lint_cmd::lint_paths(&paths, args.advisory, args.deny_lints)
    };
    if let Some(manifest) = manifest {
        let mut cargo = Command::new("cargo");
        cargo
            .args(["check", "--all-targets", "--manifest-path"])
            .arg(&manifest);
        if crate::project::run_child(cargo, "`cargo check`")? != 0 {
            status = EXIT_CHECK_FAILED;
        }
    }
    Ok(status)
}

/// What a library's lint scan names: the directory holding its declared entry file, plus the
/// entry file itself when that file is not readable, so a missing `[lib] path` is reported as
/// skipped even though the directory has other Rust files. A missing directory already says so.
fn lib_scan_inputs(lib_root: &Path, crate_dir: &Path) -> Vec<PathBuf> {
    let dir = lib_root
        .parent()
        .map_or_else(|| crate_dir.join("src"), Path::to_path_buf);
    let entry_missing = !lib_root.is_file() && dir.is_dir();
    let mut inputs = vec![dir];
    if entry_missing {
        inputs.push(lib_root.to_path_buf());
    }
    inputs
}

/// The source roots a project lint scans: every declared library root, handed to the scanner
/// as named inputs so a missing or unreadable one is reported as skipped rather than
/// disappearing, plus the root manifest's `src` directory. That one is optional (a virtual
/// workspace root has none), so only a plain absence drops it.
fn lint_source_roots(libs: Vec<PathBuf>, root_manifest: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = libs;
    if let Some(src) = root_manifest
        .and_then(Path::parent)
        .map(|dir| dir.join("src"))
        && !dirs.contains(&src)
        && !matches!(
            std::fs::metadata(&src),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        )
    {
        dirs.push(src);
    }
    dirs
}

/// The `ebin` directories of the installed OTP and Elixir that specs'
/// standard-library types (`String.t()`, `:inet.port_number()`) resolve
/// against: `[toolchain]` roots, `DREAMVM_OTP_ROOT` / `DREAMVM_ELIXIR_ROOT`,
/// or the `erl` and `elixir` found on `PATH`.
pub(crate) fn runtime_library_ebins(
    otp_root: Option<&Path>,
    elixir_root: Option<&Path>,
) -> Vec<PathBuf> {
    use dreamvm_host_runtime::toolchain_discovery::{discover_elixir_root, discover_otp_root};
    let otp = discover_otp_root(otp_root).ok().flatten();
    let elixir = discover_elixir_root(elixir_root).ok().flatten();
    let roots: Vec<&Path> = otp.iter().chain(&elixir).map(PathBuf::as_path).collect();
    dreamvm_build::spec_check::runtime_library_ebins(&roots)
}

/// Code path combining discovered host OTP/Elixir `ebin` directories with any
/// embedded OTP/Elixir runtime archives so remote standard-library types such
/// as `String.t()` resolve in standalone installs without host `elixir` on `PATH`.
///
/// # Errors
///
/// Returns the [`dreamvm_runner::RuntimeBundleError`] that rejected the
/// compiled runtime archives, for the caller to report.
pub(crate) fn runtime_library_code_path(
    otp_root: Option<&Path>,
    elixir_root: Option<&Path>,
) -> Result<dreamvm_core_code::CodePath, dreamvm_runner::RuntimeBundleError> {
    let mut code_path = dreamvm_core_code::CodePath::new();
    code_path.add_paths(runtime_library_ebins(otp_root, elixir_root));
    let bundle = dreamvm_runner::try_default_runtime_bundle()?;
    if let Some(otp) = bundle.otp_archive() {
        code_path.add_paths(otp.lib_ebin_dirs());
        code_path.add_embedded_archive(otp.clone());
    }
    if let Some(elixir) = bundle.elixir_archive() {
        code_path.add_paths(elixir.lib_ebin_dirs());
        code_path.add_embedded_archive(elixir.clone());
    }
    let files: Vec<_> = dreamvm_host_runtime::RUNNER_SUPPORT_MODULES
        .iter()
        .map(|&(module, beam)| (format!("lib/dreamvm/ebin/{module}.beam"), beam))
        .collect();
    let files: Vec<_> = files
        .iter()
        .map(|(path, beam)| (path.as_str(), *beam))
        .collect();
    let support = dreamvm_core_code::EmbeddedArchive::from_files("/__dreamvm_support__", &files);
    code_path.add_paths(support.lib_ebin_dirs());
    code_path.add_embedded_archive(support);
    dreamvm_host_runtime::add_elixir_support_path(&mut code_path);
    Ok(code_path)
}

fn specs_phase(args: &CheckArgs, project: Option<&Project>) -> Result<u8, String> {
    let roots = match project {
        _ if !args.paths.is_empty() => args.paths.clone(),
        Some(project) => {
            // A declared code path that is not there is an error, not an optional root to skip.
            if let Some(missing) = project.missing_code_paths().first() {
                return Err(format!(
                    "configured project.code_paths entry {} is not a directory",
                    missing.display()
                ));
            }
            // So is a declared application whose `ebin` is not there: skipping it would
            // report a clean check for code that was never examined.
            if let Some((name, ebin)) = project.missing_application_ebins().first() {
                return Err(format!(
                    "declared application `{name}` has no ebin directory at {}",
                    ebin.display()
                ));
            }
            if !project.has_beam_code() {
                return Ok(EXIT_SUCCESS);
            }
            if !args.no_compile {
                let projects = project.beam_projects();
                let available: Vec<_> = projects.into_iter().filter(|beam| {
                    let tool = match beam.kind {
                        BeamProjectKind::Mix => return true,
                        BeamProjectKind::Rebar3 => "rebar3",
                        BeamProjectKind::Gleam => "gleam",
                    };
                    if beam.tool.is_some() || crate::project::find_on_path(tool).is_some() {
                        return true;
                    }
                    eprintln!(
                        "dreamvm check: skipping compilation in {} because optional tool `{tool}` is not on PATH",
                        beam.dir.display()
                    );
                    false
                }).collect();
                if let Err(error) = crate::project::compile_beam_projects(
                    &available,
                    "dev",
                    &project.child_env("dev", None),
                    None,
                ) {
                    eprintln!("dreamvm check: {error}");
                    return Ok(EXIT_CHECK_FAILED);
                }
            }
            let mut roots: Vec<PathBuf> = project
                .beam_lib_dirs("dev")
                .into_iter()
                .chain(project.ebin_dirs("dev"))
                // Declared applications are scanned at their own `ebin`, not only where
                // a parent library directory happens to expose them.
                .chain(
                    project
                        .application_ebins()
                        .into_iter()
                        .map(|(_, ebin)| ebin),
                )
                .filter(|dir| dir.is_dir())
                .collect();
            let mut seen = std::collections::HashSet::new();
            roots.retain(|dir| seen.insert(dir.clone()));
            if roots.is_empty() {
                return Ok(EXIT_SUCCESS);
            }
            roots
        }
        None => vec![PathBuf::from(".")],
    };
    let artifacts = discover_beam_artifacts(&roots).map_err(|err| err.to_string())?;
    let (otp_root, elixir_root) = project.map_or((None, None), Project::toolchain_roots);
    let library = runtime_library_code_path(otp_root.as_deref(), elixir_root.as_deref()).map_err(
        |error| format!("the runtime bundle compiled into this executable is invalid: {error}"),
    )?;
    let report = match verify_beam_artifacts_with_resolver(&artifacts, args.stamp, |module| {
        library
            .resolve_module(module)
            .ok()
            .flatten()
            .map(|resolved| resolved.bytes)
    }) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("dreamvm check: {err}");
            return Ok(EXIT_CHECK_FAILED);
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
        let text = serde_json::to_string_pretty(&json_report)
            .map_err(|err| format!("JSON encode error: {err}"))?;
        println!("{text}");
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

    Ok(if report.summary.is_clean() {
        EXIT_SUCCESS
    } else {
        EXIT_CHECK_FAILED
    })
}

fn diagnostic_kind_str(kind: SpecDiagnosticKind) -> &'static str {
    match kind {
        SpecDiagnosticKind::MissingCallback => "missing_callback",
        SpecDiagnosticKind::CallbackSpecMismatch => "callback_spec_mismatch",
        SpecDiagnosticKind::UnresolvedRemoteType => "unresolved_remote_type",
        SpecDiagnosticKind::EmptySpecDomain => "empty_spec_domain",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_library_path_resolves_runner_and_elixir_support() {
        let path = runtime_library_code_path(None, None).expect("runtime library path");
        for (module, _) in dreamvm_host_runtime::RUNNER_SUPPORT_MODULES
            .iter()
            .chain(dreamvm_host_runtime::ELIXIR_SUPPORT_MODULES)
        {
            assert!(
                path.resolve_module_name_cow(module)
                    .expect("read BEAM")
                    .is_some(),
                "missing support module {module}"
            );
        }
    }

    #[test]
    fn project_lint_roots_keep_declared_libraries_and_drop_only_an_absent_root_src() {
        let tmp = tempfile::tempdir().unwrap();
        let missing_lib = tmp.path().join("crates/gone/src");
        let manifest = tmp.path().join("Cargo.toml");

        // A declared library root that does not exist stays, so the scanner reports it.
        let roots = lint_source_roots(vec![missing_lib.clone()], Some(&manifest));
        assert_eq!(roots, vec![missing_lib.clone()]);

        // The root `src` joins once it exists, and is not repeated when already declared.
        std::fs::create_dir(tmp.path().join("src")).unwrap();
        let roots = lint_source_roots(vec![missing_lib.clone()], Some(&manifest));
        assert_eq!(roots, vec![missing_lib, tmp.path().join("src")]);
        let declared = tmp.path().join("src");
        assert_eq!(
            lint_source_roots(vec![declared.clone()], Some(&manifest)),
            vec![declared]
        );

        // The scan then names the missing library instead of passing over it.
        let report = crate::lint_cmd::scan_paths(&roots, false);
        assert_eq!(report.skipped.len(), 1);
        assert!(report.skipped[0].reason.starts_with("cannot read"));
    }

    #[test]
    fn a_missing_declared_library_entry_is_skipped_even_beside_other_sources() {
        let tmp = tempfile::tempdir().unwrap();
        let crate_dir = tmp.path();
        let src = crate_dir.join("src");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(src.join("other.rs"), "fn ok() {}").unwrap();
        let custom = src.join("custom.rs");

        // `[lib] path = "src/custom.rs"` is absent: the entry is named, so the gap is reported.
        let inputs = lib_scan_inputs(&custom, crate_dir);
        assert_eq!(inputs, vec![src.clone(), custom.clone()]);
        let report = crate::lint_cmd::scan_paths(&inputs, false);
        assert_eq!(report.scanned_files, 1);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].path, custom);

        // Once it exists the directory alone covers it, and nothing is scanned twice.
        std::fs::write(&custom, "fn ok() {}").unwrap();
        let inputs = lib_scan_inputs(&custom, crate_dir);
        assert_eq!(inputs, vec![src]);
        let report = crate::lint_cmd::scan_paths(&inputs, false);
        assert_eq!((report.scanned_files, report.skipped.len()), (2, 0));
    }
}
