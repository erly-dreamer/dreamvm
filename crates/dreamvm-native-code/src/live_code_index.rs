//! Run-local address attribution for finalized live-JIT definitions.
//!
//! An address is not a native definition identity. Executable arenas may reuse
//! an address after code retirement, and a later profiling run may happen to
//! receive the same virtual address. This module therefore binds every address
//! range to an explicit run epoch and a half-open lifetime on that run's shared
//! capture clock. The definition join reuses [`NativeDiagnosticDefinition`] and
//! [`NativeDiagnosticProducerIdentity`] rather than deriving an identity from a
//! symbol or address.

use std::cmp::Ordering;
use std::fmt;

use dreamvm_loader::BeamSourceIdentity;

use crate::{
    NativeDiagnosticDefinition, NativeDiagnosticMfa, NativeDiagnosticProducerIdentity,
    NativeDiagnosticProduct,
};

/// Opaque identity of one live-code profiling run.
///
/// The producer must mint a fresh nonzero value for each captured workload
/// process. Samples and the index must carry the same value; equality is the
/// only supported interpretation of these bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeLiveCodeRunEpoch([u8; 16]);

impl NativeLiveCodeRunEpoch {
    /// Construct a nonzero run epoch.
    ///
    /// # Errors
    ///
    /// Returns [`NativeLiveCodeIndexError::ZeroRunEpoch`] for the reserved
    /// all-zero value.
    pub fn new(bytes: [u8; 16]) -> Result<Self, NativeLiveCodeIndexError> {
        if bytes == [0; 16] {
            return Err(NativeLiveCodeIndexError::ZeroRunEpoch);
        }
        Ok(Self(bytes))
    }

    /// Borrow the opaque run-epoch bytes.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

/// One point on the monotonic clock shared by a live-code index and samples.
///
/// The unit and origin are capture-protocol choices. Values are meaningful
/// only within one [`NativeLiveCodeRunEpoch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeLiveCodeTime(u64);

impl NativeLiveCodeTime {
    /// Construct a capture-clock point.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Return the capture-clock value.
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Nonempty process-local executable address range.
///
/// The range is half-open: `start <= address < end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeLiveCodeAddressRange {
    start: u64,
    end: u64,
}

impl NativeLiveCodeAddressRange {
    /// Construct a non-null, nonempty address range from a start and byte size.
    ///
    /// # Errors
    ///
    /// Rejects a null start, zero size, or end-address overflow.
    pub fn new(start: u64, size: u64) -> Result<Self, NativeLiveCodeIndexError> {
        if start == 0 {
            return Err(NativeLiveCodeIndexError::ZeroAddress);
        }
        if size == 0 {
            return Err(NativeLiveCodeIndexError::ZeroRangeSize);
        }
        let end = start
            .checked_add(size)
            .ok_or(NativeLiveCodeIndexError::AddressRangeOverflow)?;
        Ok(Self { start, end })
    }

    /// Return the inclusive start address.
    pub const fn start(self) -> u64 {
        self.start
    }

    /// Return the exclusive end address.
    pub const fn end(self) -> u64 {
        self.end
    }

    /// Return the range size in bytes.
    pub const fn size(self) -> u64 {
        self.end - self.start
    }

    /// Return whether this range contains `address`.
    pub const fn contains(self, address: u64) -> bool {
        self.start <= address && address < self.end
    }

    fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

/// Half-open lifetime of one finalized code range within a profiling run.
///
/// `retired == None` means the code remained live when capture stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NativeLiveCodeLifetime {
    published: NativeLiveCodeTime,
    retired: Option<NativeLiveCodeTime>,
}

impl NativeLiveCodeLifetime {
    /// Construct a lifetime whose retirement, when present, follows publish.
    ///
    /// # Errors
    ///
    /// Returns [`NativeLiveCodeIndexError::InvalidCodeLifetime`] when retirement
    /// does not strictly follow publication.
    pub fn new(
        published: NativeLiveCodeTime,
        retired: Option<NativeLiveCodeTime>,
    ) -> Result<Self, NativeLiveCodeIndexError> {
        if retired.is_some_and(|retired| retired <= published) {
            return Err(NativeLiveCodeIndexError::InvalidCodeLifetime);
        }
        Ok(Self { published, retired })
    }

