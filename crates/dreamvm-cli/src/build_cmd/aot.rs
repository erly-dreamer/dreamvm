//! Build-time `.text` AOT `.o` object emission and `src/aot_modules.rs` generation for
//! `dreamvm build --codegen aot | aot-only | aot-closed`.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use dreamvm_build::{
    AotBuildMode, compile_bundle_aot_objects, emit_aot_build_rs, emit_aot_modules_rs,
    parse_aot_target_triple,
};
use dreamvm_config::unified::BuildCodegen;
use dreamvm_core_word::FrozenAtomBase;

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

/// Compiles eligible `.beam` modules into `<crate_dir>/.dreamvm/aot/<stem>.o`, writes
/// `<crate_dir>/src/aot_modules.rs`, and returns the `build.rs` source when AOT codegen is active.
pub(super) fn emit_aot_artifacts(
    manifest: &BuildManifest,
    crate_dir: &Path,
    has_beam_std: bool,
    rust_target: &str,
    snapshot_frozen_atoms: Option<Arc<FrozenAtomBase>>,
    otp_archive_bytes: Option<&[u8]>,
    elixir_archive_bytes: Option<&[u8]>,
) -> Result<Option<String>, String> {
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

    let Some(runtime_bundle) = load_materialized_runtime_bundle(
        manifest,
        crate_dir,
        otp_archive_bytes,
        elixir_archive_bytes,
        "--codegen aot",
    )?
    else {
        remove_stale_aot_artifacts(crate_dir)?;
        return Ok(None);
    };

    let frozen_atoms =
        snapshot_frozen_atoms.unwrap_or_else(|| Arc::clone(FrozenAtomBase::bootstrap()));
    let mode = match manifest.build.codegen {
        BuildCodegen::AotClosed => AotBuildMode::ClosedWorld,
        BuildCodegen::Aot | BuildCodegen::AotOnly => AotBuildMode::OpenWorld,
        BuildCodegen::Jit => unreachable!(),
    };

    let report = compile_bundle_aot_objects(&runtime_bundle, &frozen_atoms, Some(triple), mode)
        .map_err(|e| e.to_string())?;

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
        super::remove_stale_generated_entries(&aot_dir, &expected_files)
            .map_err(|e| e.to_string())?;
    }

    let aot_mod_src = emit_aot_modules_rs(&report.objects);
    let aot_mod_path = crate_dir.join("src/aot_modules.rs");
    super::write_bytes_if_changed(&aot_mod_path, aot_mod_src.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", aot_mod_path.display()))?;

    Ok(Some(emit_aot_build_rs(&report.objects)))
}

/// Removes stale `.dreamvm/aot` objects and `src/aot_modules.rs` when rebuilding with `--codegen jit`.
pub(super) fn remove_stale_aot_artifacts(crate_dir: &Path) -> Result<(), String> {
    super::remove_generated_directory(&crate_dir.join(".dreamvm/aot"))
        .map_err(|e| e.to_string())?;
    super::remove_generated_file(&crate_dir.join("src/aot_modules.rs"))
}
