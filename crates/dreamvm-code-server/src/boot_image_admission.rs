//! Exact-source admission of optional pre-lowered boot modules.
//!
//! Ordinary code-path resolution remains authoritative: this module only sees
//! an image candidate after [`crate::CodePath`] has selected and read one exact
//! raw source. Every preparation failure falls back to those same bytes. Atom
//! admission is deliberately absent here: both the relocatable and raw paths
//! produce the same portable module for later CodeServer activation.

use std::sync::{Arc, OnceLock};

use dreamvm_boot_image::{
    ArchiveSha256, BootImage, DecodeLimits, EntryPath, FormatError, ImageRequirements,
    ModuleApplicability, ModuleRejection, SchemaVersions, SourceIdentity, SourceLocator,
    SourceModuleExpectation, SourceRole, VirtualRoot,
};
use dreamvm_core_code::{
    CodePath, EMBEDDED_ELIXIR_ROOT, EMBEDDED_OTP_ROOT, RawBootImageAttachment,
};
use dreamvm_ir::{
    BifResolver, DreamModule, RelocatableCodecError, RelocatableDecodeLimits,
    prepare_relocatable_module,
};
use dreamvm_loader::{BeamSourceIdentity, LoadedModuleInfo, RawBeamSha256};
use erly_symbols::Atom;

use crate::ResolvedModule;

type CachedBootImageDecode = Result<Arc<BootImage>, FormatError>;

/// Extension attaching a validated [`BootImage`] onto [`CodePath`].
pub trait CodePathBootImageExt {
    /// Decode and attach a persistent boot image for `otp_release`.
    fn attach_boot_image(
        &mut self,
        bytes: impl Into<Arc<[u8]>>,
        otp_release: impl Into<String>,
    ) -> Result<(), FormatError>;
}

impl CodePathBootImageExt for CodePath {
    fn attach_boot_image(
        &mut self,
        bytes: impl Into<Arc<[u8]>>,
        otp_release: impl Into<String>,
    ) -> Result<(), FormatError> {
        let bytes_arc = bytes.into();
        let image = BootImage::decode(Arc::clone(&bytes_arc), DecodeLimits::default())?;
        let parsed_cache: Arc<OnceLock<Arc<dyn std::any::Any + Send + Sync>>> =
            Arc::new(OnceLock::new());
        let cached: CachedBootImageDecode = Ok(Arc::new(image));
        let _ = parsed_cache.set(Arc::new(cached));
        self.set_raw_boot_image_attachment(RawBootImageAttachment {
            bytes: bytes_arc,
            otp_release: otp_release.into(),
            parsed_cache,
        });
        Ok(())
    }
}

/// Whether preparing an ordinary resolution used its optional accelerator.
#[derive(Debug)]
pub enum BootImageAdmission {
    /// The selected source had no eligible embedded-runtime image origin.
    NotConsidered,
    /// Exact image metadata and symbolic payload validation succeeded.
    Accepted,
    /// Admission failed before live mutation and the same raw bytes were used.
    RawFallback(BootImageFallback),
}

