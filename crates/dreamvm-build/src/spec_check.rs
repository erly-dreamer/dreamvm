#![forbid(unsafe_code)]

//! Static cross-module `.beam` `-spec` / `@spec` and `-behaviour` /
//! `@behaviour` verification and `-dreamvm_spec_verified(true)` stamping.
//!
//! Wraps [`erly_types_stdlib::beam_check`] for build-time pipelines and
//! `dreamvm check --specs`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use erly_beam::stub_synth::is_spec_verified;
use erly_beam::{BeamError, ParsedBeam};
use erly_etf::Term;
use erly_symbols::Atom;
use erly_types_stdlib::beam_check::{
    BeamModuleInput, SpecCheckError, SpecCheckSummary, check_beam_modules, verify_and_stamp_modules,
};

pub use erly_types_stdlib::beam_check::{SpecDiagnostic, SpecDiagnosticKind};

/// One compiled `.beam` file prepared for static spec/behaviour verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeamArtifactInput {
    /// On-disk path to the `.beam` file.
    pub path: PathBuf,
    /// Decoded module atom name.
    pub module: String,
    /// Raw `.beam` bytes read from `path`.
    pub beam_bytes: Vec<u8>,
}

/// Outcome for one module checked by [`verify_beam_artifacts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedArtifact {
    /// On-disk path to the `.beam` file.
    pub path: PathBuf,
    /// Module name.
    pub module: String,
    /// Resulting `.beam` bytes.
    pub beam_bytes: Vec<u8>,
    /// Whether this module passed cleanly and carries `-dreamvm_spec_verified(true)`.
    pub spec_verified: bool,
    /// Whether stamping wrote updated bytes back to `path`.
    pub stamped_on_disk: bool,
}

/// Aggregate verification and stamping report across a set of `.beam` artifacts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSpecReport {
    /// Cross-module summary (`checked_modules`, `checked_specs`, `checked_behaviours`, `diagnostics`).
    pub summary: SpecCheckSummary,
    /// Per-module verification and stamping states in deterministic order.
    pub artifacts: Vec<VerifiedArtifact>,
}

/// Fatal error preventing static spec verification from completing.
#[derive(Debug, thiserror::Error)]
pub enum SpecBuildError {
    /// Filesystem read/write failure.
    #[error("spec check I/O error at {path}: {source}")]
    Io {
        /// Path that failed I/O.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Failed to parse a `.beam` container header or chunks.
    #[error("invalid .beam artifact {path}: {source}")]
    BeamParse {
        /// Path to the malformed `.beam`.
        path: PathBuf,
        /// Underlying BEAM parser error.
        #[source]
        source: BeamError,
    },
    /// A `.beam` file parsed but its atom table is empty, so it names no module.
    #[error("{path} names no module: its atom table is empty")]
    MissingModuleName {
        /// Path to the `.beam` file.
        path: PathBuf,
    },
    /// Invalid module atom name.
    #[error("invalid module atom {module:?}: {reason}")]
    InvalidAtom {
        /// Module name string.
        module: String,
        /// Atom error message.
        reason: String,
    },
    /// Cross-module AST/Dbgi/spec verification failed fatally.
    #[error("static spec check failed: {0}")]
    SpecCheck(#[from] SpecCheckError),
}

fn is_companion_stub_beam(parsed: &ParsedBeam<'_>) -> bool {
    let Ok(Some(Term::List { ref elements, .. })) = parsed.attributes().transpose() else {
        return false;
    };
    for item in elements {
        let Term::Tuple(ref pair) = *item else {
            continue;
        };
        if pair.len() != 2 {
            continue;
        }
        let Term::Atom(key) = &pair[0] else {
            continue;
        };
        if key.as_str() == "dreamvm_companion"
            && let Term::List { elements: vals, .. } = &pair[1]
            && vals
                .iter()
                .any(|v| matches!(v, Term::Atom(a) if a.as_str() == "true"))
        {
            return true;
        }
    }
    false
}

fn collect_beam_paths_recursive(root: &Path, out: &mut Vec<PathBuf>) -> Result<(), SpecBuildError> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|source| SpecBuildError::Io {
            path: dir.clone(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| SpecBuildError::Io {
                path: dir.clone(),
                source,
            })?;
            let path = entry.path();
            let ft = entry.file_type().map_err(|source| SpecBuildError::Io {
                path: path.clone(),
                source,
            })?;
            if ft.is_dir() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                // `consolidated` holds Mix's compiler-generated copies of
                // protocol modules from Elixir and dependencies, not project code.
                if matches!(
                    name_str.as_ref(),
                    ".git" | ".dreamvm" | "target" | "node_modules" | "consolidated"
                ) {
                    continue;
                }
                stack.push(path);
            } else if ft.is_file() && path.extension().and_then(|e| e.to_str()) == Some("beam") {
                out.push(path);
            }
        }
    }
    Ok(())
}

