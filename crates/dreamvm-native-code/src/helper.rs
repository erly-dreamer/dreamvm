//! Stable runtime-helper catalog for generated native code.

use core::fmt;

use sha2::{Digest, Sha256};

use crate::{AbiVersion, Fingerprint, HelperOrdinal, HelperSignatureId};

/// Current append-only runtime-helper catalog version.
pub const HELPER_CATALOG_VERSION: AbiVersion = AbiVersion::new(1, 0);

/// The single helper calling convention used by the current lowering.
///
/// The complete signature is `extern "C" fn(frame, code_ctx, a0, a1, a2) ->
/// u64`, where every argument occupies one native 64-bit word. The first two
/// words are the opaque native frame and code-context pointers.
pub const FRAME_CODE_3_U64_TO_U64: HelperSignatureId = HelperSignatureId::new(1);

/// Fingerprint the exact helper catalog consumed by generated native code.
///
/// The encoding is deliberately private but canonical: a fixed domain tag,
/// catalog version, entry count, then each dense ordinal and complete
/// signature identifier in catalog order. Function addresses and Rust symbol
/// names never participate.
pub fn helper_abi_fingerprint() -> Fingerprint {
    let mut hasher = Sha256::new();
    hasher.update(b"DREAM_NATIVE_HELPER_ABI_V1");
    hasher.update(HELPER_CATALOG_VERSION.major().to_le_bytes());
    hasher.update(HELPER_CATALOG_VERSION.minor().to_le_bytes());
    hasher.update((NativeHelper::COUNT as u32).to_le_bytes());
    for helper in NativeHelper::ALL {
        hasher.update(helper.ordinal().get().to_le_bytes());
        hasher.update(helper.signature().get().to_le_bytes());
    }
    Fingerprint::new(hasher.finalize().into())
}

/// Stable semantic operation selected by a generated helper call.
///
/// Discriminants are persistent ABI. Additions append a new explicit value and
/// a matching entry to [`NativeHelper::ALL`]; source reordering must never
/// renumber an existing operation.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[allow(missing_docs)]
pub enum NativeHelper {
    MoveXX = 0,
    MoveLiteralX = 1,
    MoveXY = 2,
    MoveYX = 3,
    MoveLiteralY = 4,
    Allocate = 5,
    Deallocate = 6,
    HeapNeed = 7,
    AppendCallExt = 8,
    AppendNilRhsCachedX = 9,
    AppendNilRhsX = 10,
    Bif2 = 11,
    Bif1 = 12,
    BsStartMatch = 13,
    BsMatch = 14,
    BsGetBinary2 = 15,
    IsEqExact = 16,
    IsGe = 17,
    IsLt = 18,
    IsInteger = 19,
    IsAtom = 20,
    IsPid = 21,
    IsNil = 22,
    IsList = 23,
    IsNonemptyList = 24,
    IsTuple = 25,
    IsMap = 26,
    IsFloat = 27,
    IsNumber = 28,
    IsBinary = 29,
    IsReference = 30,
    IsPort = 31,
    IsFunction = 32,
    IsFunction2 = 33,
    IsBoolean = 34,
    IsBitstring = 35,
    TestArity = 36,
    IsTaggedTuple = 37,
    SelectTupleArity = 38,
    SelectVal = 39,
    GetTupleElement = 40,
    GetHd = 41,
    GetTl = 42,
    GetList = 43,
    GetMapElements = 44,
    HasMapFields = 45,
    IsAnyNativeRecord = 46,
    IsNativeRecord = 47,
    GetRecordElements = 48,
    IsRecordAccessible = 49,
    GetRecordField = 50,
    PutList = 51,
    PutMapAssoc = 52,
    PutMapExact = 53,
    PutRecord = 54,
    PutTuple = 55,
    StoreBool = 56,
    StoreInt = 57,
    FilterRemNeZero = 58,
    SpillFrame = 59,
    TypedCurrentSpill = 60,
    RawTailUnwind = 61,
    ProcessExitContinue = 62,
    ProcessExitWait = 63,
    ProcessLoopRecPeek = 64,
    ProcessLoopRecEnd = 65,
    ProcessSend = 66,
    ProcessRemoveMessage = 67,
    ProcessWaitDrain = 68,
}