/// Typed reason an optional image candidate returned to raw BEAM loading.
#[derive(Debug, thiserror::Error)]
pub enum BootImageFallback {
    /// The envelope or selected payload failed an integrity/format check.
    #[error("boot-image format error: {0}")]
    Format(#[source] FormatError),
    /// The valid image did not exactly describe the selected source/module.
    #[error("boot-image candidate rejected: {0}")]
    Rejected(#[source] ModuleRejection),
    /// The opaque relocatable payload could not complete isolated preparation.
    #[error("boot-image relocatable payload unavailable: {0}")]
    Relocatable(#[source] RelocatableCodecError),
    /// Directory metadata and the validated payload disagree on the atom image.
    #[error("boot-image directory atom plan does not match its payload")]
    AtomPlanMismatch,
    /// Directory metadata and the validated payload disagree on module identity.
    #[error("boot-image directory module metadata does not match its payload")]
    LoadedInfoMismatch,
    /// The image payload defines a module other than the selected filename.
    #[error("boot-image payload defines {actual}, expected {expected}")]
    ModuleNameMismatch {
        /// Module requested by ordinary source selection.
        expected: String,
        /// Module defined by the validated image payload.
        actual: String,
    },
}

/// One executable module prepared from either exact image admission or raw BEAM.
#[derive(Debug)]
pub struct PreparedResolvedModule {
    /// Executable module ready for code-server staging or installation.
    pub module: DreamModule,
    /// Durable loader-compatible generation metadata.
    pub info: LoadedModuleInfo,
    /// Inspectable accelerator decision.
    pub admission: BootImageAdmission,
}

/// Failure of the authoritative raw path.
#[derive(Debug, thiserror::Error)]
pub enum PrepareResolvedModuleError {
    /// The selected raw bytes are not an accepted BEAM file.
    #[error("BEAM parse error for module {module}: {detail}")]
    RawParse {
        /// Requested module.
        module: String,
        /// Loader diagnostic.
        detail: String,
    },
    /// The selected BEAM defines a different module name.
    #[error("code path resolved {expected} but the BEAM file defines {actual}")]
    RawModuleName {
        /// Requested module.
        expected: String,
        /// Module defined by the raw BEAM.
        actual: String,
    },
    /// Ordinary IR lowering failed.
    #[error("IR lowering error for module {module}: {detail}")]
    RawLower {
        /// Requested module.
        module: String,
        /// IR diagnostic.
        detail: String,
    },
}

/// Prepare one module after ordinary code-path selection.
///
/// Image applicability, payload integrity, symbolic validation, module
/// identity, and the checksum-covered atom image are checked without touching
/// VM-owned atom state. Every image preparation failure records a typed
/// diagnostic and parses/lowers `resolved.bytes` instead.
///
/// # Errors
///
/// Returns [`PrepareResolvedModuleError`] when the raw `.beam` fallback cannot
/// be parsed (`RawParse`), names a module other than `expected`
/// (`RawModuleName`), or fails IR lowering (`RawLower`).
pub fn prepare_resolved_module(
    expected: &Atom,
    resolved: &ResolvedModule,
    bifs: &impl BifResolver,
) -> Result<PreparedResolvedModule, PrepareResolvedModuleError> {
    let timed = tracing::enabled!(
        target: "dreamvm_code_server::load",
        tracing::Level::TRACE
    );
    let started = timed.then(std::time::Instant::now);
    let prepared = prepare_resolved_module_inner(expected, resolved, bifs);
    if let (Some(started), Ok(prepared)) = (started, &prepared) {
        let admission = match &prepared.admission {
            BootImageAdmission::Accepted => "accepted",
            BootImageAdmission::RawFallback(_) => "raw_fallback",
            BootImageAdmission::NotConsidered => "not_considered",
        };
        tracing::trace!(
            target: "dreamvm_code_server::load",
            module = expected.as_str(),
            bytes = resolved.bytes.len(),
            prepare_us = started.elapsed().as_micros(),
            admission,
            "module prepared"
        );
    }
    prepared
}

fn prepare_resolved_module_inner(
    expected: &Atom,
    resolved: &ResolvedModule,
    bifs: &impl BifResolver,
) -> Result<PreparedResolvedModule, PrepareResolvedModuleError> {
    let Some(origin) = resolved.raw_boot_image_origin() else {
        return prepare_raw(expected, resolved, bifs, BootImageAdmission::NotConsidered);
    };

    let cached_any = origin.attachment.parsed_cache.get_or_init(|| {
        let decoded: CachedBootImageDecode = BootImage::decode(
            Arc::clone(&origin.attachment.bytes),
            DecodeLimits::default(),
        )
        .map(Arc::new);
        Arc::new(decoded)
    });
    let Some(decoded_res) = cached_any.downcast_ref::<CachedBootImageDecode>() else {
        return prepare_raw(expected, resolved, bifs, BootImageAdmission::NotConsidered);
    };
    let image = match decoded_res {
        Ok(image) => image,
        Err(error) => {
            return prepare_fallback(
                expected,
                resolved,
                bifs,
                BootImageFallback::Format(error.clone()),
            );
        }
    };
    let role = match origin.archive_root {
        EMBEDDED_OTP_ROOT => SourceRole::OtpRuntime,
        EMBEDDED_ELIXIR_ROOT => SourceRole::ElixirRuntime,
        _ => return prepare_raw(expected, resolved, bifs, BootImageAdmission::NotConsidered),
    };
    let (Ok(root), Ok(entry)) = (
        VirtualRoot::new(origin.archive_root),
        EntryPath::new(origin.entry_name.clone()),
    ) else {
        return prepare_raw(expected, resolved, bifs, BootImageAdmission::NotConsidered);
    };
    let source = SourceIdentity::new(
        SourceLocator::new(role, root),
        ArchiveSha256::new(origin.archive_sha256),
    );
    let requirements = ImageRequirements {
        schemas: SchemaVersions::CURRENT,
        otp_release: origin.attachment.otp_release.clone(),
    };
    let expectation = SourceModuleExpectation {
        source,
        entry,
        raw_beam_sha256: RawBeamSha256::digest(&resolved.bytes),
    };
    let selected = match image.select_source_module(&requirements, &expectation) {
        Ok(ModuleApplicability::Applicable(selected)) => selected,
        Ok(ModuleApplicability::Rejected(reason)) => {
            return prepare_fallback(
                expected,
                resolved,
                bifs,
                BootImageFallback::Rejected(reason),
            );
        }
        Err(error) => {
            return prepare_fallback(expected, resolved, bifs, BootImageFallback::Format(error));
        }
    };

    let metadata = selected.metadata();
    let prepared = match prepare_relocatable_module(
        selected.payload(),
        bifs,
        BeamSourceIdentity::RawBeam(expectation.raw_beam_sha256),
        dreamvm_ir::type_chunk_version_trusted(metadata.type_chunk_version()),
        RelocatableDecodeLimits::default(),
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            return prepare_fallback(
                expected,
                resolved,
                bifs,
                BootImageFallback::Relocatable(error),
            );
        }
    };

    if prepared.atom_plan() != metadata.atom_plan() {
        return prepare_fallback(
            expected,
            resolved,
            bifs,
            BootImageFallback::AtomPlanMismatch,
        );
    }
    if prepared.loaded_info() != metadata.loaded() {
        return prepare_fallback(
            expected,
            resolved,
            bifs,
            BootImageFallback::LoadedInfoMismatch,
        );
    }
    if prepared.loaded_info().name != *expected {
        return prepare_fallback(
            expected,
            resolved,
            bifs,
            BootImageFallback::ModuleNameMismatch {
                expected: expected.as_str().to_owned(),
                actual: prepared.loaded_info().name.as_str().to_owned(),
            },
        );
    }

    let info = prepared.loaded_info().clone();
    let module = match prepared.bind(bifs) {
        Ok(module) => module,
        Err(error) => {
            return prepare_fallback(
                expected,
                resolved,
                bifs,
                BootImageFallback::Relocatable(error),
            );
        }
    };
    Ok(PreparedResolvedModule {
        module,
        info,
        admission: BootImageAdmission::Accepted,
    })
}

fn prepare_fallback(
    expected: &Atom,
    resolved: &ResolvedModule,
    bifs: &impl BifResolver,
    reason: BootImageFallback,
) -> Result<PreparedResolvedModule, PrepareResolvedModuleError> {
    tracing::debug!(
        target: "dreamvm_code_server::boot_image",
        module = expected.as_str(),
        reason = %reason,
        "boot-image admission fell back to selected raw BEAM"
    );
    prepare_raw(
        expected,
        resolved,
        bifs,
        BootImageAdmission::RawFallback(reason),
    )
}

fn prepare_raw(
    expected: &Atom,
    resolved: &ResolvedModule,
    bifs: &impl BifResolver,
    admission: BootImageAdmission,
) -> Result<PreparedResolvedModule, PrepareResolvedModuleError> {
    // Preserve the existing cold-load phase telemetry while sharing raw
    // preparation across every ordinary loader authority.
    let timed = tracing::enabled!(
        target: "dreamvm_code_server::load",
        tracing::Level::TRACE
    );
    let parse_started = timed.then(std::time::Instant::now);
    let repr = dreamvm_loader::parse_beam(&resolved.bytes).map_err(|error| {
        PrepareResolvedModuleError::RawParse {
            module: expected.as_str().to_owned(),
            detail: error.to_string(),
        }
    })?;
    if repr.name != *expected {
        return Err(PrepareResolvedModuleError::RawModuleName {
            expected: expected.as_str().to_owned(),
            actual: repr.name.as_str().to_owned(),
        });
    }
    let info = repr.loaded_info();
    let parse_elapsed = parse_started.map(|started| started.elapsed());
    let lower_started = timed.then(std::time::Instant::now);
    let module =
        dreamvm_ir::lower(&repr, bifs).map_err(|error| PrepareResolvedModuleError::RawLower {
            module: expected.as_str().to_owned(),
            detail: error.to_string(),
        })?;
    if timed {
        tracing::trace!(
            target: "dreamvm_code_server::load",
            module = expected.as_str(),
            bytes = resolved.bytes.len(),
            parse_us = parse_elapsed.map(|duration| duration.as_micros()),
            lower_us = lower_started.map(|started| started.elapsed().as_micros()),
            "load"
        );
    }
    Ok(PreparedResolvedModule {
        module,
        info,
        admission,
    })
}