    /// Return when the code range became executable.
    pub const fn published(self) -> NativeLiveCodeTime {
        self.published
    }

    /// Return when the range stopped naming this code, if capture observed it.
    pub const fn retired(self) -> Option<NativeLiveCodeTime> {
        self.retired
    }

    /// Return whether code was live at `time`.
    pub const fn contains(self, time: NativeLiveCodeTime) -> bool {
        self.published.0 <= time.0
            && match self.retired {
                Some(retired) => time.0 < retired.0,
                None => true,
            }
    }

    fn overlaps(self, other: Self) -> bool {
        let self_before_other = self.retired.is_some_and(|end| end <= other.published);
        let other_before_self = other.retired.is_some_and(|end| end <= self.published);
        !self_before_other && !other_before_self
    }

    fn canonical_end(self) -> u64 {
        self.retired.map_or(u64::MAX, NativeLiveCodeTime::value)
    }
}

/// One finalized live-JIT code instance in a run-local address index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NativeLiveCodeEntry {
    definition: NativeDiagnosticDefinition,
    producer: NativeDiagnosticProducerIdentity,
    range: NativeLiveCodeAddressRange,
    lifetime: NativeLiveCodeLifetime,
}

impl NativeLiveCodeEntry {
    /// Bind one existing live diagnostic identity to its run-local placement.
    ///
    /// Static definitions, synthetic sources, and a producer compiled from
    /// different raw BEAM bytes are rejected. This keeps the address index a
    /// navigation layer over the existing diagnostic identity contract.
    ///
    /// # Errors
    ///
    /// Rejects a non-live product, a synthetic source, or producer provenance
    /// that names different raw BEAM bytes.
    pub fn new(
        definition: &NativeDiagnosticDefinition,
        producer: &NativeDiagnosticProducerIdentity,
        range: NativeLiveCodeAddressRange,
        lifetime: NativeLiveCodeLifetime,
    ) -> Result<Self, NativeLiveCodeIndexError> {
        if definition.product() != NativeDiagnosticProduct::LiveJit {
            return Err(NativeLiveCodeIndexError::DefinitionIsNotLiveJit);
        }
        let BeamSourceIdentity::RawBeam(raw_beam) = definition.shared().source() else {
            return Err(NativeLiveCodeIndexError::SyntheticDefinition);
        };
        if producer.raw_beam() != raw_beam {
            return Err(NativeLiveCodeIndexError::ProducerSourceMismatch);
        }
        Ok(Self {
            definition: definition.clone(),
            producer: producer.clone(),
            range,
            lifetime,
        })
    }

    /// Return the existing exact live diagnostic definition identity.
    pub const fn definition(&self) -> &NativeDiagnosticDefinition {
        &self.definition
    }

    /// Return the existing exact diagnostic producer identity.
    pub const fn producer(&self) -> &NativeDiagnosticProducerIdentity {
        &self.producer
    }

    /// Return the executable address range.
    pub const fn range(&self) -> NativeLiveCodeAddressRange {
        self.range
    }

    /// Return the range's lifetime within the capture run.
    pub const fn lifetime(&self) -> NativeLiveCodeLifetime {
        self.lifetime
    }

    fn contains(&self, address: u64, time: NativeLiveCodeTime) -> bool {
        self.range.contains(address) && self.lifetime.contains(time)
    }
}

/// Canonical run-local index of finalized live-JIT address ranges.
///
/// Entries may reuse or overlap an address only when their lifetimes do not
/// overlap. Construction sorts entries canonically, rejects duplicates, and
/// guarantees that one `(address, time)` resolves to at most one definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeLiveCodeIndex {
    run_epoch: NativeLiveCodeRunEpoch,
    entries: Vec<NativeLiveCodeEntry>,
}