/// Discovers compiled `.beam` artifacts under `roots` (files or directories),
/// skipping synthesized `dreamvm_companion` stub modules and returning inputs in
/// deterministic `(module, path)` order.
///
/// Directory roots are walked recursively, skipping `.git`, `.dreamvm`, `target`,
/// `node_modules`, and Mix's `consolidated` protocol subdirectories. Nested entries are classified through
/// `DirEntry::file_type`, so symlinked files and directories are not followed;
/// an explicitly supplied root is classified through `Path::is_file` / `Path::is_dir`,
/// which do follow symlinks. A root that is neither a `.beam` file nor a directory
/// contributes nothing.
///
/// Each module is checked once: when several files hold the same module name (the same
/// project compiled under two build profiles, for example), the file whose path sorts
/// first is checked and the others are skipped.
///
/// # Errors
///
/// Returns [`SpecBuildError`] when reading or parsing a `.beam` file fails, or when a
/// parsed file names no module.
pub fn discover_beam_artifacts(
    roots: &[PathBuf],
) -> Result<Vec<BeamArtifactInput>, SpecBuildError> {
    let mut candidate_paths = Vec::new();
    for root in roots {
        if root.is_file() {
            if root.extension().and_then(|e| e.to_str()) == Some("beam") {
                candidate_paths.push(root.clone());
            }
        } else if root.is_dir() {
            collect_beam_paths_recursive(root, &mut candidate_paths)?;
        }
    }
    candidate_paths.sort();
    candidate_paths.dedup();

    let mut seen_modules = BTreeSet::new();
    let mut artifacts = Vec::new();
    for path in candidate_paths {
        let beam_bytes = std::fs::read(&path).map_err(|source| SpecBuildError::Io {
            path: path.clone(),
            source,
        })?;
        let parsed =
            ParsedBeam::parse(&beam_bytes).map_err(|source| SpecBuildError::BeamParse {
                path: path.clone(),
                source,
            })?;
        if is_companion_stub_beam(&parsed) {
            continue;
        }
        let Some(mod_atom) = parsed.atoms().first() else {
            return Err(SpecBuildError::MissingModuleName { path });
        };
        let module = mod_atom.as_str().to_owned();
        if !seen_modules.insert(module.clone()) {
            continue;
        }
        artifacts.push(BeamArtifactInput {
            path,
            module,
            beam_bytes,
        });
    }
    artifacts.sort_by(|a, b| a.module.cmp(&b.module).then_with(|| a.path.cmp(&b.path)));
    Ok(artifacts)
}

/// The `ebin` directories of every application under each OTP or Elixir
/// installation root (`<root>/lib/<app>/ebin`), in a stable order, for
/// [`verify_beam_artifacts`] to resolve standard-library types against.
#[must_use]
pub fn runtime_library_ebins(roots: &[&Path]) -> Vec<PathBuf> {
    let mut ebins = Vec::new();
    for root in roots {
        let Ok(apps) = std::fs::read_dir(root.join("lib")) else {
            continue;
        };
        let mut found: Vec<PathBuf> = apps
            .flatten()
            .map(|app| app.path().join("ebin"))
            .filter(|ebin| ebin.is_dir())
            .collect();
        found.sort();
        ebins.extend(found);
    }
    ebins
}