impl NativeHelper {
    /// Number of operations in the 1.0 catalog.
    pub const COUNT: usize = 69;

    /// Pinned catalog audit order. This list is deliberately explicit rather
    /// than derived from declaration or source traversal order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::MoveXX,
        Self::MoveLiteralX,
        Self::MoveXY,
        Self::MoveYX,
        Self::MoveLiteralY,
        Self::Allocate,
        Self::Deallocate,
        Self::HeapNeed,
        Self::AppendCallExt,
        Self::AppendNilRhsCachedX,
        Self::AppendNilRhsX,
        Self::Bif2,
        Self::Bif1,
        Self::BsStartMatch,
        Self::BsMatch,
        Self::BsGetBinary2,
        Self::IsEqExact,
        Self::IsGe,
        Self::IsLt,
        Self::IsInteger,
        Self::IsAtom,
        Self::IsPid,
        Self::IsNil,
        Self::IsList,
        Self::IsNonemptyList,
        Self::IsTuple,
        Self::IsMap,
        Self::IsFloat,
        Self::IsNumber,
        Self::IsBinary,
        Self::IsReference,
        Self::IsPort,
        Self::IsFunction,
        Self::IsFunction2,
        Self::IsBoolean,
        Self::IsBitstring,
        Self::TestArity,
        Self::IsTaggedTuple,
        Self::SelectTupleArity,
        Self::SelectVal,
        Self::GetTupleElement,
        Self::GetHd,
        Self::GetTl,
        Self::GetList,
        Self::GetMapElements,
        Self::HasMapFields,
        Self::IsAnyNativeRecord,
        Self::IsNativeRecord,
        Self::GetRecordElements,
        Self::IsRecordAccessible,
        Self::GetRecordField,
        Self::PutList,
        Self::PutMapAssoc,
        Self::PutMapExact,
        Self::PutRecord,
        Self::PutTuple,
        Self::StoreBool,
        Self::StoreInt,
        Self::FilterRemNeZero,
        Self::SpillFrame,
        Self::TypedCurrentSpill,
        Self::RawTailUnwind,
        Self::ProcessExitContinue,
        Self::ProcessExitWait,
        Self::ProcessLoopRecPeek,
        Self::ProcessLoopRecEnd,
        Self::ProcessSend,
        Self::ProcessRemoveMessage,
        Self::ProcessWaitDrain,
    ];

    /// Stable typed ordinal of this operation.
    pub const fn ordinal(self) -> HelperOrdinal {
        HelperOrdinal::new(self as u32)
    }

    /// Complete calling-signature identifier required by this operation.
    pub const fn signature(self) -> HelperSignatureId {
        FRAME_CODE_3_U64_TO_U64
    }
}

impl TryFrom<HelperOrdinal> for NativeHelper {
    type Error = UnknownHelperOrdinal;

