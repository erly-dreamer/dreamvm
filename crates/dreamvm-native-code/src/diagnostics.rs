//! Backend-neutral identity and source vocabulary for native diagnostics.
//!
//! These values identify diagnostic records. They are not part of the native
//! runtime ABI or the persistent artifact manifest.

use crate::{ArtifactKeyDigest, NativeFunctionIdentity};
use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};

/// Version of the native diagnostic sidecar vocabulary.
///
/// This version is intentionally independent from the runtime ABI, artifact
/// key, and object-manifest versions. Increment it when a persisted diagnostic
/// record changes meaning or encoding.
pub const NATIVE_DIAGNOSTIC_SCHEMA_VERSION: u32 = 1;

/// Definition identity shared by matched AOT and JIT front halves.
///
/// Raw-BEAM definitions can be compared across tiers. A synthetic source is
/// process-local and remains useful for one live diagnostic capture, but it is
/// not a durable cross-process join key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SharedNativeDefinitionIdentity {
    source: BeamSourceIdentity,
    function: NativeFunctionIdentity,
}

impl SharedNativeDefinitionIdentity {
    /// Construct a shared definition identity.
    pub const fn new(source: BeamSourceIdentity, function: NativeFunctionIdentity) -> Self {
        Self { source, function }
    }

    /// Return the exact source generation.
    pub const fn source(self) -> BeamSourceIdentity {
        self.source
    }

    /// Return the entry-label and native-role identity within the module.
    pub const fn function(self) -> NativeFunctionIdentity {
        self.function
    }

    /// Return whether this identity can be joined across processes and tiers.
    pub const fn is_durable(self) -> bool {
        matches!(self.source, BeamSourceIdentity::RawBeam(_))
    }
}

/// Backend product that emitted one diagnostic definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeDiagnosticProduct {
    /// A definition compiled into the process-local live JIT arena.
    LiveJit,
    /// A definition emitted into one deterministic static artifact.
    StaticArtifact(ArtifactKeyDigest),
}

/// Human navigation data for one BEAM definition.
///
/// MFA text is not a durable definition identity. Atom spelling is retained so
/// maintainers can navigate a diagnostic record without consulting a separate
/// atom table.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDiagnosticMfa {
    module: String,
    function: String,
    arity: u32,
    entry_label: u32,
}

impl NativeDiagnosticMfa {
    /// Construct human-readable module, function, arity, and entry navigation
    /// data.
    pub fn new(
        module: impl Into<String>,
        function: impl Into<String>,
        arity: u32,
        entry_label: u32,
    ) -> Self {
        Self {
            module: module.into(),
            function: function.into(),
            arity,
            entry_label,
        }
    }

    /// Return the module atom spelling.
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Return the function atom spelling.
    pub fn function(&self) -> &str {
        &self.function
    }

    /// Return the function arity.
    pub const fn arity(&self) -> u32 {
        self.arity
    }

    /// Return the BEAM entry label for this navigation target.
    pub const fn entry_label(&self) -> u32 {
        self.entry_label
    }
}

/// Exact identity and navigation data for one native diagnostic definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeDiagnosticDefinition {
    shared: SharedNativeDefinitionIdentity,
    product: NativeDiagnosticProduct,
    navigation: Vec<NativeDiagnosticMfa>,
}

impl NativeDiagnosticDefinition {
    /// Construct a live-JIT diagnostic identity.
    ///
    /// Live JIT compilation accepts both exact raw BEAM and process-local
    /// synthetic modules. Only the raw-BEAM form is a durable AOT/JIT join key.
    pub fn live_jit(
        source: BeamSourceIdentity,
        function: NativeFunctionIdentity,
        navigation: Vec<NativeDiagnosticMfa>,
    ) -> Self {
        Self {
            shared: SharedNativeDefinitionIdentity::new(source, function),
            product: NativeDiagnosticProduct::LiveJit,
            navigation,
        }
    }

    /// Construct a static-artifact diagnostic identity.
    ///
    /// Static artifacts require an exact raw-BEAM source by construction.
    pub fn static_artifact(
        source: RawBeamSha256,
        artifact: ArtifactKeyDigest,
        function: NativeFunctionIdentity,
        navigation: Vec<NativeDiagnosticMfa>,
    ) -> Self {
        Self {
            shared: SharedNativeDefinitionIdentity::new(
                BeamSourceIdentity::RawBeam(source),
                function,
            ),
            product: NativeDiagnosticProduct::StaticArtifact(artifact),
            navigation,
        }
    }

    /// Return the identity compared across matched AOT and JIT front halves.
    pub const fn shared(&self) -> SharedNativeDefinitionIdentity {
        self.shared
    }

    /// Return the backend product that emitted this definition.
    pub const fn product(&self) -> NativeDiagnosticProduct {
        self.product
    }

    /// Return human-readable MFA navigation targets.
    ///
    /// An internal shared definition can cover multiple BEAM functions, so
    /// navigation is an ordered collection rather than part of identity.
    pub fn navigation(&self) -> &[NativeDiagnosticMfa] {
        &self.navigation
    }
}

