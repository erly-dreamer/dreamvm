//! Build-time `.text` AOT `.o` object emission and `src/aot_modules.rs` generation for
//! `dreamvm build --codegen aot | aot-only | aot-closed`.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use dreamvm_build::aot::{
    AotBuildMode, AotCompileOptions, build_bundle_aot_frozen_atoms,
    compile_bundle_aot_objects_with_options, emit_aot_build_rs_with_frozen_atoms,
    emit_aot_modules_rs_with_frozen_atoms, parse_aot_target_triple,
};
use dreamvm_core_word::FrozenAtomBase;
use dreamvm_host_runtime::config::unified::BuildCodegen;

use super::BuildManifest;
use super::snapshot::load_materialized_runtime_bundle;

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

/// Compiles eligible `.beam` modules into `<crate_dir>/.dreamvm/aot/<stem>.o`, writes
/// `<crate_dir>/src/aot_modules.rs`, and returns the `build.rs` source when AOT codegen is active.
pub(super) fn emit_aot_artifacts(inputs: AotEmitInputs<'_>) -> Result<Option<String>, String> {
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
        remove_stale_aot_artifacts(crate_dir)?;
        return Ok(None);
    }

    let Some(triple) = parse_aot_target_triple(rust_target).map_err(|e| e.to_string())? else {
        remove_stale_aot_artifacts(crate_dir)?;
        return Ok(None);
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
        remove_stale_aot_artifacts(crate_dir)?;
        return Ok(None);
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

    let mut exclude_modules: BTreeSet<String> =
        manifest.rust.companion_modules.iter().cloned().collect();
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
    if report.objects.is_empty() {
        super::remove_generated_directory(&aot_dir).map_err(|e| e.to_string())?;
        write_aot_module(&aot_mod_path, &aot_mod_src)?;
    } else {
        super::ensure_generated_subdirectory(crate_dir, &[".dreamvm", "aot"]).map_err(|e| {
            format!(
                "cannot create generated AOT object directory {}: {e}",
                aot_dir.display()
            )
        })?;
        let mut files: Vec<(std::path::PathBuf, &[u8])> = report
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
        publish_aot_generation(&aot_dir, &files, &aot_mod_path, &aot_mod_src)?;
    }

    Ok(Some(emit_aot_build_rs_with_frozen_atoms(
        &report.objects,
        emit_frozen_file,
    )))
}

fn write_aot_module(path: &Path, source: &str) -> Result<(), String> {
    super::write_bytes_if_changed(path, source.as_bytes())
        .map(|_| ())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Publishes one AOT generation: the objects, then the module that consumes
/// them, then the retirement of files the new module no longer names. The
/// previous module keeps every object it references until its replacement is
/// in place, so a failed write never leaves a consumer without its objects.
fn publish_aot_generation(
    aot_dir: &Path,
    files: &[(std::path::PathBuf, &[u8])],
    module_path: &Path,
    module_source: &str,
) -> Result<(), String> {
    let mut expected_files = BTreeSet::new();
    for (path, bytes) in files {
        super::write_bytes_if_changed(path, bytes)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        expected_files.insert(path.clone());
    }
    write_aot_module(module_path, module_source)?;
    super::remove_stale_generated_entries(aot_dir, &expected_files).map_err(|e| e.to_string())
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

/// Retires the generated AOT outputs (`.dreamvm/aot` objects and
/// `src/aot_modules.rs`) on every build where no AOT artifacts are emitted:
/// `--codegen jit`, a runtime profile without BEAM stdlib support, the `none`
/// runtime profile, an AOT-incompatible Rust target, or an empty optional
/// runtime bundle.
pub(super) fn remove_stale_aot_artifacts(crate_dir: &Path) -> Result<(), String> {
    super::remove_generated_directory(&crate_dir.join(".dreamvm/aot"))
        .map_err(|e| e.to_string())?;
    super::remove_generated_file(&crate_dir.join("src/aot_modules.rs"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_module_write_keeps_the_objects_the_old_module_names() {
        let root = tempfile::tempdir().expect("tempdir");
        let aot_dir = root.path().join("aot");
        std::fs::create_dir_all(&aot_dir).unwrap();
        let stale = aot_dir.join("old.o");
        std::fs::write(&stale, b"old object").unwrap();
        let fresh = aot_dir.join("new.o");
        // The generated `src` directory does not exist, so the module write fails.
        let module = root.path().join("src/aot_modules.rs");

        let error = publish_aot_generation(
            &aot_dir,
            &[(fresh.clone(), b"new object".as_slice())],
            &module,
            "// module",
        )
        .expect_err("the module cannot be written");

        assert!(error.contains("aot_modules.rs"), "{error}");
        assert!(stale.exists(), "the previous generation's object remains");
    }

    #[test]
    fn a_published_generation_retires_files_its_module_no_longer_names() {
        let root = tempfile::tempdir().expect("tempdir");
        let aot_dir = root.path().join("aot");
        std::fs::create_dir_all(&aot_dir).unwrap();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        let stale = aot_dir.join("old.o");
        std::fs::write(&stale, b"old object").unwrap();
        let fresh = aot_dir.join("new.o");
        let module = root.path().join("src/aot_modules.rs");

        publish_aot_generation(
            &aot_dir,
            &[(fresh.clone(), b"new object".as_slice())],
            &module,
            "// module",
        )
        .expect("publishes");

        assert!(!stale.exists());
        assert_eq!(std::fs::read(&fresh).unwrap(), b"new object");
        assert_eq!(std::fs::read_to_string(&module).unwrap(), "// module");
    }
}
