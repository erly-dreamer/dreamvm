#![forbid(unsafe_code)]

//! Build-time companion `.beam` stub synthesis for pure-Rust `#[bif]` modules
//! (`[rust] companion_modules` in `dreamvm.toml`).
//!
//! Wraps [`erly_beam::stub_synth`] and validates every synthesized `.beam`
//! container through [`crate::archive::validate_beam_bytes`] so Mix,
//! Gleam, rebar3, `code:which/1`, and `erlang:function_exported/3` discover
//! linked Rust modules like ordinary `.beam` files.

use std::path::{Path, PathBuf};

use erly_beam::stub_synth::{CompanionFnStub, CompanionStubSpec, CompanionSynthError};
use erly_etf::Term;
use erly_release::app_resource::{
    AppResourceError, from_source_bytes as parse_app_resource, render as render_app_resource,
};
use erly_symbols::Atom;

use crate::archive::{
    ArchiveValidationError, PackApplicationError, optional_directory, pack_application,
    require_directory, validate_beam_bytes,
};

pub use erly_beam::stub_synth::{is_spec_verified, stamp_spec_verified};

/// Exported function signature for a synthesized pure-Rust companion `.beam` stub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanionExportSpec {
    /// Exported Erlang function name.
    pub name: String,
    /// Exported function arity (`0..=255`).
    pub arity: u8,
    /// Optional serialized `DrmT` typespec metadata for this export.
    pub drmt_spec: Option<Vec<u8>>,
}

/// Description of one pure-Rust module to materialize as a loadable companion `.beam` stub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanionModuleInput {
    /// Erlang module name (for example `"my_rust_math"`).
    pub module: String,
    /// Exported BIF signatures to expose on the stub module.
    pub exports: Vec<CompanionExportSpec>,
    /// Whether to stamp `{dreamvm_spec_verified, [true]}` in the `Attr` chunk.
    pub spec_verified: bool,
    /// Optional Rust crate name recorded in the `rust_crate` module attribute.
    pub rust_crate: Option<String>,
}

