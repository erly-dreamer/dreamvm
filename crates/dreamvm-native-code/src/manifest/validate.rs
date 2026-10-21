//! Validation logic for per-module native artifact manifests.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    AbiCompatibilityError, AbiHeader, AbiKind, AbiLayout, AbiRequirement, ArtifactEntryOrdinal,
    HELPER_CATALOG_VERSION, NativeFunctionRole, NativeHelper,
};

use super::model::*;

impl ArtifactManifest {
    pub(crate) fn validate(&self) -> Result<(), ArtifactManifestError> {
        let key_manifest = self.key.dimensions().schemas.manifest();
        if key_manifest != ARTIFACT_MANIFEST_ENCODING_VERSION {
            return Err(ArtifactManifestError::KeyManifestVersion {
                key: key_manifest,
                manifest: ARTIFACT_MANIFEST_ENCODING_VERSION,
            });
        }
        if self.object.byte_len == 0 {
            return Err(ArtifactManifestError::EmptyObject);
        }
        self.validate_abi()?;
        self.validate_integer_product()?;
        self.validate_scoped_product_graph()?;
        if self.definitions.is_empty() {
            return Err(ArtifactManifestError::EmptyDefinitions);
        }

        let mut by_identity = BTreeMap::new();
        let mut expected_entry = 0_u32;
        for definition in &self.definitions {
            if by_identity
                .insert(definition.identity, definition)
                .is_some()
            {
                return Err(ArtifactManifestError::DuplicateDefinition {
                    definition: definition.identity,
                });
            }
            if definition.code_size == 0 {
                return Err(ArtifactManifestError::EmptyDefinition {
                    definition: definition.identity,
                });
            }
            match (definition.linkage, definition.entry_ordinal) {
                (ArtifactDefinitionLinkage::CatalogEntry, Some(actual))
                    if actual.get() == expected_entry =>
                {
                    expected_entry = expected_entry
                        .checked_add(1)
                        .ok_or(ArtifactManifestError::TooManyCatalogEntries)?;
                }
                (ArtifactDefinitionLinkage::CatalogEntry, actual) => {
                    return Err(ArtifactManifestError::CatalogOrdinal {
                        definition: definition.identity,
                        expected: ArtifactEntryOrdinal::new(expected_entry),
                        actual,
                    });
                }
                (ArtifactDefinitionLinkage::InternalBody, None) => {}
                (ArtifactDefinitionLinkage::InternalBody, Some(actual)) => {
                    return Err(ArtifactManifestError::InternalBodyOrdinal {
                        definition: definition.identity,
                        actual,
                    });
                }
            }
            let mut targets = BTreeSet::new();
            for &target in &definition.local_contexts {
                if !targets.insert(target) {
                    return Err(ArtifactManifestError::DuplicateLocalBinding {
                        definition: definition.identity,
                        target,
                    });
                }
            }
            for (ordinal, material) in definition.materials.iter().enumerate() {
                if material.byte_len == 0 {
                    return Err(ArtifactManifestError::EmptyMaterial {
                        definition: definition.identity,
                        ordinal: ordinal as u64,
                    });
                }
            }
        }

        for definition in &self.definitions {
            for &target in &definition.local_contexts {
                if !by_identity.contains_key(&target) {
                    return Err(ArtifactManifestError::UnresolvedLocalBinding {
                        definition: definition.identity,
                        target,
                    });
                }
            }
        }

        // Construction sorts these labels; decoding checks their strict order.
        let mut previous_rejected = None;
        for &entry in &self.rejected_entries {
            if previous_rejected == Some(entry) {
                return Err(ArtifactManifestError::DuplicateRejectedEntry { entry });
            }
            previous_rejected = Some(entry);
            if self
                .definitions
                .iter()
                .any(|definition| definition.identity.entry_label() == entry)
            {
                return Err(ArtifactManifestError::RejectedEntryDefined { entry });
            }
        }

        let mut relocation_sites = BTreeSet::new();
        for relocation in &self.relocations {
            let Some(source) = by_identity.get(&relocation.source) else {
                return Err(ArtifactManifestError::UnknownRelocationSource {
                    definition: relocation.source,
                });
            };
            if !by_identity.contains_key(&relocation.target) {
                return Err(ArtifactManifestError::UnknownRelocationTarget {
                    definition: relocation.source,
                    target: relocation.target,
                });
            }
            if !source.local_contexts.contains(&relocation.target) {
                return Err(ArtifactManifestError::UnboundRelocationTarget {
                    definition: relocation.source,
                    target: relocation.target,
                });
            }
            if relocation.offset >= source.code_size {
                return Err(ArtifactManifestError::RelocationOffset {
                    definition: relocation.source,
                    offset: relocation.offset,
                    code_size: source.code_size,
                });
            }
            if !matches!(relocation.size_bits, 8 | 16 | 32 | 64) {
                return Err(ArtifactManifestError::RelocationSize {
                    definition: relocation.source,
                    offset: relocation.offset,
                    size_bits: relocation.size_bits,
                });
            }
            if relocation.kind != ArtifactRelocationKind::PltRelative
                || relocation.encoding != ArtifactRelocationEncoding::X86Branch
                || relocation.size_bits != 32
                || relocation.addend != -4
            {
                return Err(ArtifactManifestError::UnsupportedRelocation {
                    relocation: *relocation,
                });
            }
            if !relocation_sites.insert((relocation.source, relocation.offset)) {
                return Err(ArtifactManifestError::DuplicateRelocationSite {
                    definition: relocation.source,
                    offset: relocation.offset,
                });
            }
        }
        Ok(())
    }