impl NativeLiveCodeIndex {
    /// Construct and validate one complete run-local index.
    ///
    /// # Errors
    ///
    /// Rejects an exact duplicate or two address ranges whose code lifetimes
    /// overlap.
    pub fn try_new(
        run_epoch: NativeLiveCodeRunEpoch,
        mut entries: Vec<NativeLiveCodeEntry>,
    ) -> Result<Self, NativeLiveCodeIndexError> {
        entries.sort_by(canonical_entry_cmp);

        if entries.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(NativeLiveCodeIndexError::DuplicateEntry);
        }

        for first_index in 0..entries.len() {
            let first = &entries[first_index];
            for second in &entries[first_index + 1..] {
                if second.range.start >= first.range.end {
                    break;
                }
                if first.range.overlaps(second.range) && first.lifetime.overlaps(second.lifetime) {
                    return Err(NativeLiveCodeIndexError::OverlappingLiveRanges {
                        first: first.range,
                        second: second.range,
                    });
                }
            }
        }

        Ok(Self { run_epoch, entries })
    }

    /// Return the exact profiling-run epoch.
    pub const fn run_epoch(&self) -> NativeLiveCodeRunEpoch {
        self.run_epoch
    }

    /// Return entries in canonical address, lifetime, and diagnostic order.
    pub fn entries(&self) -> &[NativeLiveCodeEntry] {
        &self.entries
    }

    /// Resolve one sampled address and time within the explicitly named run.
    ///
    /// A run mismatch fails loud instead of treating another run's address as
    /// unattributed. A successful `None` means no code was live at this address
    /// and time in the matching run. This first inert contract scans canonical
    /// entries; an offline consumer may derive a range-partitioned accelerator
    /// without changing index identity or validation.
    ///
    /// # Errors
    ///
    /// Returns [`NativeLiveCodeIndexError::RunEpochMismatch`] when the sample
    /// and index name different profiling runs.
    pub fn resolve(
        &self,
        run_epoch: NativeLiveCodeRunEpoch,
        time: NativeLiveCodeTime,
        address: u64,
    ) -> Result<Option<&NativeLiveCodeEntry>, NativeLiveCodeIndexError> {
        if run_epoch != self.run_epoch {
            return Err(NativeLiveCodeIndexError::RunEpochMismatch);
        }
        Ok(self
            .entries
            .iter()
            .find(|entry| entry.contains(address, time)))
    }
}

fn canonical_entry_cmp(first: &NativeLiveCodeEntry, second: &NativeLiveCodeEntry) -> Ordering {
    first
        .range
        .cmp(&second.range)
        .then_with(|| first.lifetime.published.cmp(&second.lifetime.published))
        .then_with(|| {
            first
                .lifetime
                .canonical_end()
                .cmp(&second.lifetime.canonical_end())
        })
        .then_with(|| {
            raw_source(&first.definition)
                .as_bytes()
                .cmp(raw_source(&second.definition).as_bytes())
        })
        .then_with(|| {
            first
                .definition
                .shared()
                .function()
                .cmp(&second.definition.shared().function())
        })
        .then_with(|| {
            canonical_navigation_cmp(
                first.definition.navigation(),
                second.definition.navigation(),
            )
        })
        .then_with(|| {
            first
                .producer
                .fingerprint()
                .cmp(&second.producer.fingerprint())
        })
        .then_with(|| {
            first
                .producer
                .canonical_contract()
                .cmp(second.producer.canonical_contract())
        })
}

fn canonical_navigation_cmp(
    first: &[NativeDiagnosticMfa],
    second: &[NativeDiagnosticMfa],
) -> Ordering {
    first
        .iter()
        .zip(second)
        .map(|(first, second)| {
            first
                .module()
                .cmp(second.module())
                .then_with(|| first.function().cmp(second.function()))
                .then_with(|| first.arity().cmp(&second.arity()))
                .then_with(|| first.entry_label().cmp(&second.entry_label()))
        })
        .find(|order| *order != Ordering::Equal)
        .unwrap_or_else(|| first.len().cmp(&second.len()))
}

fn raw_source(definition: &NativeDiagnosticDefinition) -> dreamvm_loader::RawBeamSha256 {
    match definition.shared().source() {
        BeamSourceIdentity::RawBeam(raw_beam) => raw_beam,
        BeamSourceIdentity::Synthetic => {
            unreachable!("NativeLiveCodeEntry rejects synthetic definitions")
        }
    }
}

