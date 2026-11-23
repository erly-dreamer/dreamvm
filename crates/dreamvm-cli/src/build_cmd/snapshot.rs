//! Build-time `.rodata` boot snapshot generation for `dreamvm build --snapshot`.

#![forbid(unsafe_code)]

use std::path::Path;

use dreamvm_build::capture_bundle_snapshot_rodata_with_support;
use dreamvm_core_code::{
    ApplicationBundle, EMBEDDED_ELIXIR_ROOT, EMBEDDED_OTP_ROOT, EmbeddedApplication,
    EmbeddedArchive, RuntimeBundle, RuntimeProfile,
};

use super::{BuildManifest, ManifestRuntimeProfile};

/// Builds a [`RuntimeBundle`] from the materialized archives in `crate_dir`, pre-warms it on an
/// isolated single-scheduler `CoreVm` up to `before_listen`, and writes `src/boot_snapshot.rs`
/// containing `64 B`-aligned `.rodata` arrays.
pub(super) fn emit_boot_snapshot_module(
    manifest: &BuildManifest,
    crate_dir: &Path,
    otp_archive_bytes: Option<&[u8]>,
    elixir_archive_bytes: Option<&[u8]>,
) -> Result<(), String> {
    let mut embedded_apps = Vec::with_capacity(manifest.applications.len());
    for app in &manifest.applications {
        let zip_path = crate_dir
            .join(".dreamvm/applications")
            .join(format!("{}-{}.zip", app.name, app.version));
        let zip_bytes = std::fs::read(&zip_path).map_err(|e| {
            format!(
                "cannot read materialized application archive {} for --snapshot: {e}",
                zip_path.display()
            )
        })?;
        let embedded = EmbeddedApplication::from_zip_bytes(&app.name, &app.version, zip_bytes)
            .map_err(|e| format!("invalid application archive {}: {e}", zip_path.display()))?;
        embedded_apps.push(embedded);
    }
    let app_bundle = ApplicationBundle::new(embedded_apps)
        .map_err(|e| format!("invalid application bundle for --snapshot: {e}"))?;

    let profile = match manifest.runtime.profile {
        ManifestRuntimeProfile::None => return Ok(()),
        ManifestRuntimeProfile::Minimal => RuntimeProfile::Minimal,
        ManifestRuntimeProfile::Otp => RuntimeProfile::Otp,
        ManifestRuntimeProfile::Elixir => RuntimeProfile::Elixir,
    };
    let otp = match profile {
        RuntimeProfile::Minimal => None,
        RuntimeProfile::Otp | RuntimeProfile::Elixir => {
            let bytes = otp_archive_bytes.ok_or_else(|| {
                "selected runtime profile requires OTP archive bytes for --snapshot".to_owned()
            })?;
            Some(EmbeddedArchive::from_zip_bytes(
                bytes.to_vec(),
                EMBEDDED_OTP_ROOT,
            ))
        }
    };
    let elixir = if profile == RuntimeProfile::Elixir {
        let bytes = elixir_archive_bytes.ok_or_else(|| {
            "selected runtime profile requires Elixir archive bytes for --snapshot".to_owned()
        })?;
        Some(EmbeddedArchive::from_zip_bytes(
            bytes.to_vec(),
            EMBEDDED_ELIXIR_ROOT,
        ))
    } else {
        None
    };
    let runtime_bundle = RuntimeBundle::from_archives(profile, otp, elixir, app_bundle)
        .map_err(|e| format!("invalid runtime bundle for --snapshot: {e}"))?;

    let extra_support = [
        ("dreamvm.beam", dreamvm_host_runtime::DREAMVM_MODULE_BEAM),
        (
            "dreamvm_native.beam",
            dreamvm_host_runtime::DREAMVM_NATIVE_MODULE_BEAM,
        ),
    ];
    let rust_source = capture_bundle_snapshot_rodata_with_support(
        &runtime_bundle,
        &extra_support,
        "dreamvm_runner::__snapshot_rt",
    )
    .map_err(|e| e.to_string())?;

    let out_path = crate_dir.join("src/boot_snapshot.rs");
    super::write_bytes_if_changed(&out_path, rust_source.as_bytes())
        .map(|_| ())
        .map_err(|e| format!("cannot write {}: {e}", out_path.display()))
}

/// Removes a stale `src/boot_snapshot.rs` when rebuilding an `--eject` directory without `--snapshot`.
pub(super) fn remove_stale_boot_snapshot_module(crate_dir: &Path) -> Result<(), String> {
    super::remove_generated_file(&crate_dir.join("src/boot_snapshot.rs"))
}