    fn try_from(value: HelperOrdinal) -> Result<Self, Self::Error> {
        let helper = match value.get() {
            0 => Self::MoveXX,
            1 => Self::MoveLiteralX,
            2 => Self::MoveXY,
            3 => Self::MoveYX,
            4 => Self::MoveLiteralY,
            5 => Self::Allocate,
            6 => Self::Deallocate,
            7 => Self::HeapNeed,
            8 => Self::AppendCallExt,
            9 => Self::AppendNilRhsCachedX,
            10 => Self::AppendNilRhsX,
            11 => Self::Bif2,
            12 => Self::Bif1,
            13 => Self::BsStartMatch,
            14 => Self::BsMatch,
            15 => Self::BsGetBinary2,
            16 => Self::IsEqExact,
            17 => Self::IsGe,
            18 => Self::IsLt,
            19 => Self::IsInteger,
            20 => Self::IsAtom,
            21 => Self::IsPid,
            22 => Self::IsNil,
            23 => Self::IsList,
            24 => Self::IsNonemptyList,
            25 => Self::IsTuple,
            26 => Self::IsMap,
            27 => Self::IsFloat,
            28 => Self::IsNumber,
            29 => Self::IsBinary,
            30 => Self::IsReference,
            31 => Self::IsPort,
            32 => Self::IsFunction,
            33 => Self::IsFunction2,
            34 => Self::IsBoolean,
            35 => Self::IsBitstring,
            36 => Self::TestArity,
            37 => Self::IsTaggedTuple,
            38 => Self::SelectTupleArity,
            39 => Self::SelectVal,
            40 => Self::GetTupleElement,
            41 => Self::GetHd,
            42 => Self::GetTl,
            43 => Self::GetList,
            44 => Self::GetMapElements,
            45 => Self::HasMapFields,
            46 => Self::IsAnyNativeRecord,
            47 => Self::IsNativeRecord,
            48 => Self::GetRecordElements,
            49 => Self::IsRecordAccessible,
            50 => Self::GetRecordField,
            51 => Self::PutList,
            52 => Self::PutMapAssoc,
            53 => Self::PutMapExact,
            54 => Self::PutRecord,
            55 => Self::PutTuple,
            56 => Self::StoreBool,
            57 => Self::StoreInt,
            58 => Self::FilterRemNeZero,
            59 => Self::SpillFrame,
            60 => Self::TypedCurrentSpill,
            61 => Self::RawTailUnwind,
            62 => Self::ProcessExitContinue,
            63 => Self::ProcessExitWait,
            64 => Self::ProcessLoopRecPeek,
            65 => Self::ProcessLoopRecEnd,
            66 => Self::ProcessSend,
            67 => Self::ProcessRemoveMessage,
            68 => Self::ProcessWaitDrain,
            raw => return Err(UnknownHelperOrdinal { raw }),
        };
        Ok(helper)
    }
}

/// A helper ordinal not assigned by the current catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownHelperOrdinal {
    raw: u32,
}

impl UnknownHelperOrdinal {
    /// Return the unrecognized integer representation.
    pub const fn get(self) -> u32 {
        self.raw
    }
}

impl fmt::Display for UnknownHelperOrdinal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "native helper ordinal {} is not cataloged", self.raw)
    }
}

impl std::error::Error for UnknownHelperOrdinal {}

/// One dense runtime-vtable entry.
///
/// `address` is process-local runtime state. It is never serialized into an
/// artifact or artifact key.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeHelperBinding {
    ordinal: HelperOrdinal,
    signature: HelperSignatureId,
    address: usize,
}

impl RuntimeHelperBinding {
    /// Byte offset of the callable address in the stable binding layout.
    pub const ADDRESS_OFFSET: usize = std::mem::offset_of!(Self, address);

    /// Bind the catalog operation to one live implementation address.
    pub const fn new(helper: NativeHelper, address: usize) -> Self {
        Self {
            ordinal: helper.ordinal(),
            signature: helper.signature(),
            address,
        }
    }

    /// Stable operation ordinal stored in this entry.
    pub const fn ordinal(self) -> HelperOrdinal {
        self.ordinal
    }

    /// Complete calling signature stored in this entry.
    pub const fn signature(self) -> HelperSignatureId {
        self.signature
    }

    /// Process-local implementation address.
    pub const fn address(self) -> usize {
        self.address
    }
}

