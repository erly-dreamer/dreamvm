//! Build-time `.text` AOT `.o` object emission and `src/aot_modules.rs` generation for
//! `dreamvm build --codegen aot | aot-only | aot-closed`.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_build::aot::{
    AotBuildMode, AotCompileOptions, build_bundle_aot_frozen_atoms,
    compile_bundle_aot_objects_with_options, emit_aot_build_rs_with_frozen_atoms,
    emit_aot_modules_rs_with_frozen_atoms, parse_aot_target_triple,
};
use dreamvm_core_word::FrozenAtomBase;
use dreamvm_host_runtime::config::unified::BuildCodegen;

use super::snapshot::load_materialized_runtime_bundle;
use super::{BuildManifest, GenerationBackup};

/// Returns `true` when `manifest` and `rust_target` emit `src/aot_modules.rs` and `.dreamvm/aot/*.o`.
pub(super) fn manifest_emits_aot_module(
    manifest: &BuildManifest,
    has_beam_std: bool,
    rust_target: &str,
) -> bool {
    manifest.build.codegen != BuildCodegen::Jit
        && has_beam_std
        && manifest.runtime.profile != super::ManifestRuntimeProfile::None
        && parse_aot_target_triple(rust_target)
            .ok()
            .flatten()
            .is_some()
}

/// Inputs for [`emit_aot_artifacts`].
pub(super) struct AotEmitInputs<'a> {
    pub manifest: &'a BuildManifest,
    pub crate_dir: &'a Path,
    pub has_beam_std: bool,
    pub rust_target: &'a str,
    pub snapshot_frozen_atoms: Option<Arc<FrozenAtomBase>>,
    /// The frozen-atom table carried by the embedded bundle, if any. A
    /// standalone build (`snapshot_frozen_atoms: None`) decodes it, and a
    /// table that does not decode fails the build.
    pub carried_frozen_seed: Option<&'static [u8]>,
    pub otp_archive_bytes: Option<&'a [u8]>,
    pub elixir_archive_bytes: Option<&'a [u8]>,
    pub extra_exclude_modules: &'a BTreeSet<String>,
}

/// The result of one AOT generation: the `build.rs` source that links the new
/// objects (`None` when AOT codegen is inactive) and the previous generation's
/// leftovers, which are retired only once the generation has committed.
#[derive(Debug)]
#[must_use = "stale AOT outputs are retired by `StaleAotArtifacts::remove` after the generation commits"]
pub(super) struct AotArtifacts {
    pub build_rs: Option<String>,
    pub stale: StaleAotArtifacts,
}

/// Generated AOT files the new generation no longer names. The previous
/// `build.rs` still links them, so they stay until the new generation commits.
#[derive(Debug)]
#[must_use = "stale AOT outputs are only removed by `remove`"]
pub(super) struct StaleAotArtifacts {
    aot_dir: PathBuf,
    /// `src/aot_modules.rs`, when the generation emits no AOT module at all.
    retired_module: Option<PathBuf>,
    /// Files in `aot_dir` that stay. Empty means the whole directory goes.
    keep: BTreeSet<PathBuf>,
}

impl StaleAotArtifacts {
    /// Every AOT output of `crate_dir` goes: this build emits no AOT artifacts.
    fn all(crate_dir: &Path) -> Self {
        Self {
            aot_dir: crate_dir.join(".dreamvm/aot"),
            retired_module: Some(crate_dir.join("src/aot_modules.rs")),
            keep: BTreeSet::new(),
        }
    }

    /// Removes the retired objects (and module). Call only after the generation
    /// that wrote the new `build.rs` has committed.
    pub(super) fn remove(self) -> Result<(), String> {
        if self.keep.is_empty() {
            super::remove_generated_directory(&self.aot_dir).map_err(|e| e.to_string())?;
        } else {
            super::remove_stale_generated_entries(&self.aot_dir, &self.keep)
                .map_err(|e| e.to_string())?;
        }
        match self.retired_module {
            Some(module) => super::remove_generated_file(&module),
            None => Ok(()),
        }
    }
}

