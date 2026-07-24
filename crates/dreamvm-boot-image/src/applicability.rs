use dreamvm_loader::{LoadedModuleInfo, RawBeamSha256};

use crate::{
    BootImage, EntryPath, FormatError, ModuleLocator, SchemaVersions, SelectedModule,
    SourceIdentity, SourceLocator,
};

/// One explicit compatibility dimension in the envelope header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaDimension {
    /// Exhaustive relocatable IR wire schema.
    IrWire,
    /// Lowering semantic contract.
    LoweringSemantics,
    /// Atom plan capture and replay contract.
    AtomPlan,
    /// Symbolic BIF binding contract.
    BifBinding,
    /// Literal/ETF contract.
    LiteralEtf,
    /// Type-fact projection contract.
    TypeFacts,
}

/// Live semantic requirements checked without mutating runtime state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRequirements {
    /// Exact supported component schemas.
    pub schemas: SchemaVersions,
    /// Exact live OTP release.
    pub otp_release: String,
}

/// Whether the image header can be considered by the current runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageApplicability {
    /// Header dimensions are exact.
    Applicable,
    /// Structurally valid image must fall back to raw source.
    Rejected(ApplicabilityRejection),
}

/// A non-corrupt image that cannot be used by the current runtime.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApplicabilityRejection {
    /// One semantic schema differs from the live implementation.
    #[error("boot-image {dimension:?} schema {image} does not match live schema {runtime}")]
    SchemaMismatch {
        /// Semantic dimension.
        dimension: SchemaDimension,
        /// Image value.
        image: u32,
        /// Live value.
        runtime: u32,
    },
    /// The artifact targets a different exact OTP release.
    #[error("boot-image OTP release {image:?} does not match live release {runtime:?}")]
    OtpReleaseMismatch {
        /// Image release.
        image: String,
        /// Live release.
        runtime: String,
    },
}

/// Exact selected-source and module metadata expected by ordinary raw loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleExpectation {
    /// Exact selected compressed archive.
    pub source: SourceIdentity,
    /// Canonical selected archive entry.
    pub entry: EntryPath,
    /// Exact accepted raw BEAM digest.
    pub raw_beam_sha256: RawBeamSha256,
    /// Loader projection from those raw bytes.
    pub loaded: LoadedModuleInfo,
    /// Original source `Type` chunk version.
    pub type_chunk_version: Option<u32>,
}

/// Exact selected source and raw module identity available before BEAM parsing.
///
/// Runtime admission uses this narrower expectation so an applicable image can
/// avoid disassembling the raw fallback. The selected payload must still prove
/// that its symbolic module metadata agrees with the checksum-covered image
/// directory before live atom admission begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceModuleExpectation {
    /// Exact selected compressed archive.
    pub source: SourceIdentity,
    /// Canonical selected archive entry.
    pub entry: EntryPath,
    /// Exact selected raw BEAM digest.
    pub raw_beam_sha256: RawBeamSha256,
}

impl SourceModuleExpectation {
    /// Stable source/path lookup key.
    pub fn locator(&self) -> ModuleLocator {
        ModuleLocator::new(self.source.locator().clone(), self.entry.clone())
    }
}

impl ModuleExpectation {
    /// Stable source/path lookup key.
    pub fn locator(&self) -> ModuleLocator {
        ModuleLocator::new(self.source.locator().clone(), self.entry.clone())
    }

    fn source_expectation(&self) -> SourceModuleExpectation {
        SourceModuleExpectation {
            source: self.source.clone(),
            entry: self.entry.clone(),
            raw_beam_sha256: self.raw_beam_sha256,
        }
    }
}

/// Result of selecting one module from a structurally valid image.
#[derive(Debug, Clone)]
pub enum ModuleApplicability<'a> {
    /// Exact metadata matched and the selected payload checksum is valid.
    Applicable(SelectedModule<'a>),
    /// The caller must use the already-selected source's raw BEAM entry.
    Rejected(ModuleRejection),
}

/// Why one selected raw source cannot use its optional image entry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModuleRejection {
    /// Whole-image semantic requirements differ.
    #[error(transparent)]
    Image(#[from] ApplicabilityRejection),
    /// No source has the selected role and virtual root.
    #[error("boot image has no source at {0:?}")]
    SourceMissing(SourceLocator),
    /// The selected compressed source bytes differ.
    #[error("boot-image source digest does not match selected source at {0:?}")]
    SourceDigestMismatch(SourceLocator),
    /// No module entry exists at the selected source/path locator.
    #[error("boot image has no module at {0:?}")]
    ModuleMissing(ModuleLocator),
    /// Exact accepted raw BEAM bytes differ.
    #[error("boot-image raw BEAM digest does not match selected module at {0:?}")]
    RawBeamMismatch(ModuleLocator),
    /// Module name, OTP MD5, or `on_load` identity differs.
    #[error("boot-image LoadedModuleInfo does not match selected module at {0:?}")]
    LoadedModuleInfoMismatch(ModuleLocator),
    /// Original `Type` chunk version differs.
    #[error("boot-image Type chunk version does not match selected module at {0:?}")]
    TypeChunkVersionMismatch(ModuleLocator),
}