/// Invalid run-local live-code attribution data or lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeLiveCodeIndexError {
    /// The all-zero value is reserved and cannot identify a capture run.
    ZeroRunEpoch,
    /// A finalized executable range cannot start at the null address.
    ZeroAddress,
    /// A finalized executable range must contain at least one byte.
    ZeroRangeSize,
    /// Adding the code size to its start address overflowed `u64`.
    AddressRangeOverflow,
    /// A retirement point must follow the publication point.
    InvalidCodeLifetime,
    /// Only a live-JIT diagnostic definition can enter this index.
    DefinitionIsNotLiveJit,
    /// Synthetic definitions have no exact producer source identity.
    SyntheticDefinition,
    /// The definition and producer name different raw BEAM bytes.
    ProducerSourceMismatch,
    /// The same exact entry was supplied more than once.
    DuplicateEntry,
    /// Two simultaneously live code instances claim overlapping addresses.
    OverlappingLiveRanges {
        /// First canonical range.
        first: NativeLiveCodeAddressRange,
        /// Second canonical range.
        second: NativeLiveCodeAddressRange,
    },
    /// A sample names a different profiling run than the index.
    RunEpochMismatch,
}

impl fmt::Display for NativeLiveCodeIndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroRunEpoch => f.write_str("live-code run epoch is zero"),
            Self::ZeroAddress => f.write_str("live-code address is zero"),
            Self::ZeroRangeSize => f.write_str("live-code range size is zero"),
            Self::AddressRangeOverflow => f.write_str("live-code address range overflows u64"),
            Self::InvalidCodeLifetime => {
                f.write_str("live-code retirement must follow publication")
            }
            Self::DefinitionIsNotLiveJit => {
                f.write_str("live-code index definition is not a live-JIT diagnostic")
            }
            Self::SyntheticDefinition => {
                f.write_str("live-code index definition has synthetic source identity")
            }
            Self::ProducerSourceMismatch => {
                f.write_str("live-code definition and producer source identities differ")
            }
            Self::DuplicateEntry => f.write_str("live-code index contains a duplicate entry"),
            Self::OverlappingLiveRanges { first, second } => write!(
                f,
                "simultaneously live code ranges overlap: {:#x}..{:#x} and {:#x}..{:#x}",
                first.start, first.end, second.start, second.end
            ),
            Self::RunEpochMismatch => {
                f.write_str("sample and live-code index name different run epochs")
            }
        }
    }
}