/// Compiler-generated source category with no direct BEAM instruction offset.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntheticSourceKind {
    /// Native entry and frame setup outside a lowered BEAM instruction.
    EntrySetup = 1,
    /// A native wrapper's argument or target setup.
    WrapperSetup = 2,
    /// Definition prologue outside entry setup.
    Prologue = 3,
    /// Definition epilogue and return plumbing.
    Epilogue = 4,
    /// A specialization or semantic guard.
    Guard = 5,
    /// Reduction-accounting machinery.
    Reduction = 6,
    /// Yield and native-resume machinery.
    Yield = 7,
    /// Error or unwind construction.
    Error = 8,
    /// Interpreter replay or native deoptimization machinery.
    Deopt = 9,
    /// Runtime-material lookup or projection.
    Material = 10,
    /// Local native-context lookup or projection.
    LocalContext = 11,
}

/// Origin named by one definition-local source-table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeSourceLocation {
    /// Original instruction offset in the lowered `DreamModule` instruction
    /// stream.
    BeamInstruction {
        /// Exact offset in the module instruction stream.
        offset: u64,
    },
    /// Compiler-generated code associated with a named semantic category.
    Synthetic {
        /// Stable compiler-generated semantic category.
        kind: SyntheticSourceKind,
        /// Closest originating BEAM instruction when one exists.
        nearest_beam_offset: Option<u64>,
    },
}

/// Dense definition-local identifier stored in Cranelift's `SourceLoc` bits.
///
/// The sidecar resolves this value through its source table. It does not pack a
/// BEAM offset or compiler-generated category into Cranelift's 32-bit field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeSourceId(u32);

impl NativeSourceId {
    /// Construct an identifier from a dense source-table index.
    ///
    /// The all-ones value is reserved for Cranelift's unattributed default.
    pub const fn from_index(index: usize) -> Option<Self> {
        if index < u32::MAX as usize {
            Some(Self(index as u32))
        } else {
            None
        }
    }

    /// Return the dense source-table index.
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// Return the opaque bits to attach to a Cranelift instruction.
    pub const fn cranelift_bits(self) -> u32 {
        self.0
    }

    /// Decode an identifier carried through Cranelift.
    ///
    /// Cranelift's all-ones default returns `None` so diagnostics cannot
    /// silently treat unattributed code as a source-table entry.
    pub const fn from_cranelift_bits(bits: u32) -> Option<Self> {
        if bits == u32::MAX {
            None
        } else {
            Some(Self(bits))
        }
    }
}

/// One dense source-table entry for a native definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NativeSourceSite {
    id: NativeSourceId,
    origin: NativeSourceLocation,
}

impl NativeSourceSite {
    /// Construct a source-table entry.
    pub const fn new(id: NativeSourceId, origin: NativeSourceLocation) -> Self {
        Self { id, origin }
    }

    /// Return the identifier attached to Cranelift instructions.
    pub const fn id(self) -> NativeSourceId {
        self.id
    }

    /// Return the BEAM or compiler-generated origin.
    pub const fn origin(self) -> NativeSourceLocation {
        self.origin
    }
}

#[cfg(test)]
mod tests {
    use crate::{ArtifactKeyDigest, NativeFunctionIdentity, NativeFunctionRole};
    use dreamvm_loader::RawBeamSha256;

    use super::*;

    #[test]
    fn matched_raw_definition_has_one_shared_identity_across_products() {
        let raw = RawBeamSha256::new([0x11; 32]);
        let function = NativeFunctionIdentity::new(7, NativeFunctionRole::FusedEntry);
        let navigation = vec![NativeDiagnosticMfa::new("probe", "run", 2, 7)];
        let jit = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::RawBeam(raw),
            function,
            navigation.clone(),
        );
        let aot = NativeDiagnosticDefinition::static_artifact(
            raw,
            ArtifactKeyDigest::new([0x22; 32]),
            function,
            navigation,
        );

        assert_eq!(jit.shared(), aot.shared());
        assert!(jit.shared().is_durable());
        assert_eq!(jit.product(), NativeDiagnosticProduct::LiveJit);
        assert!(matches!(
            aot.product(),
            NativeDiagnosticProduct::StaticArtifact(_)
        ));
    }

    #[test]
    fn synthetic_live_definition_is_explicitly_not_durable() {
        let definition = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::Synthetic,
            NativeFunctionIdentity::new(3, NativeFunctionRole::Entry),
            vec![NativeDiagnosticMfa::new("probe", "synthetic", 0, 3)],
        );

        assert!(!definition.shared().is_durable());
    }

    #[test]
    fn source_ids_resolve_beam_and_synthetic_origins_through_a_table() {
        let beam_id = NativeSourceId::from_index(0).unwrap();
        let synthetic_id = NativeSourceId::from_index(1).unwrap();
        let sites = [
            NativeSourceSite::new(
                beam_id,
                NativeSourceLocation::BeamInstruction { offset: 42 },
            ),
            NativeSourceSite::new(
                synthetic_id,
                NativeSourceLocation::Synthetic {
                    kind: SyntheticSourceKind::Deopt,
                    nearest_beam_offset: Some(42),
                },
            ),
        ];

        assert_eq!(
            NativeSourceId::from_cranelift_bits(beam_id.cranelift_bits()),
            Some(beam_id)
        );
        assert_eq!(sites[beam_id.index()].id(), beam_id);
        assert_eq!(
            sites[synthetic_id.index()].origin(),
            NativeSourceLocation::Synthetic {
                kind: SyntheticSourceKind::Deopt,
                nearest_beam_offset: Some(42),
            }
        );
        assert_eq!(NativeSourceId::from_index(u32::MAX as usize), None);
        assert_eq!(NativeSourceId::from_cranelift_bits(u32::MAX), None);
    }
}