    fn validate_integer_product(&self) -> Result<(), ArtifactManifestError> {
        use crate::NativeExecutionProduct;
        let selected_product_role = |role| {
            matches!(
                role,
                NativeFunctionRole::ExecutionWordIntegerEntry
                    | NativeFunctionRole::ExecutionWordIntegerBody
            )
        };
        let prepared_effect_role = |role| {
            matches!(
                role,
                NativeFunctionRole::PreparedBifEffectLoopEntry
                    | NativeFunctionRole::PreparedBifEffectLoopBody
                    | NativeFunctionRole::PreparedBifEffectCallout
            )
        };
        match self.key.dimensions().product {
            NativeExecutionProduct::ScopedTermControlAbi30 => {}
            NativeExecutionProduct::LegacyOwningAbi12 => {
                if self.definitions.iter().any(|definition| {
                    selected_product_role(definition.identity.role())
                        || prepared_effect_role(definition.identity.role())
                }) {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
            }
            NativeExecutionProduct::ExecutionWordIntegerAbi20 => {
                self.validate_integer_graph(AbiLayout::new(24, 4), AbiLayout::new(96, 8))?;
            }
            #[cfg(feature = "integer-machine-child-jit")]
            NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21 => {
                self.validate_integer_graph(AbiLayout::new(32, 8), AbiLayout::new(112, 8))?;
            }
            NativeExecutionProduct::PreparedBifEffectLoopAbi21 => {
                if self
                    .definitions
                    .iter()
                    .any(|definition| selected_product_role(definition.identity.role()))
                {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
            }
        }
        Ok(())
    }

    fn validate_integer_graph(
        &self,
        code_layout: AbiLayout,
        frame_layout: AbiLayout,
    ) -> Result<(), ArtifactManifestError> {

                if self.definitions.iter().any(|definition| matches!(definition.identity.role(),
                    NativeFunctionRole::PreparedBifEffectLoopEntry
                    | NativeFunctionRole::PreparedBifEffectLoopBody
                    | NativeFunctionRole::PreparedBifEffectCallout))
                {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
                if self.definitions.len() != 2 || self.relocations.len() != 1 {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
                let entry = self
                    .definitions
                    .iter()
                    .find(|definition| {
                        definition.identity.role() == NativeFunctionRole::ExecutionWordIntegerEntry
                    })
                    .ok_or(ArtifactManifestError::IntegerProductGraph)?;
                let body = self
                    .definitions
                    .iter()
                    .find(|definition| {
                        definition.identity.role() == NativeFunctionRole::ExecutionWordIntegerBody
                    })
                    .ok_or(ArtifactManifestError::IntegerProductGraph)?;
                if entry.identity.entry_label() != body.identity.entry_label()
                    || entry.linkage != ArtifactDefinitionLinkage::CatalogEntry
                    || body.linkage != ArtifactDefinitionLinkage::InternalBody
                    || entry.calling_convention != ArtifactCallConvention::SystemV
                    || body.calling_convention != ArtifactCallConvention::SystemV
                    || entry.local_contexts != [body.identity]
                    || !body.local_contexts.is_empty()
                    || !entry.materials.is_empty()
                    || !body.materials.is_empty()
                {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
                let relocation = self.relocations[0];
                if relocation.source != entry.identity
                    || relocation.target != body.identity
                    || relocation.size_bits != 32
                    || !matches!(
                        relocation.kind,
                        ArtifactRelocationKind::Relative | ArtifactRelocationKind::PltRelative
                    )
                    || !matches!(
                        relocation.encoding,
                        ArtifactRelocationEncoding::Generic | ArtifactRelocationEncoding::X86Branch
                    )
                {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
                for (actual, expected) in [
                    (self.abi.runtime_ctx.minimum_layout, AbiLayout::new(32, 8)),
                    (self.abi.code_ctx.minimum_layout, code_layout),
                    (self.abi.native_frame.minimum_layout, frame_layout),
                ] {
                    if actual != expected {
                        return Err(ArtifactManifestError::IntegerProductGraph);
                    }
                }
                    Ok(())
    }

    fn validate_scoped_product_graph(&self) -> Result<(), ArtifactManifestError> {
        let prepared_effect_product = matches!(
            self.key.dimensions().product,
            crate::NativeExecutionProduct::PreparedBifEffectLoopAbi21
        );
        let scoped_role = |role| {
            matches!(
                role,
                NativeFunctionRole::ScopedTermControlEntry
                    | NativeFunctionRole::ScopedTermControlBody
                    | NativeFunctionRole::ScopedTermControlOperationThunk
            )
        };
        let prepared_effect_role = |role| {
            matches!(
                role,
                NativeFunctionRole::PreparedBifEffectLoopEntry
                    | NativeFunctionRole::PreparedBifEffectLoopBody
                    | NativeFunctionRole::PreparedBifEffectCallout
            )
        };
        let (entry_role, body_role, thunk_role, graph_error, fixed_layouts) =
            match self.key.dimensions().product {
                crate::NativeExecutionProduct::ScopedTermControlAbi30 => {
                    self.key
                        .scoped_term_control_fingerprints()
                        .map_err(|_| ArtifactManifestError::ScopedTermProductGraph)?;
                    (
                        NativeFunctionRole::ScopedTermControlEntry,
                        NativeFunctionRole::ScopedTermControlBody,
                        NativeFunctionRole::ScopedTermControlOperationThunk,
                        ArtifactManifestError::ScopedTermProductGraph,
                        Some([
                            AbiLayout::new(40, 8),
                            AbiLayout::new(32, 8),
                            AbiLayout::new(40, 8),
                        ]),
                    )
                }
                crate::NativeExecutionProduct::PreparedBifEffectLoopAbi21 => {
                    self.key
                        .prepared_bif_effect_loop_fingerprints()
                        .map_err(|_| ArtifactManifestError::PreparedEffectLoopProductGraph)?;
                    (
                        NativeFunctionRole::PreparedBifEffectLoopEntry,
                        NativeFunctionRole::PreparedBifEffectLoopBody,
                        NativeFunctionRole::PreparedBifEffectCallout,
                        ArtifactManifestError::PreparedEffectLoopProductGraph,
                        Some([
                            AbiLayout::new(48, 8),
                            AbiLayout::new(24, 4),
                            AbiLayout::new(128, 8),
                        ]),
                    )
                }
                #[cfg(feature = "integer-machine-child-jit")]
                crate::NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21 => {
                    for definition in &self.definitions {
                        let role = definition.identity.role();
                        if scoped_role(role) || prepared_effect_role(role) {
                            return Err(ArtifactManifestError::ScopedTermProductGraph);
                        }
                    }
                    return Ok(());
                }
                crate::NativeExecutionProduct::LegacyOwningAbi12
                | crate::NativeExecutionProduct::ExecutionWordIntegerAbi20 => {
                    for definition in &self.definitions {
                        let role = definition.identity.role();
                        if scoped_role(role) || prepared_effect_role(role) {
                            return Err(ArtifactManifestError::ScopedTermProductGraph);
                        }
                    }
                    return Ok(());
                }
            };
        if self.definitions.len() != 3 || self.relocations.len() < 2 {
            return Err(graph_error);
        }
        let find = |role| {
            self.definitions
                .iter()
                .find(|definition| definition.identity.role() == role)
                .ok_or_else(|| graph_error.clone())
        };
        let entry = find(entry_role)?;
        let body = find(body_role)?;
        let thunk = find(thunk_role)?;
        if entry.linkage != ArtifactDefinitionLinkage::CatalogEntry
            || body.linkage != ArtifactDefinitionLinkage::InternalBody
            || thunk.linkage != ArtifactDefinitionLinkage::InternalBody
            || entry.identity.entry_label() != body.identity.entry_label()
            || entry.identity.entry_label() != thunk.identity.entry_label()
            || entry.local_contexts != [body.identity]
            || body.local_contexts != [thunk.identity]
            || !thunk.local_contexts.is_empty()
            || self.definitions.iter().any(|definition| {
                definition.calling_convention != ArtifactCallConvention::SystemV
                    || !definition.materials.is_empty()
            })
        {
            return Err(graph_error.clone());
        }
        let mut entry_calls = 0;
        let mut body_calls = 0;
        for relocation in &self.relocations {
            if relocation.size_bits != 32
                || !matches!(
                    relocation.kind,
                    ArtifactRelocationKind::Relative | ArtifactRelocationKind::PltRelative
                )
                || !matches!(
                    relocation.encoding,
                    ArtifactRelocationEncoding::Generic | ArtifactRelocationEncoding::X86Branch
                )
            {
                return Err(graph_error.clone());
            }
            if relocation.source == entry.identity && relocation.target == body.identity {
                entry_calls += 1;
            } else if relocation.source == body.identity && relocation.target == thunk.identity {
                body_calls += 1;
            } else {
                return Err(graph_error.clone());
            }
        }
        if entry_calls != 1
            || if prepared_effect_product {
                body_calls != 1
            } else {
                body_calls == 0
            }
        {
            return Err(graph_error);
        }
        if let Some(expected_layouts) = fixed_layouts {
            for (actual, expected) in [
                self.abi.runtime_ctx.minimum_layout,
                self.abi.code_ctx.minimum_layout,
                self.abi.native_frame.minimum_layout,
            ]
            .into_iter()
            .zip(expected_layouts)
            {
                if actual != expected {
                    return Err(graph_error.clone());
                }
            }
        }
        Ok(())
    }

    fn validate_abi(&self) -> Result<(), ArtifactManifestError> {
        let version = self.key.dimensions().product.abi_version();
        for (what, requirement, expected_kind) in [
            (
                "runtime context",
                self.abi.runtime_ctx,
                AbiKind::RUNTIME_CTX,
            ),
            ("code context", self.abi.code_ctx, AbiKind::CODE_CTX),
            ("native frame", self.abi.native_frame, AbiKind::NATIVE_FRAME),
        ] {
            let provided = AbiHeader::new(
                requirement.kind,
                requirement.minimum_version,
                requirement.minimum_layout,
            );
            if let Err(error) = provided.check(AbiRequirement {
                kind: expected_kind,
                minimum_version: version,
                minimum_layout: AbiLayout::of::<AbiHeader>(),
            }) {
                return Err(match error {
                    AbiCompatibilityError::Magic { .. } => {
                        unreachable!("AbiHeader::new sets valid magic")
                    }
                    AbiCompatibilityError::Kind {
                        required: expected,
                        actual,
                    } => ArtifactManifestError::AbiKind {
                        what,
                        expected,
                        actual,
                    },
                    AbiCompatibilityError::Version {
                        required: expected,
                        actual,
                    } => ArtifactManifestError::AbiVersion {
                        what,
                        expected,
                        actual,
                    },
                    AbiCompatibilityError::Layout { .. } => ArtifactManifestError::AbiLayout {
                        what,
                        layout: requirement.minimum_layout,
                    },
                });
            }
            if requirement.minimum_version != version {
                return Err(ArtifactManifestError::AbiVersion {
                    what,
                    expected: version,
                    actual: requirement.minimum_version,
                });
            }
        }
        let expected_count =
            u32::try_from(NativeHelper::COUNT).expect("native helper catalog count fits u32");
        if self.abi.helper_catalog != HELPER_CATALOG_VERSION
            || self.abi.helper_count != expected_count
        {
            return Err(ArtifactManifestError::HelperRequirement {
                expected_version: HELPER_CATALOG_VERSION,
                actual_version: self.abi.helper_catalog,
                expected_count,
                actual_count: self.abi.helper_count,
            });
        }
        Ok(())
    }
}