impl BootImage {
    /// Compare every semantic header dimension without treating staleness as corruption.
    pub fn applicability(&self, requirements: &ImageRequirements) -> ImageApplicability {
        let image = self.header().schemas;
        let runtime = requirements.schemas;
        for (dimension, image, runtime) in [
            (SchemaDimension::IrWire, image.ir_wire, runtime.ir_wire),
            (
                SchemaDimension::LoweringSemantics,
                image.lowering_semantics,
                runtime.lowering_semantics,
            ),
            (
                SchemaDimension::AtomPlan,
                image.atom_plan,
                runtime.atom_plan,
            ),
            (
                SchemaDimension::BifBinding,
                image.bif_binding,
                runtime.bif_binding,
            ),
            (
                SchemaDimension::LiteralEtf,
                image.literal_etf,
                runtime.literal_etf,
            ),
            (
                SchemaDimension::TypeFacts,
                image.type_facts,
                runtime.type_facts,
            ),
        ] {
            if image != runtime {
                return ImageApplicability::Rejected(ApplicabilityRejection::SchemaMismatch {
                    dimension,
                    image,
                    runtime,
                });
            }
        }
        if self.header().otp_release != requirements.otp_release {
            return ImageApplicability::Rejected(ApplicabilityRejection::OtpReleaseMismatch {
                image: self.header().otp_release.clone(),
                runtime: requirements.otp_release.clone(),
            });
        }
        ImageApplicability::Applicable
    }

    /// Select one payload from an exact source and raw BEAM identity.
    ///
    /// This is the runtime fast-path check available before parsing the raw
    /// fallback. The consumer remains responsible for validating the selected
    /// symbolic module against [`SelectedModule::metadata`](crate::SelectedModule::metadata)
    /// before mutating live VM state.
    ///
    /// # Errors
    ///
    /// Returns [`FormatError`](crate::FormatError) only if locating the selected
    /// module's payload fails the structural and checksum checks of
    /// [`BootImage::lookup`](crate::BootImage::lookup). A structurally valid
    /// image that does not match the expected source, entry, or raw BEAM digest
    /// is returned as [`ModuleApplicability::Rejected`], not as an error.
    pub fn select_source_module(
        &self,
        requirements: &ImageRequirements,
        expected: &SourceModuleExpectation,
    ) -> Result<ModuleApplicability<'_>, FormatError> {
        if let ImageApplicability::Rejected(reason) = self.applicability(requirements) {
            return Ok(ModuleApplicability::Rejected(ModuleRejection::Image(
                reason,
            )));
        }
        let source_locator = expected.source.locator();
        let Some(source) = self
            .sources()
            .iter()
            .find(|source| source.locator() == source_locator)
        else {
            return Ok(ModuleApplicability::Rejected(
                ModuleRejection::SourceMissing(source_locator.clone()),
            ));
        };
        if source != &expected.source {
            return Ok(ModuleApplicability::Rejected(
                ModuleRejection::SourceDigestMismatch(source_locator.clone()),
            ));
        }

        let locator = expected.locator();
        let Some(selected) = self.lookup(&locator)? else {
            return Ok(ModuleApplicability::Rejected(
                ModuleRejection::ModuleMissing(locator),
            ));
        };
        let metadata = selected.metadata();
        if metadata.raw_beam_sha256() != expected.raw_beam_sha256 {
            return Ok(ModuleApplicability::Rejected(
                ModuleRejection::RawBeamMismatch(locator),
            ));
        }
        Ok(ModuleApplicability::Applicable(selected))
    }

    /// Select and verify only one exact module after non-mutating applicability checks.
    ///
    /// # Errors
    ///
    /// Returns [`FormatError`](crate::FormatError) only if locating the selected
    /// module's payload fails the structural and checksum checks of
    /// [`BootImage::lookup`](crate::BootImage::lookup). A structurally valid
    /// image whose loader metadata or `Type` chunk version differs is returned
    /// as [`ModuleApplicability::Rejected`], not as an error.
    pub fn select_module(
        &self,
        requirements: &ImageRequirements,
        expected: &ModuleExpectation,
    ) -> Result<ModuleApplicability<'_>, FormatError> {
        let selected = self.select_source_module(requirements, &expected.source_expectation())?;
        let ModuleApplicability::Applicable(selected) = selected else {
            return Ok(selected);
        };
        let locator = expected.locator();
        let metadata = selected.metadata();
        if metadata.loaded() != &expected.loaded {
            return Ok(ModuleApplicability::Rejected(
                ModuleRejection::LoadedModuleInfoMismatch(locator),
            ));
        }
        if metadata.type_chunk_version() != expected.type_chunk_version {
            return Ok(ModuleApplicability::Rejected(
                ModuleRejection::TypeChunkVersionMismatch(locator),
            ));
        }
        Ok(ModuleApplicability::Applicable(selected))
    }
}