impl std::error::Error for NativeLiveCodeIndexError {}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};

    use crate::{
        AbiVersion, ArtifactDimensions, ArtifactKeyDigest, ArtifactSchemaVersions, CodegenPolicy,
        CompilerIdentity, Fingerprint, NativeDiagnosticMfa, NativeFunctionIdentity,
        NativeFunctionRole, RuntimeIdentity, TargetSpec,
    };

    use super::*;

    fn dimensions() -> ArtifactDimensions {
        ArtifactDimensions {
            schemas: ArtifactSchemaVersions {
                native_abi: AbiVersion::new(1, 2),
                manifest: 1,
                lowering: 2,
                helper: 3,
                dispatch: 4,
                admission: 5,
                deopt: 6,
                continuation: 7,
                cost: 8,
            },
            compiler: CompilerIdentity {
                backend: "cranelift".to_owned(),
                version: "0.133.1".to_owned(),
                shared_flags: BTreeMap::from([("opt_level".to_owned(), "speed".to_owned())]),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29.0.5".to_owned(),
                runtime_profile: "full".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::from(["unsafe-jit".to_owned()]),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0x41; 32]),
                bif_abi: Fingerprint::new([0x42; 32]),
            },
        }
    }

    fn identity(
        source_byte: u8,
        entry_label: u32,
    ) -> (NativeDiagnosticDefinition, NativeDiagnosticProducerIdentity) {
        let raw = RawBeamSha256::new([source_byte; 32]);
        (
            NativeDiagnosticDefinition::live_jit(
                BeamSourceIdentity::RawBeam(raw),
                NativeFunctionIdentity::new(entry_label, NativeFunctionRole::Entry),
                vec![NativeDiagnosticMfa::new(
                    "probe",
                    format!("run_{entry_label}"),
                    0,
                    entry_label,
                )],
            ),
            NativeDiagnosticProducerIdentity::new(raw, dimensions()),
        )
    }

    fn range(start: u64, size: u64) -> NativeLiveCodeAddressRange {
        NativeLiveCodeAddressRange::new(start, size).unwrap()
    }

    fn lifetime(start: u64, end: Option<u64>) -> NativeLiveCodeLifetime {
        NativeLiveCodeLifetime::new(
            NativeLiveCodeTime::new(start),
            end.map(NativeLiveCodeTime::new),
        )
        .unwrap()
    }

    fn entry(
        source_byte: u8,
        entry_label: u32,
        start: u64,
        size: u64,
        published: u64,
        retired: Option<u64>,
    ) -> NativeLiveCodeEntry {
        let (definition, producer) = identity(source_byte, entry_label);
        NativeLiveCodeEntry::new(
            &definition,
            &producer,
            range(start, size),
            lifetime(published, retired),
        )
        .unwrap()
    }

    fn run_epoch(byte: u8) -> NativeLiveCodeRunEpoch {
        NativeLiveCodeRunEpoch::new([byte; 16]).unwrap()
    }

    #[test]
    fn range_and_lifetime_reject_invalid_bounds() {
        assert_eq!(
            NativeLiveCodeRunEpoch::new([0; 16]),
            Err(NativeLiveCodeIndexError::ZeroRunEpoch)
        );
        assert_eq!(
            NativeLiveCodeAddressRange::new(0, 1),
            Err(NativeLiveCodeIndexError::ZeroAddress)
        );
        assert_eq!(
            NativeLiveCodeAddressRange::new(1, 0),
            Err(NativeLiveCodeIndexError::ZeroRangeSize)
        );
        assert_eq!(
            NativeLiveCodeAddressRange::new(u64::MAX, 1),
            Err(NativeLiveCodeIndexError::AddressRangeOverflow)
        );
        assert_eq!(
            NativeLiveCodeLifetime::new(
                NativeLiveCodeTime::new(7),
                Some(NativeLiveCodeTime::new(7))
            ),
            Err(NativeLiveCodeIndexError::InvalidCodeLifetime)
        );
        assert_eq!(
            NativeLiveCodeLifetime::new(
                NativeLiveCodeTime::new(7),
                Some(NativeLiveCodeTime::new(6))
            ),
            Err(NativeLiveCodeIndexError::InvalidCodeLifetime)
        );
    }

    #[test]
    fn entry_reuses_and_validates_diagnostic_identity() {
        let (definition, producer) = identity(0x11, 7);
        let item = NativeLiveCodeEntry::new(
            &definition,
            &producer,
            range(0x1000, 0x40),
            lifetime(2, None),
        )
        .unwrap();
        assert_eq!(item.definition().shared(), definition.shared());
        assert_eq!(item.producer(), &producer);

        let static_definition = NativeDiagnosticDefinition::static_artifact(
            producer.raw_beam(),
            ArtifactKeyDigest::new([0x77; 32]),
            definition.shared().function(),
            definition.navigation().to_vec(),
        );
        assert_eq!(
            NativeLiveCodeEntry::new(
                &static_definition,
                &producer,
                range(0x1000, 0x40),
                lifetime(2, None)
            ),
            Err(NativeLiveCodeIndexError::DefinitionIsNotLiveJit)
        );

        let synthetic = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::Synthetic,
            definition.shared().function(),
            definition.navigation().to_vec(),
        );
        assert_eq!(
            NativeLiveCodeEntry::new(
                &synthetic,
                &producer,
                range(0x1000, 0x40),
                lifetime(2, None)
            ),
            Err(NativeLiveCodeIndexError::SyntheticDefinition)
        );

        let (_, other_producer) = identity(0x22, 7);
        assert_eq!(
            NativeLiveCodeEntry::new(
                &definition,
                &other_producer,
                range(0x1000, 0x40),
                lifetime(2, None)
            ),
            Err(NativeLiveCodeIndexError::ProducerSourceMismatch)
        );
    }

    #[test]
    fn index_is_canonical_and_rejects_duplicates() {
        let epoch = run_epoch(1);
        let high = entry(0x11, 9, 0x3000, 0x20, 1, None);
        let low = entry(0x11, 7, 0x1000, 0x20, 1, None);
        let forward = NativeLiveCodeIndex::try_new(epoch, vec![low.clone(), high.clone()]).unwrap();
        let reverse = NativeLiveCodeIndex::try_new(epoch, vec![high, low.clone()]).unwrap();
        assert_eq!(forward, reverse);
        assert_eq!(forward.entries()[0], low);

        assert_eq!(
            NativeLiveCodeIndex::try_new(epoch, vec![low.clone(), low]),
            Err(NativeLiveCodeIndexError::DuplicateEntry)
        );

        let (definition, producer) = identity(0x11, 7);
        let alternate_definition = NativeDiagnosticDefinition::live_jit(
            definition.shared().source(),
            definition.shared().function(),
            vec![NativeDiagnosticMfa::new("probe", "alternate", 0, 7)],
        );
        let alternate = NativeLiveCodeEntry::new(
            &alternate_definition,
            &producer,
            range(0x1000, 0x20),
            lifetime(1, None),
        )
        .unwrap();
        let duplicate = entry(0x11, 7, 0x1000, 0x20, 1, None);
        assert_eq!(
            NativeLiveCodeIndex::try_new(epoch, vec![duplicate.clone(), alternate, duplicate],),
            Err(NativeLiveCodeIndexError::DuplicateEntry)
        );
    }

    #[test]
    fn overlapping_addresses_require_disjoint_lifetimes() {
        let epoch = run_epoch(1);
        let first = entry(0x11, 7, 0x1000, 0x80, 1, Some(10));
        let simultaneous = entry(0x22, 9, 0x1040, 0x80, 9, Some(20));
        assert!(matches!(
            NativeLiveCodeIndex::try_new(epoch, vec![first.clone(), simultaneous]),
            Err(NativeLiveCodeIndexError::OverlappingLiveRanges { .. })
        ));

        let reused = entry(0x22, 9, 0x1000, 0x80, 10, None);
        let index = NativeLiveCodeIndex::try_new(epoch, vec![reused, first]).unwrap();
        assert_eq!(index.entries().len(), 2);

        let adjacent = entry(0x33, 11, 0x1080, 0x20, 1, None);
        assert!(
            NativeLiveCodeIndex::try_new(epoch, vec![index.entries()[0].clone(), adjacent]).is_ok()
        );
    }

    #[test]
    fn lookup_requires_run_and_lifetime_identity() {
        let epoch = run_epoch(1);
        let old = entry(0x11, 7, 0x1000, 0x40, 1, Some(10));
        let new = entry(0x22, 9, 0x1000, 0x40, 10, None);
        let index = NativeLiveCodeIndex::try_new(epoch, vec![new, old]).unwrap();

        let before = index
            .resolve(epoch, NativeLiveCodeTime::new(9), 0x1010)
            .unwrap()
            .unwrap();
        assert_eq!(
            before.definition().shared().source(),
            BeamSourceIdentity::RawBeam(RawBeamSha256::new([0x11; 32]))
        );

        let after = index
            .resolve(epoch, NativeLiveCodeTime::new(10), 0x1010)
            .unwrap()
            .unwrap();
        assert_eq!(
            after.definition().shared().source(),
            BeamSourceIdentity::RawBeam(RawBeamSha256::new([0x22; 32]))
        );
        assert_eq!(
            index.resolve(run_epoch(2), NativeLiveCodeTime::new(10), 0x1010),
            Err(NativeLiveCodeIndexError::RunEpochMismatch)
        );
        assert_eq!(
            index.resolve(epoch, NativeLiveCodeTime::new(10), 0x2000),
            Ok(None)
        );
    }
}