/// Reject an incompatible dense helper table before generated code can use it.
///
/// # Errors
///
/// Returns [`HelperTableError`] when the catalog version is too old, the table
/// is shorter than the required entry count, an entry's ordinal or signature
/// is wrong, or a required entry has a null implementation address.
pub fn validate_runtime_helper_table(
    provided_version: AbiVersion,
    entries: &[RuntimeHelperBinding],
) -> Result<(), HelperTableError> {
    if !provided_version.supports(HELPER_CATALOG_VERSION) {
        return Err(HelperTableError::Version {
            required: HELPER_CATALOG_VERSION,
            actual: provided_version,
        });
    }
    if entries.len() < NativeHelper::COUNT {
        return Err(HelperTableError::TooShort {
            required: NativeHelper::COUNT,
            actual: entries.len(),
        });
    }
    for (index, expected) in NativeHelper::ALL.into_iter().enumerate() {
        let actual = entries[index];
        if actual.ordinal != expected.ordinal() {
            return Err(HelperTableError::Ordinal {
                index,
                required: expected.ordinal(),
                actual: actual.ordinal,
            });
        }
        if actual.signature != expected.signature() {
            return Err(HelperTableError::Signature {
                ordinal: expected.ordinal(),
                required: expected.signature(),
                actual: actual.signature,
            });
        }
        if actual.address == 0 {
            return Err(HelperTableError::NullAddress {
                ordinal: expected.ordinal(),
            });
        }
    }
    Ok(())
}

/// Why a runtime helper table cannot satisfy generated code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperTableError {
    /// The provider is older or belongs to a different major catalog.
    Version {
        /// Minimum catalog version requested by generated code.
        required: AbiVersion,
        /// Version supplied by the runtime.
        actual: AbiVersion,
    },
    /// The dense table omits at least one required ordinal.
    TooShort {
        /// Minimum entry count requested by generated code.
        required: usize,
        /// Entry count supplied by the runtime.
        actual: usize,
    },
    /// The operation stored at one dense index has the wrong ordinal.
    Ordinal {
        /// Dense table index being validated.
        index: usize,
        /// Operation ordinal required at this index.
        required: HelperOrdinal,
        /// Operation ordinal supplied at this index.
        actual: HelperOrdinal,
    },
    /// The operation's complete call signature does not match.
    Signature {
        /// Operation whose signature did not match.
        ordinal: HelperOrdinal,
        /// Complete signature requested by generated code.
        required: HelperSignatureId,
        /// Complete signature supplied by the runtime.
        actual: HelperSignatureId,
    },
    /// A required operation has no live implementation.
    NullAddress {
        /// Operation missing a callable address.
        ordinal: HelperOrdinal,
    },
}

impl fmt::Display for HelperTableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Version { required, actual } => write!(
                f,
                "helper catalog version {}.{} does not satisfy {}.{}",
                actual.major(),
                actual.minor(),
                required.major(),
                required.minor()
            ),
            Self::TooShort { required, actual } => write!(
                f,
                "helper table has {actual} entries but {required} are required"
            ),
            Self::Ordinal {
                index,
                required,
                actual,
            } => write!(
                f,
                "helper table index {index} contains ordinal {} instead of {}",
                actual.get(),
                required.get()
            ),
            Self::Signature {
                ordinal,
                required,
                actual,
            } => write!(
                f,
                "helper ordinal {} has signature {} instead of {}",
                ordinal.get(),
                actual.get(),
                required.get()
            ),
            Self::NullAddress { ordinal } => {
                write!(f, "helper ordinal {} has a null address", ordinal.get())
            }
        }
    }
}

impl std::error::Error for HelperTableError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_abi_fingerprint_is_stable_and_catalog_complete() {
        assert_eq!(helper_abi_fingerprint(), helper_abi_fingerprint());