/// Errors surfaced while synthesizing or packing companion `.beam` stubs.
#[derive(Debug, thiserror::Error)]
pub enum CompanionBuildError {
    /// Invalid Erlang atom name in module, export, or crate metadata.
    #[error("invalid Erlang atom name {name:?}: {reason}")]
    InvalidAtom {
        /// Offending string.
        name: String,
        /// Validation error message.
        reason: String,
    },
    /// Companion `.beam` container synthesis failed.
    #[error("companion .beam synthesis failed: {0}")]
    Synth(#[from] CompanionSynthError),
    /// Synthesized `.beam` failed `dreamvm-core-code` validation.
    #[error("synthesized companion .beam failed validation: {0}")]
    Validation(#[from] ArchiveValidationError),
    /// Updating the application's `.app` manifest failed.
    #[error("failed to update .app manifest: {0}")]
    AppResource(#[from] AppResourceError),
    /// The same companion module name was supplied more than once.
    #[error("companion module {0:?} is listed more than once")]
    DuplicateModule(String),
    /// The application already ships a `.beam` with a companion module's name.
    #[error(
        "companion module {module:?} collides with the application's own {path}; rename the Rust module or the Erlang one"
    )]
    ModuleConflict {
        /// Companion module name.
        module: String,
        /// The application's existing `.beam` file.
        path: PathBuf,
    },
    /// `ebin_dir` contained multiple `.app` descriptors without a target application filter.
    #[error(
        "ebin directory {dir} contains multiple .app descriptors ({found:?}); specify target_app to select which application owns the companion stubs"
    )]
    AmbiguousAppResource {
        /// The inspected `ebin/` directory.
        dir: PathBuf,
        /// Sorted list of `.app` filenames found.
        found: Vec<String>,
    },
    /// The target `.app` descriptor declared a different application name than requested.
    #[error("application descriptor {path} declares application {actual:?}, expected {expected:?}")]
    AppNameMismatch {
        /// Path to the `.app` file.
        path: PathBuf,
        /// Expected application name.
        expected: String,
        /// Declared application name inside the `.app` file.
        actual: String,
    },
    /// Packaging the staged application failed.
    #[error("failed to pack application with companion stubs: {0}")]
    Pack(#[from] PackApplicationError),
    /// Filesystem I/O failure.
    #[error("companion stub I/O error: {0}")]
    Io(#[from] std::io::Error),
}

fn parse_atom(s: &str) -> Result<Atom, CompanionBuildError> {
    Atom::from_utf8(s.as_bytes()).map_err(|err| CompanionBuildError::InvalidAtom {
        name: s.to_owned(),
        reason: err.to_string(),
    })
}

/// Synthesizes and validates deterministic companion `.beam` bytes for `input`.
///
/// # Errors
///
/// Returns [`CompanionBuildError`] when an atom name is invalid, exports are
/// duplicated, synthesis fails, or `dreamvm-core-code` validation rejects the output.
pub fn synthesize_companion_beam(
    input: &CompanionModuleInput,
) -> Result<Vec<u8>, CompanionBuildError> {
    let mod_atom = parse_atom(&input.module)?;
    let mut exports = Vec::with_capacity(input.exports.len());
    for exp in &input.exports {
        exports.push(CompanionFnStub {
            name: parse_atom(&exp.name)?,
            arity: exp.arity,
            drmt_spec: exp.drmt_spec.clone(),
        });
    }
    let mut extra_attributes = Vec::new();
    if let Some(crate_name) = &input.rust_crate {
        extra_attributes.push((
            parse_atom("rust_crate")?,
            Term::Atom(parse_atom(crate_name)?),
        ));
    }
    let spec = CompanionStubSpec {
        module: mod_atom,
        exports,
        vsn: None,
        spec_verified: input.spec_verified,
        extra_attributes,
    };
    let bytes = erly_beam::stub_synth::synthesize_companion_stub(&spec)?;
    let _ = validate_beam_bytes(&bytes)?;
    Ok(bytes)
}

/// Materializes companion `.beam` stubs into `ebin_dir`, updating the matching
/// `.app` resource's `{modules, [...]}` list if the module is not yet listed.
///
/// When `target_app` is `Some(app_name)`, only `ebin_dir/<app_name>.app` is
/// inspected and updated (verifying its declared application name matches
/// `app_name`). When `target_app` is `None`, at most one `*.app` file may
/// exist in `ebin_dir`, and it must be a regular file declaring the application
/// its file name gives; multiple `*.app` files fail closed with
/// [`CompanionBuildError::AmbiguousAppResource`].
///
/// Every stub is synthesized, the target `.app` resource parsed, and every stub
/// destination checked to be absent or a regular file before the first write,
/// so an invalid module, descriptor, or destination leaves `ebin_dir`
/// untouched. A filesystem error during the writes themselves can still leave
/// some files written. Uses write-if-changed semantics so unchanged `.beam` or
/// `.app` files keep their modification timestamps; a stub replaces an
/// existing `.beam` of the same name, so `ebin_dir` should be a directory the
/// caller generates.
///
/// # Errors
///
/// Returns [`CompanionBuildError`] on a repeated module name, synthesis,
/// validation, ambiguous or mismatched `.app` resource, `.app` parse, a stub
/// destination that is not a regular file, or filesystem read/write failure.
pub fn write_companion_stubs_to_ebin(
    ebin_dir: &Path,
    target_app: Option<&str>,
    modules: &[CompanionModuleInput],
) -> Result<Vec<PathBuf>, CompanionBuildError> {
    if modules.is_empty() {
        return Ok(Vec::new());
    }
    let mut stubs: Vec<(&str, Vec<u8>)> = Vec::with_capacity(modules.len());
    for spec in modules {
        if stubs.iter().any(|(name, _)| *name == spec.module) {
            return Err(CompanionBuildError::DuplicateModule(spec.module.clone()));
        }
        stubs.push((&spec.module, synthesize_companion_beam(spec)?));
    }

    std::fs::create_dir_all(ebin_dir)?;
    // The descriptor to update and the application name it must declare.
    let target: Option<(PathBuf, String)> = if let Some(expected_app) = target_app {
        let candidate = ebin_dir.join(format!("{expected_app}.app"));
        regular_file_exists(&candidate)?.then(|| (candidate, expected_app.to_owned()))
    } else {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(ebin_dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("app") {
                found.push(path);
            }
        }
        found.sort();
        match found.len() {
            0 => None,
            1 => {
                let path = found.remove(0);
                // The sole descriptor is held to the same rules as a named one:
                // a regular file declaring the application its file name gives.
                regular_file_exists(&path)?;
                let expected = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .filter(|stem| !stem.is_empty())
                    .ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!(
                                "application descriptor {} has no non-empty UTF-8 application name",
                                path.display()
                            ),
                        )
                    })?
                    .to_owned();
                Some((path, expected))
            }
            _ => {
                return Err(CompanionBuildError::AmbiguousAppResource {
                    dir: ebin_dir.to_path_buf(),
                    found: found
                        .into_iter()
                        .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
                        .collect(),
                });
            }
        }
    };

    let mut app_updates = Vec::new();
    if let Some((path, expected)) = target {
        let mut app = parse_app_resource(&std::fs::read(&path)?)?;
        if app.name.as_str() != expected {
            return Err(CompanionBuildError::AppNameMismatch {
                path,
                expected,
                actual: app.name.as_str().to_owned(),
            });
        }
        let before = app.modules.len();
        for (name, _) in &stubs {
            if !app.modules.iter().any(|m| m.as_str() == *name) {
                app.modules.push(parse_atom(name)?);
            }
        }
        if app.modules.len() != before {
            app_updates.push((path, render_app_resource(&app)));
        }
    }

    let beam_paths: Vec<PathBuf> = stubs
        .iter()
        .map(|(name, _)| ebin_dir.join(format!("{name}.beam")))
        .collect();
    for beam_path in &beam_paths {
        regular_file_exists(beam_path)?;
    }

    let mut written = Vec::with_capacity(stubs.len());
    for ((_, bytes), beam_path) in stubs.iter().zip(beam_paths) {
        let unchanged = match std::fs::read(&beam_path) {
            Ok(existing) => existing == *bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        if !unchanged {
            std::fs::write(&beam_path, bytes)?;
        }
        written.push(beam_path);
    }
    for (path, rendered) in app_updates {
        std::fs::write(&path, rendered.as_bytes())?;
    }
    Ok(written)
}

