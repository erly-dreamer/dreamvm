//! Build-time `.rodata` boot snapshot generation for `dreamvm build --snapshot`.

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Arc;

use dreamvm_build::snapshot::capture_bundle_snapshot_with_support;
use dreamvm_core_code::{
    ApplicationBundle, EMBEDDED_ELIXIR_ROOT, EMBEDDED_OTP_ROOT, EmbeddedApplication,
    EmbeddedArchive, RuntimeBundle, RuntimeProfile,
};
use dreamvm_core_word::FrozenAtomBase;

use super::{BuildManifest, GenerationBackup, ManifestRuntimeProfile};

/// Assembles a [`RuntimeBundle`] from the materialized archives in `crate_dir` and the active
/// OTP/Elixir runtime archive bytes.
pub(super) fn load_materialized_runtime_bundle(
    manifest: &BuildManifest,
    crate_dir: &Path,
    otp_archive_bytes: Option<&[u8]>,
    elixir_archive_bytes: Option<&[u8]>,
    context_flag: &str,
) -> Result<Option<RuntimeBundle>, String> {
    let profile = match manifest.runtime.profile {
        ManifestRuntimeProfile::None => return Ok(None),
        ManifestRuntimeProfile::Minimal => RuntimeProfile::Minimal,
        ManifestRuntimeProfile::Otp => RuntimeProfile::Otp,
        ManifestRuntimeProfile::Elixir => RuntimeProfile::Elixir,
    };

    let mut embedded_apps = Vec::with_capacity(manifest.applications.len());
    // The archives were bounded when they were packed; reopening them from the
    // generated directory applies the same compressed budget to what is on disk.
    let mut remaining_archive_bytes = super::MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES;
    for app in &manifest.applications {
        let zip_path = crate_dir
            .join(".dreamvm/applications")
            .join(format!("{}-{}.zip", app.name, app.version));
        let zip_bytes = super::read_bounded_file(
            &zip_path,
            remaining_archive_bytes,
            "the remaining application bundle archive budget",
        )
        .map_err(|e| {
            format!(
                "cannot read materialized application archive {} for {context_flag}: {e}",
                zip_path.display()
            )
        })?;
        remaining_archive_bytes -= zip_bytes.len() as u64;
        let embedded = EmbeddedApplication::from_zip_bytes(&app.name, &app.version, zip_bytes)
            .map_err(|e| format!("invalid application archive {}: {e}", zip_path.display()))?;
        embedded_apps.push(embedded);
    }
    let app_bundle = ApplicationBundle::new(embedded_apps)
        .map_err(|e| format!("invalid application bundle for {context_flag}: {e}"))?;

    let otp = match profile {
        RuntimeProfile::Minimal => None,
        RuntimeProfile::Otp | RuntimeProfile::Elixir => {
            let bytes = otp_archive_bytes.ok_or_else(|| {
                format!("selected runtime profile requires OTP archive bytes for {context_flag}")
            })?;
            Some(EmbeddedArchive::from_zip_bytes(
                bytes.to_vec(),
                EMBEDDED_OTP_ROOT,
            ))
        }
    };
    let elixir = if profile == RuntimeProfile::Elixir {
        let bytes = elixir_archive_bytes.ok_or_else(|| {
            format!("selected runtime profile requires Elixir archive bytes for {context_flag}")
        })?;
        Some(EmbeddedArchive::from_zip_bytes(
            bytes.to_vec(),
            EMBEDDED_ELIXIR_ROOT,
        ))
    } else {
        None
    };
    let runtime_bundle = RuntimeBundle::from_archives(profile, otp, elixir, app_bundle)
        .map_err(|e| format!("invalid runtime bundle for {context_flag}: {e}"))?;
    Ok(Some(runtime_bundle))
}

/// Builds a [`RuntimeBundle`] from the materialized archives in `crate_dir`, pre-warms it on an
/// isolated single-scheduler `CoreVm` up to `before_listen`, writes `src/boot_snapshot.rs`
/// containing `64 B`-aligned `.rodata` arrays, and returns the snapshot's [`FrozenAtomBase`] so
/// downstream AOT compilation can reuse the exact frozen atom table active at boot.
pub(super) fn emit_boot_snapshot_module(
    manifest: &BuildManifest,
    crate_dir: &Path,
    otp_archive_bytes: Option<&[u8]>,
    elixir_archive_bytes: Option<&[u8]>,
    generation: &mut GenerationBackup,
) -> Result<Option<Arc<FrozenAtomBase>>, String> {
    let Some(runtime_bundle) = load_materialized_runtime_bundle(
        manifest,
        crate_dir,
        otp_archive_bytes,
        elixir_archive_bytes,
        "--snapshot",
    )?
    else {
        return Ok(None);
    };

    let image = capture_bundle_snapshot_with_support(
        &runtime_bundle,
        dreamvm_host_runtime::RUNNER_SUPPORT_MODULES,
    )
    .map_err(|e| e.to_string())?;
    let frozen_atoms = image.frozen_atom_base().map_err(|e| e.to_string())?;
    let rust_source = image
        .try_emit_rust_rodata_module("dreamvm_runner::__snapshot_rt")
        .map_err(|e| format!("cannot embed the boot snapshot for --snapshot: {e}"))?;

    let out_path = crate_dir.join("src/boot_snapshot.rs");
    generation
        .replace(&out_path, rust_source.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", out_path.display()))?;
    Ok(Some(frozen_atoms))
}

/// Removes a stale `src/boot_snapshot.rs` when rebuilding an `--eject` directory without
/// `--snapshot`, once the generation that no longer uses it has committed.
pub(super) fn remove_stale_boot_snapshot_module(crate_dir: &Path) -> Result<(), String> {
    super::remove_generated_file(&crate_dir.join("src/boot_snapshot.rs"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_oversized_staged_archive_is_rejected_before_it_is_read() {
        let crate_dir = tempfile::tempdir().expect("tempdir");
        let applications = crate_dir.path().join(".dreamvm/applications");
        std::fs::create_dir_all(&applications).unwrap();
        let archive = std::fs::File::create(applications.join("probe-1.0.0.zip")).unwrap();
        // A sparse file one byte past the budget: no data is written or read.
        archive
            .set_len(super::super::MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES + 1)
            .unwrap();
        let mut manifest =
            BuildManifest::parse("[project]\nruntime = \"minimal\"\n[build]\nsnapshot = false\n")
                .expect("parses");
        manifest.applications = vec![super::super::ApplicationSection {
            name: "probe".to_owned(),
            version: "1.0.0".to_owned(),
            path: std::path::PathBuf::new(),
        }];

        let error =
            load_materialized_runtime_bundle(&manifest, crate_dir.path(), None, None, "--snapshot")
                .expect_err("the archive exceeds the bundle budget");
        assert!(error.contains("probe-1.0.0.zip"), "{error}");
        assert!(error.contains("budget"), "{error}");
    }
}
