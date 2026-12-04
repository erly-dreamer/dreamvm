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
    if report.objects.is_empty() {
        super::remove_generated_directory(&aot_dir).map_err(|e| e.to_string())?;
    } else {
        super::ensure_generated_subdirectory(crate_dir, &[".dreamvm", "aot"]).map_err(|e| {
            format!(
                "cannot create generated AOT object directory {}: {e}",
                aot_dir.display()
            )
        })?;
        let mut expected_files = BTreeSet::new();
        for obj in &report.objects {
            let file_name = format!("{}.o", obj.stem);
            let obj_path = aot_dir.join(&file_name);
            super::write_bytes_if_changed(&obj_path, &obj.object_bytes)
                .map_err(|e| format!("cannot write {}: {e}", obj_path.display()))?;
            expected_files.insert(obj_path);
        }
        if emit_frozen_file {
            let frozen_path = aot_dir.join("frozen_atoms.bin");
            super::write_bytes_if_changed(&frozen_path, frozen_atoms.as_bytes())
                .map_err(|e| format!("cannot write {}: {e}", frozen_path.display()))?;
            expected_files.insert(frozen_path);
        }
        super::remove_stale_generated_entries(&aot_dir, &expected_files)
            .map_err(|e| e.to_string())?;
    }

    let aot_mod_src = emit_aot_modules_rs_with_frozen_atoms(&report.objects, emit_frozen_file);
    let aot_mod_path = crate_dir.join("src/aot_modules.rs");
    super::write_bytes_if_changed(&aot_mod_path, aot_mod_src.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", aot_mod_path.display()))?;

    Ok(Some(emit_aot_build_rs_with_frozen_atoms(
        &report.objects,
        emit_frozen_file,
    )))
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
