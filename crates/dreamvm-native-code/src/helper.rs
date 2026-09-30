//! Stable helper ordinals and signatures for native object inspection.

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
pub enum NativeHelper {
    /// Copy one X register to another.
    MoveXX = 0,
    /// Copy a literal term into an X register.
    MoveLiteralX = 1,
    /// Copy an X register into a Y (stack) slot.
    MoveXY = 2,
    /// Copy a Y (stack) slot into an X register.
    MoveYX = 3,
    /// Copy a literal term into a Y (stack) slot.
    MoveLiteralY = 4,
    /// Reserve `n` Y-register slots. Reports failure when the frame has
    /// insufficient pre-allocated capacity.
    Allocate = 5,
    /// Release the top `n` Y-register slots.
    Deallocate = 6,
    /// Check one BEAM heap reservation against the process arena, reporting
    /// whether the region must leave native code so the scheduler can
    /// collect and resize.
    HeapNeed = 7,
    /// `erlang:++/2` as a static external call over two X registers.
    AppendCallExt = 8,
    /// `X ++ []` where the accumulator register is provably not overwritten
    /// inside the append window, using a per-frame validation cache.
    AppendNilRhsCachedX = 9,
    /// `X ++ []` with a known-nil right-hand side, leaving the source register
    /// unchanged.
    AppendNilRhsX = 10,
    /// Dispatch a two-argument BIF.
    Bif2 = 11,
    /// Dispatch a one-argument BIF.
    Bif1 = 12,
    /// `bs_start_match3` / `bs_start_match4`: build or resume a binary match
    /// context.
    BsStartMatch = 13,
    /// `bs_match`: run a pinned command list against a match context,
    /// advancing it in place or through a clone.
    BsMatch = 14,
    /// `bs_get_binary2`: extract a register-sized or all-remaining sub-binary.
    BsGetBinary2 = 15,
    /// `=:=` between two terms.
    IsEqExact = 16,
    /// `>=` between two terms, using arithmetic comparison, so `1 >= 1.0`
    /// holds.
    IsGe = 17,
    /// `<` between two terms, using arithmetic comparison, so `1 < 1.0` does
    /// not hold.
    IsLt = 18,
    /// `is_integer`, covering both fixnums and bignums.
    IsInteger = 19,
    /// `is_atom`.
    IsAtom = 20,
    /// `is_pid`.
    IsPid = 21,
    /// `is_nil`: the empty list.
    IsNil = 22,
    /// `is_list`: nil or a cons.
    IsList = 23,
    /// `is_nonempty_list`: a cons.
    IsNonemptyList = 24,
    /// `is_tuple`.
    IsTuple = 25,
    /// `is_map`, covering both the small-map and HAMT representations.
    IsMap = 26,
    /// `is_float`.
    IsFloat = 27,
    /// `is_number`: integer, bignum, or float.
    IsNumber = 28,
    /// `is_binary`: byte-aligned only, so a sub-byte bitstring fails.
    IsBinary = 29,
    /// `is_reference`, which a NIF resource also satisfies.
    IsReference = 30,
    /// `is_port`.
    IsPort = 31,
    /// `is_function`, arity-agnostic.
    IsFunction = 32,
    /// `is_function/2`: a fun of exactly the given arity.
    IsFunction2 = 33,
    /// `is_boolean`: the atom `true` or `false`.
    IsBoolean = 34,
    /// `is_bitstring`: the superset of `is_binary` that admits a sub-byte
    /// bitstring.
    IsBitstring = 35,
    /// `test_arity`: a tuple of exactly the given size.
    TestArity = 36,
    /// `is_tagged_tuple`: a tuple of exactly the given size whose first
    /// element is the given atom.
    IsTaggedTuple = 37,
    /// Multi-way branch on a tuple's arity, yielding the target label.
    SelectTupleArity = 38,
    /// Multi-way branch on a term's value, yielding the target label.
    SelectVal = 39,
    /// Read one element out of a tuple.
    GetTupleElement = 40,
    /// Read a cons cell's head.
    GetHd = 41,
    /// Read a cons cell's tail.
    GetTl = 42,
    /// Read a cons cell's head and tail together.
    GetList = 43,
    /// All-or-nothing multi-key map read: every key must be present.
    GetMapElements = 44,
    /// Test that a map contains every named key, without reading the values.
    HasMapFields = 45,
    /// Test that a term is a native record of any type.
    IsAnyNativeRecord = 46,
    /// Test that a term is a native record with the given defining module and
    /// name.
    IsNativeRecord = 47,
    /// All-or-nothing multi-field native-record read: every field must be
    /// present.
    GetRecordElements = 48,
    /// Test that a native record is accessible in the given scope.
    IsRecordAccessible = 49,
    /// Read one field out of a native record whose identity matches.
    GetRecordField = 50,
    /// Allocate `[head | tail]`.
    PutList = 51,
    /// Build a new map from an existing one with each key inserted or
    /// updated.
    PutMapAssoc = 52,
    /// Build a new map from an existing one where every key must already be
    /// present.
    PutMapExact = 53,
    /// Construct a native record. The only allocating native-record
    /// operation.
    PutRecord = 54,
    /// Allocate a tuple from the given elements.
    PutTuple = 55,
    /// Store a boolean comparison result into an X register, drop-safe.
    StoreBool = 56,
    /// Store an integer arithmetic result into an X register, drop-safe.
    StoreInt = 57,
    /// The fused body of the compiler-generated comprehension helper
    /// `[X || X <- List, X rem P =/= 0]`.
    FilterRemNeZero = 58,
    /// Move the current activation's live Y frame onto the unwind buffer.
    SpillFrame = 59,
    /// Materialize the unwind frame for a typed-recursion exit.
    TypedCurrentSpill = 60,
    /// Materialize the unwind frame for a raw arity-1 or arity-2 tail cycle,
    /// whose Y frame is empty.
    RawTailUnwind = 61,
    /// Spill the current activation and resume in the interpreter.
    ProcessExitContinue = 62,
    /// Spill the current activation and park on receive.
    ProcessExitWait = 63,
    /// `loop_rec`: peek at the next mailbox message.
    ProcessLoopRecPeek = 64,
    /// `loop_rec_end`: finish an unsuccessful mailbox scan.
    ProcessLoopRecEnd = 65,
    /// `send` to a local pid.
    ProcessSend = 66,
    /// `remove_message`: consume the matched mailbox slot.
    ProcessRemoveMessage = 67,
    /// The signal-drain prelude a `wait` performs before parking.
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






}
