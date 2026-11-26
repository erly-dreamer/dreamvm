#![forbid(unsafe_code)]

//! Build-time companion `.beam` stub synthesis for pure-Rust `#[bif]` modules
//! (`[rust] companion_modules` in `dream.toml`).
//!
//! Wraps [`erly_beam::stub_synth`] and validates every synthesized `.beam`
//! container through [`crate::core_build::validate_core_beam_bytes`] so Mix,
//! Gleam, rebar3, `code:which/1`, and `erlang:function_exported/3` discover
//! linked Rust modules like ordinary `.beam` files.

use std::path::{Path, PathBuf};

use erly_beam::stub_synth::{CompanionFnStub, CompanionStubSpec, CompanionSynthError};
use erly_etf::Term;
use erly_release::app_resource::{
    AppResourceError, from_source_bytes as parse_app_resource, render as render_app_resource,
};
use erly_symbols::Atom;

use crate::core_build::{
    CorePackError, PackApplicationError, pack_application, validate_core_beam_bytes,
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
    Validation(#[from] CorePackError),
    /// Updating the application's `.app` manifest failed.
    #[error("failed to update .app manifest: {0}")]
    AppResource(#[from] AppResourceError),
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
    let _ = validate_core_beam_bytes(&bytes)?;
    Ok(bytes)
}

/// Materializes companion `.beam` stubs into `ebin_dir`, updating any present
/// `*.app` resource's `{modules, [...]}` list if the module is not yet listed.
///
/// Uses write-if-changed semantics so unchanged `.beam` or `.app` files keep
/// their modification timestamps.
///
/// # Errors
///
/// Returns [`CompanionBuildError`] on synthesis, validation, `.app` parse, or
/// filesystem write failure.
pub fn write_companion_stubs_to_ebin(
    ebin_dir: &Path,
    modules: &[CompanionModuleInput],
) -> Result<Vec<PathBuf>, CompanionBuildError> {
    if modules.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(ebin_dir)?;
    let mut written = Vec::with_capacity(modules.len());
    let mut added_names = Vec::with_capacity(modules.len());
    for spec in modules {
        let bytes = synthesize_companion_beam(spec)?;
        let beam_path = ebin_dir.join(format!("{}.beam", spec.module));
        let unchanged = std::fs::read(&beam_path).is_ok_and(|existing| existing == bytes);
        if !unchanged {
            std::fs::write(&beam_path, &bytes)?;
        }
        written.push(beam_path);
        added_names.push(spec.module.clone());
    }

    for entry in std::fs::read_dir(ebin_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("app") {
            continue;
        }
        let raw = std::fs::read(&path)?;
        let mut app = parse_app_resource(&raw)?;
        let mut changed = false;
        for name in &added_names {
            if !app.modules.iter().any(|m| m.as_str() == name) {
                app.modules.push(parse_atom(name)?);
                changed = true;
            }
        }
        if changed {
            let rendered = render_app_resource(&app);
            std::fs::write(&path, rendered.as_bytes())?;
        }
    }

    Ok(written)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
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
/// Returns [`CompanionBuildError`] when synthesis, staging, `.app` update, or
/// archive packing fails.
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
    let staging = StagingTempDir::new()?;
    let ebin_src = root.join("ebin");
    if ebin_src.is_dir() {
        copy_dir_recursive(&ebin_src, &staging.path().join("ebin"))?;
    }
    let priv_src = root.join("priv");
    if priv_src.is_dir() {
        copy_dir_recursive(&priv_src, &staging.path().join("priv"))?;
    }
    write_companion_stubs_to_ebin(&staging.path().join("ebin"), companions)?;
    Ok(pack_application(name, version, staging.path())?)
}