/// Compiles eligible `.beam` modules into `<crate_dir>/.dreamvm/aot/<stem>.o`, writes
/// `<crate_dir>/src/aot_modules.rs`, and returns the `build.rs` source when AOT codegen is active.
///
/// Every file written goes through `generation`, and nothing the previous generation's
/// `build.rs` links is removed here: the caller writes the new `build.rs`, commits, then calls
/// [`StaleAotArtifacts::remove`].
pub(super) fn emit_aot_artifacts(
    inputs: AotEmitInputs<'_>,
    generation: &mut GenerationBackup,
) -> Result<AotArtifacts, String> {
    let AotEmitInputs {
        manifest,
        crate_dir,
        has_beam_std,
        rust_target,
        snapshot_frozen_atoms,
        carried_frozen_seed,
        otp_archive_bytes,
        elixir_archive_bytes,
        extra_exclude_modules,
    } = inputs;
    if manifest.build.codegen == BuildCodegen::Jit
        || !has_beam_std
        || manifest.runtime.profile == super::ManifestRuntimeProfile::None
    {
        return Ok(no_aot_artifacts(crate_dir));
    }

    let Some(triple) = parse_aot_target_triple(rust_target).map_err(|e| e.to_string())? else {
        return Ok(no_aot_artifacts(crate_dir));
    };

    // Name the selected mode in bundle errors, not the plain `aot` flag: the
    // same preparation runs for `aot`, `aot-only` and `aot-closed`.
    let codegen_flag = format!("--codegen {}", manifest.build.codegen.as_str());
    let Some(runtime_bundle) = load_materialized_runtime_bundle(
        manifest,
        crate_dir,
        otp_archive_bytes,
        elixir_archive_bytes,
        &codegen_flag,
    )?
    else {
        return Ok(no_aot_artifacts(crate_dir));
    };

    let (frozen_atoms, standalone_frozen) = match snapshot_frozen_atoms {
        Some(snap) => (snap, false),
        None => {
            #[cfg(feature = "embedded-otp")]
            let base_opt =
                decode_carried_frozen_seed(manifest.runtime.profile, carried_frozen_seed)?;
            #[cfg(not(feature = "embedded-otp"))]
            let base_opt: Option<FrozenAtomBase> = {
                debug_assert!(
                    carried_frozen_seed.is_none(),
                    "a carried frozen seed requires the embedded-otp feature"
                );
                None
            };
            let built = build_bundle_aot_frozen_atoms(&runtime_bundle, base_opt.as_ref())
                .map_err(|e| e.to_string())?;
            (built, true)
        }
    };
    let mode = match manifest.build.codegen {
        BuildCodegen::AotClosed => AotBuildMode::ClosedWorld,
        BuildCodegen::Aot | BuildCodegen::AotOnly => AotBuildMode::OpenWorld,
        BuildCodegen::Jit => unreachable!(),
    };

    let mut exclude_modules: BTreeSet<String> = manifest
        .rust
        .companion_modules
        .iter()
        .flatten()
        .cloned()
        .collect();
    exclude_modules.extend(extra_exclude_modules.iter().cloned());
    let aot_options = AotCompileOptions {
        target_features: Some(super::generated_runner_features(manifest)),
        exclude_modules,
        exclude_user_nif_modules: !manifest.native.crates.is_empty()
            || manifest.rust.manifest.is_some(),
    };
    let report = compile_bundle_aot_objects_with_options(
        &runtime_bundle,
        &frozen_atoms,
        Some(triple),
        mode,
        &aot_options,
    )
    .map_err(|e| e.to_string())?;
    for failure in &report.load_failures {
        eprintln!(
            "dreamvm build: warning: module {} is not compiled ahead of time because DREAM cannot load it: {}",
            failure.module, failure.reason
        );
    }

    let emit_frozen_file = standalone_frozen && !report.objects.is_empty();
    let aot_dir = crate_dir.join(".dreamvm/aot");
    let aot_mod_src = emit_aot_modules_rs_with_frozen_atoms(&report.objects, emit_frozen_file);
    let aot_mod_path = crate_dir.join("src/aot_modules.rs");
    let mut keep = BTreeSet::new();
    if report.objects.is_empty() {
        write_aot_module(generation, &aot_mod_path, &aot_mod_src)?;
    } else {
        super::ensure_generated_subdirectory(crate_dir, &[".dreamvm", "aot"]).map_err(|e| {
            format!(
                "cannot create generated AOT object directory {}: {e}",
                aot_dir.display()
            )
        })?;
        let mut files: Vec<(PathBuf, &[u8])> = report
            .objects
            .iter()
            .map(|obj| {
                (
                    aot_dir.join(format!("{}.o", obj.stem)),
                    obj.object_bytes.as_slice(),
                )
            })
            .collect();
        if emit_frozen_file {
            files.push((aot_dir.join("frozen_atoms.bin"), frozen_atoms.as_bytes()));
        }
        // Objects first, then the module that consumes them. The previous
        // generation's objects stay until the new generation has committed.
        for (path, bytes) in &files {
            generation
                .replace(path, bytes)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            keep.insert(path.clone());
        }
        write_aot_module(generation, &aot_mod_path, &aot_mod_src)?;
    }

    Ok(AotArtifacts {
        build_rs: Some(emit_aot_build_rs_with_frozen_atoms(
            &report.objects,
            emit_frozen_file,
        )),
        stale: StaleAotArtifacts {
            aot_dir,
            retired_module: None,
            keep,
        },
    })
}

/// No AOT objects this build: every previous AOT output is stale, and the
/// static `build.rs` replaces the one that links them.
fn no_aot_artifacts(crate_dir: &Path) -> AotArtifacts {
    AotArtifacts {
        build_rs: None,
        stale: StaleAotArtifacts::all(crate_dir),
    }
}

fn write_aot_module(
    generation: &mut GenerationBackup,
    path: &Path,
    source: &str,
) -> Result<(), String> {
    generation
        .replace(path, source.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Decodes the frozen-atom seed a standalone AOT build carries from the
/// embedded bundle under the selected runtime profile. A carried table that
/// does not decode is a packaging fault, so it fails the build rather than
/// silently rebuilding the table from the runtime bundle.
#[cfg(feature = "embedded-otp")]
pub(super) fn decode_carried_frozen_seed(
    profile: super::ManifestRuntimeProfile,
    carried: Option<&'static [u8]>,
) -> Result<Option<FrozenAtomBase>, String> {
    if !matches!(
        profile,
        super::ManifestRuntimeProfile::Otp | super::ManifestRuntimeProfile::Elixir
    ) {
        return Ok(None);
    }
    carried
        .map(|bytes| {
            FrozenAtomBase::from_static_bytes(bytes)
                .map_err(|e| format!("embedded frozen atom table does not decode: {e}"))
        })
        .transpose()
}