/// Whether `path` is an existing regular file (symlinks are not followed);
/// `Ok(false)` when it does not exist, an error when it is anything else.
fn regular_file_exists(path: &Path) -> Result<bool, CompanionBuildError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} exists and is not a regular file", path.display()),
        )
        .into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Copies an application subtree for staging. Like [`pack_application`], it
/// refuses symlinks and other entries that are neither directories nor regular
/// files instead of silently leaving them out.
fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), CompanionBuildError> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if file_type.is_file() {
            std::fs::copy(&from, &to)?;
        } else {
            return Err(PackApplicationError::UnsupportedFileType(from).into());
        }
    }
    Ok(())
}

/// Temporary companion staging tree. Removal on drop is best-effort: a failed removal
/// leaves only an unreferenced directory under the system temp dir, and the next pack
/// allocates a fresh unique name.
struct StagingTempDir(PathBuf);

impl StagingTempDir {
    fn new() -> std::io::Result<Self> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let base = std::env::temp_dir();
        for _ in 0..64 {
            let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = base.join(format!(
                "dreamvm-companion-stage-{}-{seq}",
                std::process::id()
            ));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "failed to allocate unique companion staging directory",
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for StagingTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Packages an OTP application directory (`ebin/` + optional `priv/`) while
/// synthesizing and validating `companions` into the packaged `ebin/` tree
/// without mutating `root` on disk.
///
/// # Errors
///
/// Returns [`CompanionBuildError::ModuleConflict`] when the application already
/// has a `.beam` named after a companion module, and other
/// [`CompanionBuildError`]s when synthesis, staging, `.app` update, or archive
/// packing fails.
pub fn pack_application_with_companions(
    name: impl AsRef<str>,
    version: impl AsRef<str>,
    root: impl AsRef<Path>,
    companions: &[CompanionModuleInput],
) -> Result<Vec<u8>, CompanionBuildError> {
    let name = name.as_ref();
    let version = version.as_ref();
    let root = root.as_ref();
    if companions.is_empty() {
        return Ok(pack_application(name, version, root)?);
    }
    let ebin_src = root.join("ebin");
    for companion in companions {
        let path = ebin_src.join(format!("{}.beam", companion.module));
        if path.exists() {
            return Err(CompanionBuildError::ModuleConflict {
                module: companion.module.clone(),
                path,
            });
        }
    }
    // The same root checks as `pack_application`: a real root and `ebin`
    // directory, and `priv` absent or a real directory, never a symlink.
    let priv_src = root.join("priv");
    require_directory(root, "application root").map_err(PackApplicationError::from)?;
    require_directory(&ebin_src, "application ebin").map_err(PackApplicationError::from)?;
    let has_priv = optional_directory(&priv_src).map_err(PackApplicationError::from)?;
    let staging = StagingTempDir::new()?;
    copy_dir_recursive(&ebin_src, &staging.path().join("ebin"))?;
    if has_priv {
        copy_dir_recursive(&priv_src, &staging.path().join("priv"))?;
    }
    write_companion_stubs_to_ebin(&staging.path().join("ebin"), Some(name), companions)?;
    Ok(pack_application(name, version, staging.path())?)
}