        let mut hasher = Sha256::new();
        hasher.update(b"DREAM_NATIVE_HELPER_ABI_V1");
        hasher.update(HELPER_CATALOG_VERSION.major().to_le_bytes());
        hasher.update(HELPER_CATALOG_VERSION.minor().to_le_bytes());
        hasher.update((NativeHelper::ALL.len() as u32).to_le_bytes());
        for (expected, helper) in NativeHelper::ALL.into_iter().enumerate() {
            assert_eq!(helper.ordinal().get() as usize, expected);
            hasher.update(helper.ordinal().get().to_le_bytes());
            hasher.update(helper.signature().get().to_le_bytes());
        }
        assert_eq!(
            helper_abi_fingerprint(),
            Fingerprint::new(hasher.finalize().into())
        );
    }

    fn valid_table() -> Vec<RuntimeHelperBinding> {
        NativeHelper::ALL
            .into_iter()
            .enumerate()
            .map(|(index, helper)| RuntimeHelperBinding::new(helper, index + 1))
            .collect()
    }

    #[test]
    fn catalog_ordinals_and_audit_order_are_pinned() {
        assert_eq!(NativeHelper::COUNT, 69);
        for (raw, helper) in NativeHelper::ALL.into_iter().enumerate() {
            assert_eq!(helper.ordinal().get(), raw as u32);
            assert_eq!(NativeHelper::try_from(helper.ordinal()), Ok(helper));
            assert_eq!(helper.signature(), FRAME_CODE_3_U64_TO_U64);
        }
        assert_eq!(
            NativeHelper::try_from(HelperOrdinal::new(69)),
            Err(UnknownHelperOrdinal { raw: 69 })
        );
    }

    #[test]
    fn runtime_binding_layout_is_pinned() {
        assert_eq!(core::mem::size_of::<RuntimeHelperBinding>(), 16);
        assert_eq!(core::mem::align_of::<RuntimeHelperBinding>(), 8);
        assert_eq!(core::mem::offset_of!(RuntimeHelperBinding, ordinal), 0);
        assert_eq!(core::mem::offset_of!(RuntimeHelperBinding, signature), 4);
        assert_eq!(core::mem::offset_of!(RuntimeHelperBinding, address), 8);
    }

    #[test]
    fn table_validation_accepts_current_and_append_only_newer_providers() {
        let mut table = valid_table();
        assert_eq!(
            validate_runtime_helper_table(HELPER_CATALOG_VERSION, &table),
            Ok(())
        );
        table.push(RuntimeHelperBinding::new(NativeHelper::MoveXX, usize::MAX));
        assert_eq!(
            validate_runtime_helper_table(AbiVersion::new(1, 1), &table),
            Ok(())
        );
    }

    #[test]
    fn table_validation_rejects_every_binding_axis() {
        let table = valid_table();
        assert!(matches!(
            validate_runtime_helper_table(AbiVersion::new(0, 9), &table),
            Err(HelperTableError::Version { .. })
        ));
        assert!(matches!(
            validate_runtime_helper_table(AbiVersion::new(2, 0), &table),
            Err(HelperTableError::Version { .. })
        ));
        assert!(matches!(
            validate_runtime_helper_table(HELPER_CATALOG_VERSION, &table[..68]),
            Err(HelperTableError::TooShort { .. })
        ));

        let mut wrong_ordinal = table.clone();
        wrong_ordinal[1].ordinal = NativeHelper::MoveXX.ordinal();
        assert!(matches!(
            validate_runtime_helper_table(HELPER_CATALOG_VERSION, &wrong_ordinal),
            Err(HelperTableError::Ordinal { index: 1, .. })
        ));

        let mut wrong_signature = table.clone();
        wrong_signature[2].signature = HelperSignatureId::new(99);
        assert!(matches!(
            validate_runtime_helper_table(HELPER_CATALOG_VERSION, &wrong_signature),
            Err(HelperTableError::Signature { ordinal, .. })
                if ordinal == NativeHelper::MoveXY.ordinal()
        ));

        let mut null = table;
        null[3].address = 0;
        assert!(matches!(
            validate_runtime_helper_table(HELPER_CATALOG_VERSION, &null),
            Err(HelperTableError::NullAddress { ordinal })
                if ordinal == NativeHelper::MoveYX.ordinal()
        ));
    }
}