/// Runs cross-module static spec and behaviour verification over `inputs`.
///
/// A spec that references a type of a module outside `inputs`, such as
/// `String.t()` or `Inspect.Opts.t()`, resolves against `<Module>.beam` in the
/// first of `library_ebins` that holds it (see [`runtime_library_ebins`]).
///
/// When `stamp` is `true`, clean modules whose `.beam` bytes do not yet carry
/// `{dreamvm_spec_verified, [true]}` are stamped on disk with write-if-changed
/// semantics. Each file is replaced whole, keeping its permissions, so a failed
/// write leaves the original in place. Stamping stops at the first file it cannot
/// replace; files stamped before it keep their stamp.
///
/// # Errors
///
/// Returns [`SpecBuildError`] on invalid module atoms, fatal `Dbgi`/AST decode
/// errors, or disk write failures when stamping.
pub fn verify_beam_artifacts(
    inputs: &[BeamArtifactInput],
    stamp: bool,
    library_ebins: &[PathBuf],
) -> Result<ProjectSpecReport, SpecBuildError> {
    let library = |module: &Atom| {
        let file = format!("{}.beam", module.as_str());
        library_ebins
            .iter()
            .find_map(|ebin| std::fs::read(ebin.join(&file)).ok())
    };
    let mut module_atoms = Vec::with_capacity(inputs.len());
    for item in inputs {
        let atom =
            Atom::from_utf8(item.module.as_bytes()).map_err(|err| SpecBuildError::InvalidAtom {
                module: item.module.clone(),
                reason: err.to_string(),
            })?;
        module_atoms.push(atom);
    }
    let check_inputs: Vec<BeamModuleInput<'_>> = inputs
        .iter()
        .zip(&module_atoms)
        .map(|(item, atom)| BeamModuleInput::new(atom.clone(), &item.beam_bytes))
        .collect();

    if !stamp {
        let summary = check_beam_modules(&check_inputs, &library)?;
        let mut artifacts = Vec::with_capacity(inputs.len());
        for item in inputs {
            let verified = is_spec_verified(&item.beam_bytes).unwrap_or(false);
            artifacts.push(VerifiedArtifact {
                path: item.path.clone(),
                module: item.module.clone(),
                beam_bytes: item.beam_bytes.clone(),
                spec_verified: verified,
                stamped_on_disk: false,
            });
        }
        return Ok(ProjectSpecReport { summary, artifacts });
    }

    let verified_res = verify_and_stamp_modules(&check_inputs, &library)?;
    let mut artifacts = Vec::with_capacity(inputs.len());
    for (orig, out) in inputs.iter().zip(verified_res.modules) {
        let changed = out.beam_bytes != orig.beam_bytes;
        let mut stamped_on_disk = false;
        if out.spec_verified && changed {
            replace_file(&orig.path, &out.beam_bytes).map_err(|source| SpecBuildError::Io {
                path: orig.path.clone(),
                source,
            })?;
            stamped_on_disk = true;
        }
        artifacts.push(VerifiedArtifact {
            path: orig.path.clone(),
            module: orig.module.clone(),
            beam_bytes: out.beam_bytes,
            spec_verified: out.spec_verified,
            stamped_on_disk,
        });
    }

    Ok(ProjectSpecReport {
        summary: verified_res.summary,
        artifacts,
    })
}

/// Replaces `path` with `bytes` by writing a sibling file with the same
/// permissions and renaming it over `path`, so `path` holds either its old or
/// its new contents.
fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut staged_name = std::ffi::OsString::from(".");
    staged_name.push(path.file_name().unwrap_or_default());
    staged_name.push(".stamping");
    let staged = path.with_file_name(staged_name);
    let result = std::fs::metadata(path).and_then(|meta| {
        std::fs::write(&staged, bytes)?;
        std::fs::set_permissions(&staged, meta.permissions())?;
        std::fs::rename(&staged, path)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    result
}
