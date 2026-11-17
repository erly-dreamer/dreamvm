//! Compact runtime fetch and immutable function-head coordinates.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

use dreamvm_ir::{DreamModule, Instruction, ModuleAtomIndex, ModuleValue, Operand, Register};
use dreamvm_native_code::NativeExecutionProduct;

use crate::activated_module::ActivatedExecutionModuleBuildRejection;

/// One compact operation supported by the pinned interpreter.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PackedOpcode {
    /// Execute the original instruction through its canonical owner.
    ColdIr = 0,
    /// An explicit source label, retaining exact resume coordinates.
    Label = 1,
    /// An explicit source line, retaining exact coverage coordinates.
    Line = 2,
    /// Copy between X registers.
    MoveXX = 3,
    /// Copy from an X register to a Y register.
    MoveXY = 4,
    /// Copy from a Y register to an X register.
    MoveYX = 5,
    /// Copy between Y registers.
    MoveYY = 6,
    /// Project a resident cons into head and tail registers.
    GetList = 7,
    /// Project a resident cons head.
    GetHd = 8,
    /// Project a resident cons tail.
    GetTl = 9,
    /// Project one resident tuple child.
    GetTupleElement = 10,
    /// Test the qualified integer class.
    IsInteger = 11,
    /// Test canonical nil.
    IsNil = 12,
    /// Test the qualified atom class.
    IsAtom = 13,
    /// Test the qualified tuple class.
    IsTuple = 14,
    /// Test the qualified cons class.
    IsNonemptyList = 15,
    /// Test nil or a qualified cons.
    IsList = 16,
    /// Test the qualified map class.
    IsMap = 17,
    /// Test a qualified byte-aligned binary.
    IsBinary = 18,
    /// Jump to a pre-resolved canonical coordinate.
    Jump = 19,
    /// Retire a frame under precompiled source-atomic provenance.
    Deallocate = 20,
    /// A bounded binary scalar or inline BIF2 candidate for an ordinary BIF opcode.
    Arithmetic2 = 21,
    /// A bounded binary scalar or inline BIF2 candidate with its original live-root hint.
    GcArithmetic2 = 22,
    /// Publish a VM-qualified immediate into an X register.
    MoveImmX = 23,
    /// Publish a VM-qualified immediate into a Y register.
    MoveImmY = 24,
    /// Compare two resident registers for exact equality.
    IsEqExact = 25,
    /// Compare two resident registers for exact inequality.
    IsNeExact = 26,
    /// Compare a resident register with one qualified module constant.
    IsEqExactImm = 27,
    /// Compare a resident register with a module constant for inequality.
    IsNeExactImm = 28,
    /// Enter an unintercepted local callee with an ordinary return frame.
    Call = 29,
    /// Enter an unintercepted local tail callee.
    CallOnly = 30,
    /// Restore an ordinary return continuation.
    Return = 31,
    /// Open a fitting Y frame under the original capacity predicate.
    Allocate = 32,
    /// Check heap and Y capacity before opening a fitting frame.
    AllocateHeap = 33,
    /// Check a fitting heap reservation without changing pending requests.
    TestHeap = 34,
    /// Select a prequalified immediate through a sorted flat case table.
    SelectVal = 35,
    /// Select a qualified tuple arity through a sorted flat case table.
    SelectTupleArity = 36,
    /// Test the qualified tuple arity.
    TestArity = 37,
    /// Retire the authored dead Y slots.
    Trim = 38,
    /// Clear authored allocated Y slots from a flat side slice.
    InitYregs = 39,
    /// Test an immediate Boolean under ordinary lexical read admission.
    IsBoolean = 40,
    /// Build a fitting cons from register, immediate, or public literal operands.
    PutList = 41,
    /// Build a fitting tuple from a flat compiled operand slice.
    PutTuple = 42,
    /// Test a tuple tag against a pre-minted atom word.
    IsTaggedTuple = 43,
    /// Swap two already allocated registers.
    Swap = 44,
    /// Attempt the original fitting map writer using its IR operand payload.
    PutMap = 45,
    /// Publish a bound public compound literal root into an X register.
    MoveLitX = 46,
    /// Publish a bound public compound literal root into a Y register.
    MoveLitY = 47,
    /// Execute a 0-arity BIF (`erlang:self/0`) in scope.
    Bif0 = 48,
    /// Execute a selected 1-arity BIF (`Bif1` / `GcBif1`) in scope.
    Bif1 = 49,
    /// Execute a selected 2-arity BIF (`Bif2` / `GcBif2`) with side-table operands/fail.
    Bif2 = 50,
    /// Relational or structural comparison branch backed by side-table operands.
    CompareBranch = 51,
    /// Compare two resident registers with BEAM `<`.
    IsLt = 52,
    /// Compare two resident registers with BEAM `>=`.
    IsGe = 53,
    /// Compare a resident register and an immediate constant with BEAM `<`.
    IsLtImm = 54,
    /// Compare a resident register and an immediate constant with BEAM `>=`.
    IsGeImm = 55,
    /// Copy-update selected fields of a tuple (`UpdateRecord`) directly into Young.
    UpdateRecord = 56,
    /// Lookup or test immediate keys in a resident or literal `FlatMap`.
    MapLookup = 57,
    /// Direct non-tail external call (`CallExt`) through an `ActivatedImport` slot.
    CallExt = 58,
    /// Direct tail external call (`CallExtOnly`) through an `ActivatedImport` slot.
    CallExtOnly = 59,
    /// Allocate a local closure (`MakeFun3`) directly in scope when capacity fits.
    MakeFun3 = 60,
    /// Invoke a same-module local closure (`CallFun*`) in scope when plain.
    CallFun = 61,
    /// Execute a fitting local `Send` (`!`) instruction in scope.
    Send = 62,
    /// Execute a fused `LoopRec` step in scope.
    LoopRec = 63,
    /// Advance `LoopRecEnd` cursor and branch to the receive loop header.
    LoopRecEnd = 64,
    /// Execute an idle-trace `RemoveMessage` in scope.
    RemoveMessage = 65,
    /// Source-atomic deallocation followed by a local tail call.
    CallLast = 66,
    /// Source-atomic deallocation followed by an external tail call.
    CallExtLast = 67,
}

/// One process-independent source for a compact operand.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackedValueSource {
    /// Read one current X register.
    X(u16),
    /// Read one current Y register.
    Y(u16),
    /// Read the generation's qualified immediate pool.
    Immediate(u16),
    /// Read a borrowable public root in the generation's `ResidentLiteralArea`.
    Literal(u16),
}

/// Relational or equality predicate for [`PackedOpcode::CompareBranch`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackedCompareOp {
    /// BEAM `=:=`.
    EqExact,
    /// BEAM `=/=`.
    NeExact,
    /// BEAM `==`.
    Eq,
    /// BEAM `/=`.
    Ne,
    /// BEAM `<`.
    Lt,
    /// BEAM `>=`.
    Ge,
}

/// Side-table payload for [`PackedOpcode::Bif0`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PackedBif0 {
    /// Lowered `ProcessBifTable` slot, or `u32::MAX` if unset.
    pub process_bif_hint: u32,
    /// Whether `(module, function)` spells `erlang:self/0`.
    pub is_erlang_self: bool,
    /// Destination register.
    pub dst: Register,
}

/// Side-table payload for [`PackedOpcode::Bif1`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PackedBif1 {
    /// Lowered BIF handle.
    pub bif: dreamvm_term::BifRef,
    /// Source operand.
    pub src: PackedValueSource,
    /// Destination register.
    pub dst: Register,
    /// Failure branch IP, or `u32::MAX` when `fail == Label::NO_FAIL`.
    pub fail: u32,
    /// Live X-register count for `GcBif1`.
    pub live: u32,
    /// Whether the source instruction was `GcBif1`.
    pub gc_aware: bool,
}

/// Side-table payload for [`PackedOpcode::Bif2`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PackedBif2 {
    /// Lowered BIF handle.
    pub bif: dreamvm_term::BifRef,
    /// Left operand.
    pub left: PackedValueSource,
    /// Right operand.
    pub right: PackedValueSource,
    /// Destination register.
    pub dst: Register,
    /// Failure branch IP, or `u32::MAX` when `fail == Label::NO_FAIL`.
    pub fail: u32,
    /// Live X-register count for `GcBif2`.
    pub live: u32,
    /// Whether the source instruction was `GcBif2`.
    pub gc_aware: bool,
}

/// Side-table payload for [`PackedOpcode::CompareBranch`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PackedCompareBranch {
    /// Comparison operator.
    pub op: PackedCompareOp,
    /// Left operand.
    pub left: PackedValueSource,
    /// Right operand.
    pub right: PackedValueSource,
    /// Failure target IP.
    pub fail: u32,
}

/// Side-table payload for [`PackedOpcode::UpdateRecord`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PackedRecordUpdate {
    /// Expected source and destination tuple arity.
    pub size: u32,
    /// Source tuple operand.
    pub src: PackedValueSource,
    /// Destination register.
    pub dst: Register,
    updates_start: u32,
    updates_len: u16,
}

/// Side-table payload for [`PackedOpcode::MapLookup`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PackedMapLookup {
    /// Source map operand.
    pub src: PackedValueSource,
    /// Failure target IP, or `u32::MAX` when `fail == Label::NO_FAIL`.
    pub fail: u32,
    keys_start: u32,
    dsts_start: u32,
    len: u8,
    uses_sources: bool,
}

/// Key slice representation for [`PackedMapLookupView`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum PackedMapLookupKeys<'a> {
    /// Pre-minted immediate keys (fastest path for `FlatMap`).
    Immediates(&'a [dreamvm_term::ExecutionWord]),
    /// General register, immediate, or literal key operands.
    Sources(&'a [PackedValueSource]),
}

/// Borrowed view of a compiled [`PackedOpcode::MapLookup`] operation.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PackedMapLookupView<'a> {
    /// Lookup descriptor.
    pub desc: PackedMapLookup,
    /// Lookup keys.
    pub keys: PackedMapLookupKeys<'a>,
    /// Destination registers (`None` for `HasMapFields`).
    pub dsts: Option<&'a [Register]>,
}

/// Side-table payload for [`PackedOpcode::MakeFun3`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PackedMakeFun3 {
    /// Defining module atom locus.
    pub module: ModuleAtomIndex,
    /// Generated closure function atom locus.
    pub function: ModuleAtomIndex,
    /// User-visible closure arity.
    pub arity: u32,
    /// Resolved target entry IP in this module.
    pub entry_ip: u32,
    /// Original `fun_label`.
    pub fun_label: u32,
    /// FunT `index`.
    pub index: u32,
    /// FunT `old_index`.
    pub old_index: i32,
    /// Compiler `old_uniq`.
    pub old_uniq: u32,
    /// Destination register.
    pub dst: Register,
    env_start: u32,
    env_len: u16,
}

/// An eight-byte runtime instruction. Construction stays in the compiler.
#[doc(hidden)]
#[derive(Clone, Copy)]
#[repr(transparent)]
#[cfg(not(feature = "typed-packed-opcode"))]
pub struct PackedInsn(u64);

/// An eight-byte runtime instruction with its compiler-proven opcode.
#[doc(hidden)]
#[derive(Clone, Copy)]
#[repr(C, align(8))]
#[cfg(feature = "typed-packed-opcode")]
pub struct PackedInsn {
    opcode: PackedOpcode,
    payload: [u8; 7],
}

const _: () = {
    assert!(core::mem::size_of::<PackedInsn>() == 8);
    assert!(core::mem::align_of::<PackedInsn>() == 8);
};

impl PackedOpcode {
    /// Recover the compact opcode from its low byte, mapping any unknown byte
    /// to [`Self::ColdIr`].
    #[must_use]
    #[inline(always)]
    pub const fn from_byte(byte: u8) -> Self {
        match byte {
            0 => Self::ColdIr,
            1 => Self::Label,
            2 => Self::Line,
            3 => Self::MoveXX,
            4 => Self::MoveXY,
            5 => Self::MoveYX,
            6 => Self::MoveYY,
            7 => Self::GetList,
            8 => Self::GetHd,
            9 => Self::GetTl,
            10 => Self::GetTupleElement,
            11 => Self::IsInteger,
            12 => Self::IsNil,
            13 => Self::IsAtom,
            14 => Self::IsTuple,
            15 => Self::IsNonemptyList,
            16 => Self::IsList,
            17 => Self::IsMap,
            18 => Self::IsBinary,
            19 => Self::Jump,
            20 => Self::Deallocate,
            21 => Self::Arithmetic2,
            22 => Self::GcArithmetic2,
            23 => Self::MoveImmX,
            24 => Self::MoveImmY,
            25 => Self::IsEqExact,
            26 => Self::IsNeExact,
            27 => Self::IsEqExactImm,
            28 => Self::IsNeExactImm,
            29 => Self::Call,
            30 => Self::CallOnly,
            31 => Self::Return,
            32 => Self::Allocate,
            33 => Self::AllocateHeap,
            34 => Self::TestHeap,
            35 => Self::SelectVal,
            36 => Self::SelectTupleArity,
            37 => Self::TestArity,
            38 => Self::Trim,
            39 => Self::InitYregs,
            40 => Self::IsBoolean,
            41 => Self::PutList,
            42 => Self::PutTuple,
            43 => Self::IsTaggedTuple,
            44 => Self::Swap,
            45 => Self::PutMap,
            46 => Self::MoveLitX,
            47 => Self::MoveLitY,
            48 => Self::Bif0,
            49 => Self::Bif1,
            50 => Self::Bif2,
            51 => Self::CompareBranch,
            52 => Self::IsLt,
            53 => Self::IsGe,
            54 => Self::IsLtImm,
            55 => Self::IsGeImm,
            56 => Self::UpdateRecord,
            57 => Self::MapLookup,
            58 => Self::CallExt,
            59 => Self::CallExtOnly,
            60 => Self::MakeFun3,
            61 => Self::CallFun,
            62 => Self::Send,
            63 => Self::LoopRec,
            64 => Self::LoopRecEnd,
            65 => Self::RemoveMessage,
            66 => Self::CallLast,
            67 => Self::CallExtLast,
            _ => Self::ColdIr,
        }
    }
}

const _: () = {
    let mut b = 1_u8;
    while b <= PackedOpcode::CallExtLast as u8 {
        assert!(PackedOpcode::from_byte(b) as u8 == b);
        b += 1;
    }
    assert!(PackedOpcode::RemoveMessage as u8 == 65);
};

impl PackedInsn {
    #[inline(always)]
    const fn from_parts(opcode: PackedOpcode, high_bits: u64) -> Self {
        #[cfg(not(feature = "typed-packed-opcode"))]
        {
            Self((high_bits & !0xff_u64) | (opcode as u64))
        }
        #[cfg(feature = "typed-packed-opcode")]
        {
            let bytes = high_bits.to_le_bytes();
            Self {
                opcode,
                payload: [
                    bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ],
            }
        }
    }

    #[inline(always)]
    const fn cold() -> Self {
        Self::from_parts(PackedOpcode::ColdIr, 0)
    }

    #[inline(always)]
    const fn bits(self) -> u64 {
        #[cfg(not(feature = "typed-packed-opcode"))]
        {
            self.0
        }
        #[cfg(feature = "typed-packed-opcode")]
        {
            let [a, b, c, d, e, f, g] = self.payload;
            u64::from_le_bytes([self.opcode as u8, a, b, c, d, e, f, g])
        }
    }

    #[inline(always)]
    const fn or_high_bits(self, high_bits: u64) -> Self {
        Self::from_parts(self.opcode(), self.bits() | (high_bits & !0xff_u64))
    }

    fn registers(opcode: PackedOpcode, source: u16, destination: u16) -> Self {
        Self::from_parts(
            opcode,
            (u64::from(source) << 16) | (u64::from(destination) << 32),
        )
    }

    fn fields(opcode: PackedOpcode, fields: [u16; 3], flags: u8) -> Self {
        Self::from_parts(
            opcode,
            (u64::from(flags) << 8)
                | (u64::from(fields[0]) << 16)
                | (u64::from(fields[1]) << 32)
                | (u64::from(fields[2]) << 48),
        )
    }

    fn register_fields(opcode: PackedOpcode, registers: [Register; 3]) -> Self {
        let mut fields = [0; 3];
        let mut flags = 0;
        for (index, register) in registers.into_iter().enumerate() {
            let (value, is_y) = match register {
                Register::X(value) => (value, false),
                Register::Y(value) => (value, true),
            };
            fields[index] = value;
            flags |= u8::from(is_y) << index;
        }
        Self::fields(opcode, fields, flags)
    }

    fn branch(opcode: PackedOpcode, source: Register, target: u32) -> Self {
        Self::register_fields(opcode, [source, Register::X(0), Register::X(0)])
            .or_high_bits(u64::from(target) << 32)
    }

    #[allow(clippy::too_many_arguments)]
    fn arithmetic(
        opcode: PackedOpcode,
        bif: dreamvm_term::BifRef,
        operands: [&Operand; 2],
        destination: Register,
        live: u32,
        module: &DreamModule,
        atoms: &[dreamvm_term::AtomIndex],
        literals: &dreamvm_term::ActivatedModuleLiteralCohort,
        immediates: &mut Vec<dreamvm_term::ExecutionWord>,
        immediate_indices: &mut HashMap<u64, u16>,
    ) -> Result<Option<Self>, ActivatedExecutionModuleBuildRejection> {
        let Ok(bif) = u16::try_from(bif.index()) else {
            return Ok(None);
        };
        let Ok(live) = u8::try_from(live) else {
            return Ok(None);
        };
        let mut flags = 0_u8;
        let mut values = [0_u8; 2];
        for (index, operand) in operands.into_iter().enumerate() {
            values[index] = match operand {
                Operand::Register(Register::X(value)) => match u8::try_from(*value) {
                    Ok(v) => v,
                    Err(_) => return Ok(None),
                },
                Operand::Register(Register::Y(value)) => {
                    flags |= 1 << index;
                    match u8::try_from(*value) {
                        Ok(v) => v,
                        Err(_) => return Ok(None),
                    }
                }
                Operand::Literal(value) => match value.as_ref() {
                    ModuleValue::Small(small) if i8::try_from(*small).is_ok() => {
                        flags |= 8 << index;
                        (*small as i8) as u8
                    }
                    other => {
                        let Some(word) = immediate_value(module, atoms, literals, other) else {
                            return Ok(None);
                        };
                        let Some(imm_idx) = intern_immediate(immediates, immediate_indices, word)?
                        else {
                            return Ok(None);
                        };
                        let Ok(imm_u8) = u8::try_from(imm_idx) else {
                            return Ok(None);
                        };
                        flags |= 32 << index;
                        imm_u8
                    }
                },
            };
        }
        let destination = match destination {
            Register::X(value) => match u8::try_from(value) {
                Ok(v) => v,
                Err(_) => return Ok(None),
            },
            Register::Y(value) => {
                flags |= 4;
                match u8::try_from(value) {
                    Ok(v) => v,
                    Err(_) => return Ok(None),
                }
            }
        };
        Ok(Some(Self::from_parts(
            opcode,
            (u64::from(flags) << 8)
                | (u64::from(values[0]) << 16)
                | (u64::from(values[1]) << 24)
                | (u64::from(destination) << 32)
                | (u64::from(bif) << 40)
                | (u64::from(live) << 56),
        )))
    }

    /// Decode the operation without accessing the portable instruction enum.
    #[must_use]
    #[inline(always)]
    pub const fn opcode(self) -> PackedOpcode {
        #[cfg(not(feature = "typed-packed-opcode"))]
        {
            PackedOpcode::from_byte(self.0 as u8)
        }
        #[cfg(feature = "typed-packed-opcode")]
        {
            self.opcode
        }
    }

    /// Source register index for a register move.
    #[must_use]
    #[inline(always)]
    pub fn source(self) -> usize {
        usize::from((self.bits() >> 16) as u16)
    }

    /// Destination register index for a register move.
    #[must_use]
    #[inline(always)]
    pub fn destination(self) -> usize {
        usize::from((self.bits() >> 32) as u16)
    }

    /// Third narrow operand, used for a register or tuple element index.
    #[must_use]
    #[inline(always)]
    pub fn third(self) -> usize {
        (self.bits() >> 48) as usize
    }

    /// Pre-resolved branch target in canonical coordinates.
    #[must_use]
    #[inline(always)]
    pub fn target(self) -> usize {
        (self.bits() >> 32) as usize
    }

    /// Raw flags byte (`bits 8..16`).
    #[must_use]
    #[inline(always)]
    pub fn flags(self) -> u8 {
        (self.bits() >> 8) as u8
    }

    /// Whether the immediate constant is the left operand in `IsLtImm` / `IsGeImm`.
    #[must_use]
    #[inline(always)]
    pub fn imm_is_left(self) -> bool {
        self.bits() & (2 << 8) != 0
    }

    /// First register, qualified by its compiled X/Y flag.
    #[must_use]
    #[inline(always)]
    pub fn first_register(self) -> Register {
        if self.bits() & (1 << 8) == 0 {
            Register::X(self.source() as u16)
        } else {
            Register::Y(self.source() as u16)
        }
    }

    /// Second register, qualified by its compiled X/Y flag.
    #[must_use]
    #[inline(always)]
    pub fn second_register(self) -> Register {
        if self.bits() & (2 << 8) == 0 {
            Register::X(self.destination() as u16)
        } else {
            Register::Y(self.destination() as u16)
        }
    }

    /// Third register, qualified by its compiled X/Y flag.
    #[must_use]
    #[inline(always)]
    pub fn third_register(self) -> Register {
        if self.bits() & (4 << 8) == 0 {
            Register::X(self.third() as u16)
        } else {
            Register::Y(self.third() as u16)
        }
    }

    /// Decode one of a cons instruction's compiled value sources.
    #[must_use]
    #[inline(always)]
    pub fn cons_source(self, right: bool) -> Option<PackedValueSource> {
        let index = if right {
            self.destination()
        } else {
            self.source()
        } as u16;
        match (self.bits() >> (8 + 2 * u32::from(right))) & 3 {
            0 => Some(PackedValueSource::X(index)),
            1 => Some(PackedValueSource::Y(index)),
            2 => Some(PackedValueSource::Immediate(index)),
            3 => Some(PackedValueSource::Literal(index)),
            _ => None,
        }
    }

    /// Destination register of a cons construction.
    #[must_use]
    #[inline(always)]
    pub fn cons_destination(self) -> Register {
        if self.bits() & (16 << 8) == 0 {
            Register::X(self.third() as u16)
        } else {
            Register::Y(self.third() as u16)
        }
    }

    /// Source-atomic provenance compiled for a deallocation.
    #[must_use]
    #[inline(always)]
    pub fn source_atomic(self) -> bool {
        self.bits() & (1 << 8) != 0
    }

    /// An encoded small scalar literal; otherwise check [`Self::arithmetic_immediate`].
    #[must_use]
    #[inline(always)]
    pub fn arithmetic_literal(self, right: bool) -> Option<i64> {
        let index = u32::from(right);
        (self.bits() & (8_u64 << (8 + index)) != 0)
            .then_some(((self.bits() >> (16 + index * 8)) as u8 as i8) as i64)
    }

    /// An encoded immediate-pool index (`0..256`) for `Arithmetic2` / `GcArithmetic2`.
    #[must_use]
    #[inline(always)]
    pub fn arithmetic_immediate(self, right: bool) -> Option<usize> {
        let index = u32::from(right);
        (self.bits() & (32_u64 << (8 + index)) != 0)
            .then_some(usize::from((self.bits() >> (16 + index * 8)) as u8))
    }

    /// The register source when the scalar operand is neither `i8` nor immediate-pool.
    #[must_use]
    #[inline(always)]
    pub fn arithmetic_register(self, right: bool) -> Register {
        let index = u32::from(right);
        let value = u16::from((self.bits() >> (16 + index * 8)) as u8);
        if self.bits() & (1_u64 << (8 + index)) == 0 {
            Register::X(value)
        } else {
            Register::Y(value)
        }
    }

    /// Original immutable provider handle for a scalar candidate.
    #[must_use]
    #[inline(always)]
    pub fn arithmetic_bif(self) -> dreamvm_term::BifRef {
        dreamvm_term::BifRef::new(u32::from((self.bits() >> 40) as u16))
    }

    /// Original destination for a scalar candidate.
    #[must_use]
    #[inline(always)]
    pub fn arithmetic_destination(self) -> Register {
        let value = u16::from((self.bits() >> 32) as u8);
        if self.bits() & (4 << 8) == 0 {
            Register::X(value)
        } else {
            Register::Y(value)
        }
    }

    /// Original live X prefix for a GC-safe scalar candidate.
    #[must_use]
    #[inline(always)]
    pub fn arithmetic_live(self) -> u32 {
        (self.bits() >> 56) as u32
    }

    /// Decode a `CallFun` instruction into `(arity, fun_reg, Option<dealloc>)`.
    #[must_use]
    #[inline(always)]
    pub fn call_fun_operands(self) -> (u32, Register, Option<u16>) {
        let arity = u32::from(self.source() as u16);
        let reg_idx = self.destination() as u16;
        let fun_reg = if self.bits() & (1 << 8) == 0 {
            Register::X(reg_idx)
        } else {
            Register::Y(reg_idx)
        };
        let dealloc = (self.bits() & (2 << 8) != 0).then_some(self.third() as u16);
        (arity, fun_reg, dealloc)
    }

    #[inline(always)]
    fn function_index(self) -> Option<usize> {
        let index = (self.bits() >> 16) as u32;
        (self.opcode() == PackedOpcode::Label && index != u32::MAX).then_some(index as usize)
    }
}

/// Generation-local runtime stream and per-function nomination refusals.
///
/// Each word initially keeps its original IR coordinate, including markers.
/// Unsupported operations and all service boundaries retain the original IR.
/// Refusal bits describe only a built-in product's settled source rejection;
/// they are not readiness, execution permission or a generic interpreter mode.
#[doc(hidden)]
pub struct ActivatedBytecode {
    instructions: Box<[PackedInsn]>,
    call_lasts: Box<[(u16, u16, u32)]>,
    nomination_refusals: Box<[AtomicU8]>,
    immediates: Box<[dreamvm_term::ExecutionWord]>,
    literal_roots: Box<[dreamvm_term::PublicLiteralAreaRoot]>,
    select_ranges: Box<[SelectRange]>,
    select_cases: Box<[(u64, u32)]>,
    init_y_regs: Box<[u16]>,
    tuple_ranges: Box<[OperandRange]>,
    tuple_operands: Box<[PackedValueSource]>,
    tagged_tuples: Box<[(u32, dreamvm_term::ExecutionWord, u32)]>,
    bif0_ops: Box<[PackedBif0]>,
    bif1_ops: Box<[PackedBif1]>,
    bif2_ops: Box<[PackedBif2]>,
    compare_branches: Box<[PackedCompareBranch]>,
    record_updates: Box<[PackedRecordUpdate]>,
    record_update_fields: Box<[(u32, PackedValueSource)]>,
    map_lookups: Box<[PackedMapLookup]>,
    map_lookup_keys: Box<[dreamvm_term::ExecutionWord]>,
    map_lookup_sources: Box<[PackedValueSource]>,
    map_lookup_dsts: Box<[Register]>,
    make_funs: Box<[PackedMakeFun3]>,
    fun_env_operands: Box<[PackedValueSource]>,
}

struct OperandRange {
    start: u32,
    len: u32,
}

struct SelectRange {
    start: u32,
    len: u32,
    fail: u32,
}

#[inline]
fn product_bit(product: NativeExecutionProduct) -> u8 {
    match product {
        NativeExecutionProduct::ExecutionWordIntegerScalarBinaryAbi22 => 1,
        NativeExecutionProduct::ScopedTermControlAbi30 => 2,
        NativeExecutionProduct::ScopedTransactionAbi35
        | NativeExecutionProduct::LegacyOwningAbi12 => 0,
    }
}

impl ActivatedBytecode {
    pub(super) fn compile(
        module: &DreamModule,
        atoms: &[dreamvm_term::AtomIndex],
        literals: &dreamvm_term::ActivatedModuleLiteralCohort,
    ) -> Result<Self, ActivatedExecutionModuleBuildRejection> {
        let allocation = || ActivatedExecutionModuleBuildRejection::Allocation;
        let proof = dreamvm_term::execution_word_proof();
        let mut heads = HashMap::new();
        heads
            .try_reserve(module.functions.len())
            .map_err(|_| allocation())?;
        for (index, function) in module.functions.iter().enumerate() {
            if let Ok(index) = u32::try_from(index)
                && index != u32::MAX
            {
                heads.insert(function.entry, index);
            }
        }
        let mut immediates = Vec::new();
        let mut immediate_indices = HashMap::new();
        let mut literal_roots = Vec::new();
        let mut literal_root_indices: HashMap<dreamvm_ir::ModuleTermIndex, u16> = HashMap::new();
        let mut select_ranges = Vec::new();
        let mut select_cases = Vec::new();
        let mut init_y_regs = Vec::new();
        let mut tuple_ranges = Vec::new();
        let mut tuple_operands = Vec::new();
        let mut tagged_tuples = Vec::new();
        let mut bif0_ops = Vec::new();
        let mut bif1_ops = Vec::new();
        let mut bif2_ops = Vec::new();
        let mut compare_branches = Vec::new();
        let mut record_updates = Vec::new();
        let mut record_update_fields = Vec::new();
        let mut map_lookups = Vec::new();
        let mut map_lookup_keys = Vec::new();
        let mut map_lookup_sources = Vec::new();
        let mut map_lookup_dsts = Vec::new();
        let mut make_funs = Vec::new();
        let mut fun_env_operands = Vec::new();
        let mut instructions = Vec::new();
        instructions
            .try_reserve_exact(module.instructions.len())
            .map_err(|_| allocation())?;
        for (ir_ip, instruction) in module.instructions.iter().enumerate() {
            let target = |label: &dreamvm_ir::Label| {
                module
                    .label_offsets
                    .get(label)
                    .and_then(|ip| u32::try_from(*ip).ok())
            };
            let packed = match instruction {
                Instruction::Label { n } => {
                    let label = dreamvm_ir::Label(*n);
                    let index = (module.label_offsets.get(&label) == Some(&ir_ip))
                        .then(|| heads.get(&label).copied())
                        .flatten()
                        .unwrap_or(u32::MAX);
                    PackedInsn::from_parts(PackedOpcode::Label, u64::from(index) << 16)
                }
                Instruction::Line { .. } => PackedInsn::from_parts(PackedOpcode::Line, 0),
                Instruction::Move {
                    src: Operand::Register(source),
                    dst,
                } => {
                    let (opcode, source, destination) = match (*source, *dst) {
                        (Register::X(source), Register::X(destination)) => {
                            (PackedOpcode::MoveXX, source, destination)
                        }
                        (Register::X(source), Register::Y(destination)) => {
                            (PackedOpcode::MoveXY, source, destination)
                        }
                        (Register::Y(source), Register::X(destination)) => {
                            (PackedOpcode::MoveYX, source, destination)
                        }
                        (Register::Y(source), Register::Y(destination)) => {
                            (PackedOpcode::MoveYY, source, destination)
                        }
                    };
                    PackedInsn::registers(opcode, source, destination)
                }
                Instruction::Move {
                    src: Operand::Literal(value),
                    dst,
                } => match immediate_value(module, atoms, literals, value.as_ref()) {
                    Some(word) => {
                        match intern_immediate(&mut immediates, &mut immediate_indices, word)? {
                            Some(index) => {
                                let (opcode, destination) = match *dst {
                                    Register::X(destination) => {
                                        (PackedOpcode::MoveImmX, destination)
                                    }
                                    Register::Y(destination) => {
                                        (PackedOpcode::MoveImmY, destination)
                                    }
                                };
                                PackedInsn::registers(opcode, index, destination)
                            }
                            None => PackedInsn::cold(),
                        }
                    }
                    None => match intern_public_literal(
                        module,
                        literals,
                        &mut literal_roots,
                        &mut literal_root_indices,
                        value.as_ref(),
                    )? {
                        Some(index) => {
                            let (opcode, destination) = match *dst {
                                Register::X(destination) => (PackedOpcode::MoveLitX, destination),
                                Register::Y(destination) => (PackedOpcode::MoveLitY, destination),
                            };
                            PackedInsn::registers(opcode, index, destination)
                        }
                        None => PackedInsn::cold(),
                    },
                },
                Instruction::IsEqExact { fail, a, b } | Instruction::IsNeExact { fail, a, b } => {
                    let resolved = (*fail != dreamvm_ir::Label::NO_FAIL)
                        .then(|| target(fail))
                        .flatten();
                    match resolved {
                        None => PackedInsn::cold(),
                        Some(fail_ip) => {
                            let equal = matches!(instruction, Instruction::IsEqExact { .. });
                            let inline =
                                u16::try_from(fail_ip)
                                    .ok()
                                    .and_then(|short_fail| match (a, b) {
                                        (Operand::Register(left), Operand::Register(right)) => {
                                            Some(Ok(Some(PackedInsn::register_fields(
                                                if equal {
                                                    PackedOpcode::IsEqExact
                                                } else {
                                                    PackedOpcode::IsNeExact
                                                },
                                                [*left, *right, Register::X(short_fail)],
                                            ))))
                                        }
                                        (Operand::Register(source), Operand::Literal(value))
                                        | (Operand::Literal(value), Operand::Register(source)) => {
                                            let word = immediate_value(
                                                module,
                                                atoms,
                                                literals,
                                                value.as_ref(),
                                            )?;
                                            Some(
                                                intern_immediate(
                                                    &mut immediates,
                                                    &mut immediate_indices,
                                                    word,
                                                )
                                                .map(|opt| {
                                                    opt.map(|index| {
                                                        PackedInsn::register_fields(
                                                            if equal {
                                                                PackedOpcode::IsEqExactImm
                                                            } else {
                                                                PackedOpcode::IsNeExactImm
                                                            },
                                                            [
                                                                *source,
                                                                Register::X(index),
                                                                Register::X(short_fail),
                                                            ],
                                                        )
                                                    })
                                                }),
                                            )
                                        }
                                        _ => None,
                                    });
                            match inline {
                                Some(Ok(Some(insn))) => insn,
                                Some(Err(err)) => return Err(err),
                                _ => compile_compare_branch(
                                    module,
                                    atoms,
                                    literals,
                                    &mut immediates,
                                    &mut immediate_indices,
                                    &mut literal_roots,
                                    &mut literal_root_indices,
                                    &mut compare_branches,
                                    if equal {
                                        PackedCompareOp::EqExact
                                    } else {
                                        PackedCompareOp::NeExact
                                    },
                                    a,
                                    b,
                                    fail_ip,
                                )?,
                            }
                        }
                    }
                }
                Instruction::IsLt { fail, a, b } | Instruction::IsGe { fail, a, b } => {
                    let resolved = (*fail != dreamvm_ir::Label::NO_FAIL)
                        .then(|| target(fail))
                        .flatten();
                    match resolved {
                        None => PackedInsn::cold(),
                        Some(fail_ip) => {
                            let is_lt = matches!(instruction, Instruction::IsLt { .. });
                            let inline =
                                u16::try_from(fail_ip).ok().and_then(|short_fail| {
                                    match (a, b) {
                                        (Operand::Register(left), Operand::Register(right)) => {
                                            Some(Ok(Some(PackedInsn::register_fields(
                                                if is_lt {
                                                    PackedOpcode::IsLt
                                                } else {
                                                    PackedOpcode::IsGe
                                                },
                                                [*left, *right, Register::X(short_fail)],
                                            ))))
                                        }
                                        (Operand::Register(source), Operand::Literal(value)) => {
                                            let word = immediate_value(
                                                module,
                                                atoms,
                                                literals,
                                                value.as_ref(),
                                            )?;
                                            Some(
                                                intern_immediate(
                                                    &mut immediates,
                                                    &mut immediate_indices,
                                                    word,
                                                )
                                                .map(|opt| {
                                                    opt.map(|index| {
                                                        PackedInsn::register_fields(
                                                            if is_lt {
                                                                PackedOpcode::IsLtImm
                                                            } else {
                                                                PackedOpcode::IsGeImm
                                                            },
                                                            [
                                                                *source,
                                                                Register::X(index),
                                                                Register::X(short_fail),
                                                            ],
                                                        )
                                                    })
                                                }),
                                            )
                                        }
                                        (Operand::Literal(value), Operand::Register(source)) => {
                                            let word = immediate_value(
                                                module,
                                                atoms,
                                                literals,
                                                value.as_ref(),
                                            )?;
                                            Some(
                                                intern_immediate(
                                                    &mut immediates,
                                                    &mut immediate_indices,
                                                    word,
                                                )
                                                .map(|opt| {
                                                    opt.map(|index| {
                                                        // Register::Y on slot 1 sets bit 9 (`imm_is_left`).
                                                        PackedInsn::register_fields(
                                                            if is_lt {
                                                                PackedOpcode::IsLtImm
                                                            } else {
                                                                PackedOpcode::IsGeImm
                                                            },
                                                            [
                                                                *source,
                                                                Register::Y(index),
                                                                Register::X(short_fail),
                                                            ],
                                                        )
                                                    })
                                                }),
                                            )
                                        }
                                        _ => None,
                                    }
                                });
                            match inline {
                                Some(Ok(Some(insn))) => insn,
                                Some(Err(err)) => return Err(err),
                                _ => compile_compare_branch(
                                    module,
                                    atoms,
                                    literals,
                                    &mut immediates,
                                    &mut immediate_indices,
                                    &mut literal_roots,
                                    &mut literal_root_indices,
                                    &mut compare_branches,
                                    if is_lt {
                                        PackedCompareOp::Lt
                                    } else {
                                        PackedCompareOp::Ge
                                    },
                                    a,
                                    b,
                                    fail_ip,
                                )?,
                            }
                        }
                    }
                }
                Instruction::IsEq { fail, a, b } | Instruction::IsNe { fail, a, b } => {
                    let resolved = (*fail != dreamvm_ir::Label::NO_FAIL)
                        .then(|| target(fail))
                        .flatten();
                    match resolved {
                        None => PackedInsn::cold(),
                        Some(fail_ip) => compile_compare_branch(
                            module,
                            atoms,
                            literals,
                            &mut immediates,
                            &mut immediate_indices,
                            &mut literal_roots,
                            &mut literal_root_indices,
                            &mut compare_branches,
                            if matches!(instruction, Instruction::IsEq { .. }) {
                                PackedCompareOp::Eq
                            } else {
                                PackedCompareOp::Ne
                            },
                            a,
                            b,
                            fail_ip,
                        )?,
                    }
                }
                Instruction::GetList {
                    src: Operand::Register(source),
                    hd,
                    tl,
                } => PackedInsn::register_fields(PackedOpcode::GetList, [*source, *hd, *tl]),
                Instruction::GetHd {
                    src: Operand::Register(source),
                    dst,
                } => PackedInsn::register_fields(
                    PackedOpcode::GetHd,
                    [*source, *dst, Register::X(0)],
                ),
                Instruction::GetTl {
                    src: Operand::Register(source),
                    dst,
                } => PackedInsn::register_fields(
                    PackedOpcode::GetTl,
                    [*source, *dst, Register::X(0)],
                ),
                Instruction::GetTupleElement {
                    src: Operand::Register(source),
                    index,
                    dst,
                } if u16::try_from(*index).is_ok() => PackedInsn::register_fields(
                    PackedOpcode::GetTupleElement,
                    [*source, *dst, Register::X(0)],
                )
                .or_high_bits(u64::from(*index) << 48),
                Instruction::IsInteger {
                    src: Operand::Register(source),
                    fail,
                }
                | Instruction::IsNil {
                    src: Operand::Register(source),
                    fail,
                }
                | Instruction::IsAtom {
                    src: Operand::Register(source),
                    fail,
                }
                | Instruction::IsTuple {
                    src: Operand::Register(source),
                    fail,
                }
                | Instruction::IsNonemptyList {
                    src: Operand::Register(source),
                    fail,
                }
                | Instruction::IsList {
                    src: Operand::Register(source),
                    fail,
                }
                | Instruction::IsMap {
                    src: Operand::Register(source),
                    fail,
                }
                | Instruction::IsBinary {
                    src: Operand::Register(source),
                    fail,
                } => {
                    let opcode = match instruction {
                        Instruction::IsInteger { .. } => PackedOpcode::IsInteger,
                        Instruction::IsNil { .. } => PackedOpcode::IsNil,
                        Instruction::IsAtom { .. } => PackedOpcode::IsAtom,
                        Instruction::IsTuple { .. } => PackedOpcode::IsTuple,
                        Instruction::IsNonemptyList { .. } => PackedOpcode::IsNonemptyList,
                        Instruction::IsList { .. } => PackedOpcode::IsList,
                        Instruction::IsMap { .. } => PackedOpcode::IsMap,
                        _ => PackedOpcode::IsBinary,
                    };
                    if *fail == dreamvm_ir::Label::NO_FAIL {
                        PackedInsn::cold()
                    } else {
                        target(fail).map_or(PackedInsn::cold(), |target| {
                            PackedInsn::branch(opcode, *source, target)
                        })
                    }
                }
                Instruction::Swap { a, b } => {
                    PackedInsn::register_fields(PackedOpcode::Swap, [*a, *b, Register::X(0)])
                }
                Instruction::IsTaggedTuple {
                    src: Operand::Register(source),
                    fail,
                    arity,
                    tag,
                } if *fail != dreamvm_ir::Label::NO_FAIL => {
                    let tag_word = module
                        .atom_image
                        .project_dense(*tag, atoms)
                        .and_then(|atom| proof.atom(atom.index()).ok());
                    match (u32::try_from(tagged_tuples.len()), target(fail), tag_word) {
                        (Ok(index), Some(fail), Some(tag_word)) => {
                            tagged_tuples.try_reserve(1).map_err(|_| allocation())?;
                            tagged_tuples.push((*arity, tag_word, fail));
                            PackedInsn::branch(PackedOpcode::IsTaggedTuple, *source, index)
                        }
                        _ => PackedInsn::cold(),
                    }
                }
                Instruction::PutList { head, tail, dst } => {
                    let left = compile_value_source(
                        module,
                        atoms,
                        literals,
                        &mut immediates,
                        &mut immediate_indices,
                        &mut literal_roots,
                        &mut literal_root_indices,
                        head,
                    )?;
                    let right = compile_value_source(
                        module,
                        atoms,
                        literals,
                        &mut immediates,
                        &mut immediate_indices,
                        &mut literal_roots,
                        &mut literal_root_indices,
                        tail,
                    )?;
                    match (left, right) {
                        (Some(left), Some(right)) => {
                            let encode = |source| match source {
                                PackedValueSource::X(index) => (index, 0_u8),
                                PackedValueSource::Y(index) => (index, 1_u8),
                                PackedValueSource::Immediate(index) => (index, 2_u8),
                                PackedValueSource::Literal(index) => (index, 3_u8),
                            };
                            let (left, left_kind) = encode(left);
                            let (right, right_kind) = encode(right);
                            let (destination, is_y) = match dst {
                                Register::X(index) => (*index, false),
                                Register::Y(index) => (*index, true),
                            };
                            PackedInsn::fields(
                                PackedOpcode::PutList,
                                [left, right, destination],
                                left_kind | (right_kind << 2) | (u8::from(is_y) << 4),
                            )
                        }
                        _ => PackedInsn::cold(),
                    }
                }
                Instruction::PutTuple { elements, dst } => {
                    let mut selected = Vec::new();
                    selected
                        .try_reserve_exact(elements.len())
                        .map_err(|_| allocation())?;
                    let mut eligible = true;
                    for value in elements {
                        match compile_value_source(
                            module,
                            atoms,
                            literals,
                            &mut immediates,
                            &mut immediate_indices,
                            &mut literal_roots,
                            &mut literal_root_indices,
                            value,
                        )? {
                            Some(source) => selected.push(source),
                            None => {
                                eligible = false;
                                break;
                            }
                        }
                    }
                    match (
                        eligible,
                        u32::try_from(tuple_ranges.len()),
                        u32::try_from(tuple_operands.len()),
                        u32::try_from(elements.len()),
                    ) {
                        (true, Ok(index), Ok(start), Ok(len))
                            if start.checked_add(len).is_some() =>
                        {
                            tuple_ranges.try_reserve(1).map_err(|_| allocation())?;
                            tuple_operands
                                .try_reserve(selected.len())
                                .map_err(|_| allocation())?;
                            tuple_operands.extend_from_slice(&selected);
                            tuple_ranges.push(OperandRange { start, len });
                            PackedInsn::branch(PackedOpcode::PutTuple, *dst, index)
                        }
                        _ => PackedInsn::cold(),
                    }
                }
                Instruction::UpdateRecord {
                    size,
                    src,
                    dst,
                    updates,
                } if *size > 0 && !updates.is_empty() => {
                    let src_source = compile_value_source(
                        module,
                        atoms,
                        literals,
                        &mut immediates,
                        &mut immediate_indices,
                        &mut literal_roots,
                        &mut literal_root_indices,
                        src,
                    )?;
                    let mut compiled_updates = Vec::new();
                    compiled_updates
                        .try_reserve_exact(updates.len())
                        .map_err(|_| allocation())?;
                    let mut eligible = src_source.is_some();
                    if eligible {
                        for (one_based, value) in updates {
                            if *one_based == 0 || *one_based > *size {
                                eligible = false;
                                break;
                            }
                            match compile_value_source(
                                module,
                                atoms,
                                literals,
                                &mut immediates,
                                &mut immediate_indices,
                                &mut literal_roots,
                                &mut literal_root_indices,
                                value,
                            )? {
                                Some(val_src) => compiled_updates.push((*one_based - 1, val_src)),
                                None => {
                                    eligible = false;
                                    break;
                                }
                            }
                        }
                    }
                    match (
                        eligible,
                        src_source,
                        u16::try_from(record_updates.len()),
                        u32::try_from(record_update_fields.len()),
                        u16::try_from(compiled_updates.len()),
                    ) {
                        (true, Some(src), Ok(index), Ok(start), Ok(len))
                            if start.checked_add(u32::from(len)).is_some() =>
                        {
                            record_updates.try_reserve(1).map_err(|_| allocation())?;
                            record_update_fields
                                .try_reserve(compiled_updates.len())
                                .map_err(|_| allocation())?;
                            record_update_fields.extend_from_slice(&compiled_updates);
                            record_updates.push(PackedRecordUpdate {
                                size: *size,
                                src,
                                dst: *dst,
                                updates_start: start,
                                updates_len: len,
                            });
                            PackedInsn::registers(PackedOpcode::UpdateRecord, index, 0)
                        }
                        _ => PackedInsn::cold(),
                    }
                }
                Instruction::GetMapElements { fail, src, pairs }
                    if !pairs.is_empty() && pairs.len() <= 32 =>
                {
                    let fail_ip = if *fail == dreamvm_ir::Label::NO_FAIL {
                        Some(u32::MAX)
                    } else {
                        target(fail).filter(|ip| *ip != u32::MAX)
                    };
                    let src_source = compile_value_source(
                        module,
                        atoms,
                        literals,
                        &mut immediates,
                        &mut immediate_indices,
                        &mut literal_roots,
                        &mut literal_root_indices,
                        src,
                    )?;
                    let mut imm_keys = Vec::new();
                    imm_keys
                        .try_reserve_exact(pairs.len())
                        .map_err(|_| allocation())?;
                    let mut src_keys = Vec::new();
                    let mut dsts = Vec::new();
                    dsts.try_reserve_exact(pairs.len())
                        .map_err(|_| allocation())?;
                    let mut eligible = fail_ip.is_some() && src_source.is_some();
                    let mut all_imm = true;
                    if eligible {
                        for (key_op, dst_reg) in pairs {
                            dsts.push(*dst_reg);
                            if all_imm
                                && let Operand::Literal(key_val) = key_op
                                && let Some(key_word) =
                                    immediate_value(module, atoms, literals, key_val.as_ref())
                            {
                                imm_keys.push(key_word);
                            } else {
                                all_imm = false;
                            }
                        }
                        if !all_imm {
                            src_keys
                                .try_reserve_exact(pairs.len())
                                .map_err(|_| allocation())?;
                            for (key_op, _) in pairs {
                                let Some(ks) = compile_value_source(
                                    module,
                                    atoms,
                                    literals,
                                    &mut immediates,
                                    &mut immediate_indices,
                                    &mut literal_roots,
                                    &mut literal_root_indices,
                                    key_op,
                                )?
                                else {
                                    eligible = false;
                                    break;
                                };
                                src_keys.push(ks);
                            }
                        }
                    }
                    let keys_start_opt = if all_imm {
                        u32::try_from(map_lookup_keys.len())
                    } else {
                        u32::try_from(map_lookup_sources.len())
                    };
                    match (
                        eligible,
                        fail_ip,
                        src_source,
                        u16::try_from(map_lookups.len()),
                        keys_start_opt,
                        u32::try_from(map_lookup_dsts.len()),
                        u8::try_from(pairs.len()),
                    ) {
                        (
                            true,
                            Some(fail),
                            Some(src),
                            Ok(index),
                            Ok(keys_start),
                            Ok(dsts_start),
                            Ok(len),
                        ) if dsts_start != u32::MAX
                            && keys_start.checked_add(u32::from(len)).is_some()
                            && dsts_start.checked_add(u32::from(len)).is_some() =>
                        {
                            map_lookups.try_reserve(1).map_err(|_| allocation())?;
                            if all_imm {
                                map_lookup_keys
                                    .try_reserve(imm_keys.len())
                                    .map_err(|_| allocation())?;
                                map_lookup_keys.extend_from_slice(&imm_keys);
                            } else {
                                map_lookup_sources
                                    .try_reserve(src_keys.len())
                                    .map_err(|_| allocation())?;
                                map_lookup_sources.extend_from_slice(&src_keys);
                            }
                            map_lookup_dsts
                                .try_reserve(dsts.len())
                                .map_err(|_| allocation())?;
                            map_lookup_dsts.extend_from_slice(&dsts);
                            map_lookups.push(PackedMapLookup {
                                src,
                                fail,
                                keys_start,
                                dsts_start,
                                len,
                                uses_sources: !all_imm,
                            });
                            PackedInsn::registers(PackedOpcode::MapLookup, index, 0)
                        }
                        _ => PackedInsn::cold(),
                    }
                }
                Instruction::HasMapFields { fail, src, keys }
                    if !keys.is_empty() && keys.len() <= 32 =>
                {
                    let fail_ip = if *fail == dreamvm_ir::Label::NO_FAIL {
                        Some(u32::MAX)
                    } else {
                        target(fail).filter(|ip| *ip != u32::MAX)
                    };
                    let src_source = compile_value_source(
                        module,
                        atoms,
                        literals,
                        &mut immediates,
                        &mut immediate_indices,
                        &mut literal_roots,
                        &mut literal_root_indices,
                        src,
                    )?;
                    let mut compiled_keys = Vec::new();
                    compiled_keys
                        .try_reserve_exact(keys.len())
                        .map_err(|_| allocation())?;
                    let mut src_keys = Vec::new();
                    let mut eligible = fail_ip.is_some() && src_source.is_some();
                    let mut all_imm = true;
                    if eligible {
                        for key_op in keys {
                            if all_imm
                                && let Operand::Literal(key_val) = key_op
                                && let Some(key_word) =
                                    immediate_value(module, atoms, literals, key_val.as_ref())
                            {
                                compiled_keys.push(key_word);
                            } else {
                                all_imm = false;
                                break;
                            }
                        }
                        if !all_imm {
                            src_keys
                                .try_reserve_exact(keys.len())
                                .map_err(|_| allocation())?;
                            for key_op in keys {
                                let Some(ks) = compile_value_source(
                                    module,
                                    atoms,
                                    literals,
                                    &mut immediates,
                                    &mut immediate_indices,
                                    &mut literal_roots,
                                    &mut literal_root_indices,
                                    key_op,
                                )?
                                else {
                                    eligible = false;
                                    break;
                                };
                                src_keys.push(ks);
                            }
                        }
                    }
                    let keys_start_opt = if all_imm {
                        u32::try_from(map_lookup_keys.len())
                    } else {
                        u32::try_from(map_lookup_sources.len())
                    };
                    match (
                        eligible,
                        fail_ip,
                        src_source,
                        u16::try_from(map_lookups.len()),
                        keys_start_opt,
                        u8::try_from(keys.len()),
                    ) {
                        (true, Some(fail), Some(src), Ok(index), Ok(keys_start), Ok(len))
                            if keys_start.checked_add(u32::from(len)).is_some() =>
                        {
                            map_lookups.try_reserve(1).map_err(|_| allocation())?;
                            if all_imm {
                                map_lookup_keys
                                    .try_reserve(compiled_keys.len())
                                    .map_err(|_| allocation())?;
                                map_lookup_keys.extend_from_slice(&compiled_keys);
                            } else {
                                map_lookup_sources
                                    .try_reserve(src_keys.len())
                                    .map_err(|_| allocation())?;
                                map_lookup_sources.extend_from_slice(&src_keys);
                            }
                            map_lookups.push(PackedMapLookup {
                                src,
                                fail,
                                keys_start,
                                dsts_start: u32::MAX,
                                len,
                                uses_sources: !all_imm,
                            });
                            PackedInsn::registers(PackedOpcode::MapLookup, index, 0)
                        }
                        _ => PackedInsn::cold(),
                    }
                }
                Instruction::SelectVal {
                    src: Operand::Register(source),
                    fail,
                    cases,
                } if *fail != dreamvm_ir::Label::NO_FAIL => match target(fail) {
                    Some(fail) => append_select_range(
                        &mut select_ranges,
                        &mut select_cases,
                        fail,
                        cases.iter().map(|(value, label)| {
                            // Image cases retain canonical materialization,
                            // including an image of the empty tuple.
                            if matches!(value, ModuleValue::Image(_)) {
                                return None;
                            }
                            let word = immediate_value(module, atoms, literals, value)?;
                            Some((proof.execution_bits(word), target(label)?))
                        }),
                    )?
                    .map_or(PackedInsn::cold(), |index| {
                        PackedInsn::branch(PackedOpcode::SelectVal, *source, index)
                    }),
                    None => PackedInsn::cold(),
                },
                Instruction::SelectTupleArity {
                    src: Operand::Register(source),
                    fail,
                    cases,
                } if *fail != dreamvm_ir::Label::NO_FAIL => match target(fail) {
                    Some(fail) => append_select_range(
                        &mut select_ranges,
                        &mut select_cases,
                        fail,
                        cases
                            .iter()
                            .map(|(arity, label)| Some((u64::from(*arity), target(label)?))),
                    )?
                    .map_or(PackedInsn::cold(), |index| {
                        PackedInsn::branch(PackedOpcode::SelectTupleArity, *source, index)
                    }),
                    None => PackedInsn::cold(),
                },
                Instruction::TestArity {
                    src: Operand::Register(source),
                    fail,
                    arity,
                } if *fail != dreamvm_ir::Label::NO_FAIL && u16::try_from(*arity).is_ok() => {
                    target(fail).and_then(|ip| u16::try_from(ip).ok()).map_or(
                        PackedInsn::cold(),
                        |fail| {
                            PackedInsn::register_fields(
                                PackedOpcode::TestArity,
                                [*source, Register::X(*arity as u16), Register::X(fail)],
                            )
                        },
                    )
                }
                Instruction::IsBoolean {
                    src: Operand::Register(source),
                    fail,
                } if *fail != dreamvm_ir::Label::NO_FAIL => target(fail)
                    .map_or(PackedInsn::cold(), |fail| {
                        PackedInsn::branch(PackedOpcode::IsBoolean, *source, fail)
                    }),
                Instruction::Trim { words, .. } => {
                    PackedInsn::registers(PackedOpcode::Trim, *words, 0)
                }
                Instruction::InitYregs { regs } => {
                    match (u32::try_from(init_y_regs.len()), u16::try_from(regs.len())) {
                        (Ok(start), Ok(len)) => {
                            init_y_regs
                                .try_reserve(regs.len())
                                .map_err(|_| allocation())?;
                            init_y_regs.extend_from_slice(regs);
                            PackedInsn::fields(
                                PackedOpcode::InitYregs,
                                [len, start as u16, (start >> 16) as u16],
                                0,
                            )
                        }
                        _ => PackedInsn::cold(),
                    }
                }
                Instruction::Call { arity, label } | Instruction::CallOnly { arity, label }
                    if u16::try_from(*arity).is_ok() =>
                {
                    target(label).map_or(PackedInsn::cold(), |target| {
                        PackedInsn::branch(
                            if matches!(instruction, Instruction::Call { .. }) {
                                PackedOpcode::Call
                            } else {
                                PackedOpcode::CallOnly
                            },
                            Register::X(*arity as u16),
                            target,
                        )
                    })
                }
                Instruction::CallExt { arity, dest } | Instruction::CallExtOnly { arity, dest }
                    if u16::try_from(*arity).is_ok() && *arity == dest.arity =>
                {
                    match dest.import_index {
                        Some(import_idx) if (import_idx as usize) < module.instructions.len() => {
                            PackedInsn::branch(
                                if matches!(instruction, Instruction::CallExt { .. }) {
                                    PackedOpcode::CallExt
                                } else {
                                    PackedOpcode::CallExtOnly
                                },
                                Register::X(*arity as u16),
                                import_idx,
                            )
                        }
                        _ => PackedInsn::cold(),
                    }
                }
                Instruction::MakeFun3(args)
                    if args.arity <= u32::from(u8::MAX)
                        && usize::try_from(args.num_free).ok() == Some(args.env.len()) =>
                {
                    let entry_ip = target(&dreamvm_ir::Label(args.fun_label));
                    let mut compiled_env = Vec::new();
                    compiled_env
                        .try_reserve_exact(args.env.len())
                        .map_err(|_| allocation())?;
                    let mut eligible = entry_ip.is_some();
                    if eligible {
                        for op in &args.env {
                            match compile_value_source(
                                module,
                                atoms,
                                literals,
                                &mut immediates,
                                &mut immediate_indices,
                                &mut literal_roots,
                                &mut literal_root_indices,
                                op,
                            )? {
                                Some(src) => compiled_env.push(src),
                                None => {
                                    eligible = false;
                                    break;
                                }
                            }
                        }
                    }
                    match (
                        eligible,
                        entry_ip,
                        u16::try_from(make_funs.len()),
                        u32::try_from(fun_env_operands.len()),
                        u16::try_from(compiled_env.len()),
                    ) {
                        (true, Some(entry_ip), Ok(index), Ok(env_start), Ok(env_len))
                            if env_start.checked_add(u32::from(env_len)).is_some() =>
                        {
                            make_funs.try_reserve(1).map_err(|_| allocation())?;
                            fun_env_operands
                                .try_reserve(compiled_env.len())
                                .map_err(|_| allocation())?;
                            fun_env_operands.extend_from_slice(&compiled_env);
                            make_funs.push(PackedMakeFun3 {
                                module: args.module,
                                function: args.function,
                                arity: args.arity,
                                entry_ip,
                                fun_label: args.fun_label,
                                index: args.index,
                                old_index: args.old_index,
                                old_uniq: args.old_uniq,
                                dst: args.dst,
                                env_start,
                                env_len,
                            });
                            PackedInsn::registers(PackedOpcode::MakeFun3, index, 0)
                        }
                        _ => PackedInsn::cold(),
                    }
                }
                Instruction::CallFun { arity } if u16::try_from(*arity).is_ok() => {
                    let arity_u16 = *arity as u16;
                    PackedInsn::fields(PackedOpcode::CallFun, [arity_u16, arity_u16, 0], 0)
                }
                Instruction::CallFunLast { arity, dealloc } if u16::try_from(*arity).is_ok() => {
                    let arity_u16 = *arity as u16;
                    PackedInsn::fields(PackedOpcode::CallFun, [arity_u16, arity_u16, *dealloc], 2)
                }
                Instruction::CallFun2 { arity, fun_reg } if u16::try_from(*arity).is_ok() => {
                    let (reg_idx, is_y) = match *fun_reg {
                        Register::X(idx) => (idx, false),
                        Register::Y(idx) => (idx, true),
                    };
                    PackedInsn::fields(
                        PackedOpcode::CallFun,
                        [*arity as u16, reg_idx, 0],
                        u8::from(is_y),
                    )
                }
                Instruction::CallFun2Last {
                    arity,
                    fun_reg,
                    dealloc,
                } if u16::try_from(*arity).is_ok() => {
                    let (reg_idx, is_y) = match *fun_reg {
                        Register::X(idx) => (idx, false),
                        Register::Y(idx) => (idx, true),
                    };
                    PackedInsn::fields(
                        PackedOpcode::CallFun,
                        [*arity as u16, reg_idx, *dealloc],
                        u8::from(is_y) | 2,
                    )
                }
                Instruction::PutMapAssoc { .. } | Instruction::PutMapExact { .. } => {
                    PackedInsn::from_parts(PackedOpcode::PutMap, 0)
                }
                Instruction::Send => PackedInsn::from_parts(PackedOpcode::Send, 0),
                Instruction::LoopRec { fail, dst } if *fail != dreamvm_ir::Label::NO_FAIL => {
                    target(fail).map_or(PackedInsn::cold(), |target| {
                        PackedInsn::branch(PackedOpcode::LoopRec, *dst, target)
                    })
                }
                Instruction::LoopRecEnd { start } => target(start)
                    .map_or(PackedInsn::cold(), |target| {
                        PackedInsn::branch(PackedOpcode::LoopRecEnd, Register::X(0), target)
                    }),
                Instruction::RemoveMessage => {
                    PackedInsn::from_parts(PackedOpcode::RemoveMessage, 0)
                }
                Instruction::Return => PackedInsn::from_parts(PackedOpcode::Return, 0),
                Instruction::Allocate { stack_need, live } => {
                    PackedInsn::fields(PackedOpcode::Allocate, [*stack_need, *live, 0], 0)
                }
                Instruction::AllocateHeap {
                    stack_need,
                    heap_need,
                    live,
                } if u16::try_from(*heap_need).is_ok() => PackedInsn::fields(
                    PackedOpcode::AllocateHeap,
                    [*stack_need, *heap_need as u16, *live],
                    0,
                ),
                Instruction::TestHeap { heap_need, live }
                    if u16::try_from(*heap_need).is_ok() && u16::try_from(*live).is_ok() =>
                {
                    PackedInsn::fields(
                        PackedOpcode::TestHeap,
                        [*heap_need as u16, *live as u16, 0],
                        0,
                    )
                }
                Instruction::Jump { label } => target(label).map_or(PackedInsn::cold(), |target| {
                    PackedInsn::branch(PackedOpcode::Jump, Register::X(0), target)
                }),
                Instruction::Deallocate { n } => PackedInsn::fields(
                    PackedOpcode::Deallocate,
                    [*n, 0, 0],
                    u8::from(module.is_source_atomic_tail_call_deallocation(ir_ip)),
                ),
                Instruction::Bif0 { dest, dst } if dest.arity == 0 && dest.bif_ref().is_none() => {
                    let is_erlang_self = module
                        .atom_image
                        .get(dest.module)
                        .is_some_and(|m| m.as_str() == "erlang")
                        && module
                            .atom_image
                            .get(dest.function)
                            .is_some_and(|f| f.as_str() == "self");
                    if is_erlang_self && let Ok(index) = u16::try_from(bif0_ops.len()) {
                        bif0_ops.try_reserve(1).map_err(|_| allocation())?;
                        bif0_ops.push(PackedBif0 {
                            process_bif_hint: dest.process_bif_index().unwrap_or(u32::MAX),
                            is_erlang_self,
                            dst: *dst,
                        });
                        PackedInsn::registers(PackedOpcode::Bif0, index, 0)
                    } else {
                        PackedInsn::cold()
                    }
                }
                Instruction::Bif1 { fail, bif, a, dst }
                | Instruction::GcBif1 {
                    fail, bif, a, dst, ..
                } => {
                    let (gc_aware, live) = match instruction {
                        Instruction::GcBif1 { live, .. } => (true, *live),
                        _ => (false, 0),
                    };
                    let fail_ip = if *fail == dreamvm_ir::Label::NO_FAIL {
                        Some(u32::MAX)
                    } else {
                        target(fail).filter(|ip| *ip != u32::MAX)
                    };
                    let src = compile_value_source(
                        module,
                        atoms,
                        literals,
                        &mut immediates,
                        &mut immediate_indices,
                        &mut literal_roots,
                        &mut literal_root_indices,
                        a,
                    )?;
                    match (fail_ip, src, u16::try_from(bif1_ops.len())) {
                        (Some(fail), Some(src), Ok(index)) => {
                            bif1_ops.try_reserve(1).map_err(|_| allocation())?;
                            bif1_ops.push(PackedBif1 {
                                bif: *bif,
                                src,
                                dst: *dst,
                                fail,
                                live,
                                gc_aware,
                            });
                            PackedInsn::registers(PackedOpcode::Bif1, index, 0)
                        }
                        _ => PackedInsn::cold(),
                    }
                }
                Instruction::GcBif2 {
                    fail,
                    bif,
                    a,
                    b,
                    dst,
                    live,
                } => {
                    let inline = if *fail == dreamvm_ir::Label::NO_FAIL {
                        PackedInsn::arithmetic(
                            PackedOpcode::GcArithmetic2,
                            *bif,
                            [a, b],
                            *dst,
                            *live,
                            module,
                            atoms,
                            literals,
                            &mut immediates,
                            &mut immediate_indices,
                        )?
                    } else {
                        None
                    };
                    match inline {
                        Some(insn) => insn,
                        None => compile_bif2_fallback(
                            module,
                            atoms,
                            literals,
                            &mut immediates,
                            &mut immediate_indices,
                            &mut literal_roots,
                            &mut literal_root_indices,
                            &mut bif2_ops,
                            *bif,
                            a,
                            b,
                            *dst,
                            *fail,
                            *live,
                            true,
                            &target,
                        )?,
                    }
                }
                Instruction::Bif2 {
                    fail,
                    bif,
                    a,
                    b,
                    dst,
                } => {
                    let inline = if *fail == dreamvm_ir::Label::NO_FAIL {
                        PackedInsn::arithmetic(
                            PackedOpcode::Arithmetic2,
                            *bif,
                            [a, b],
                            *dst,
                            0,
                            module,
                            atoms,
                            literals,
                            &mut immediates,
                            &mut immediate_indices,
                        )?
                    } else {
                        None
                    };
                    match inline {
                        Some(insn) => insn,
                        None => compile_bif2_fallback(
                            module,
                            atoms,
                            literals,
                            &mut immediates,
                            &mut immediate_indices,
                            &mut literal_roots,
                            &mut literal_root_indices,
                            &mut bif2_ops,
                            *bif,
                            a,
                            b,
                            *dst,
                            *fail,
                            0,
                            false,
                            &target,
                        )?,
                    }
                }
                _ => PackedInsn::cold(),
            };
            instructions.push(packed);
        }
        // The loader preserves call_last and call_ext_last as source-atomic
        // Deallocate + CallOnly/CallExtOnly pairs. Keep both source offsets;
        // only their first fetch carries the combined execution recipe.
        let mut call_lasts = Vec::new();
        for ip in 0..instructions.len().saturating_sub(1) {
            let first = instructions[ip];
            let second = instructions[ip + 1];
            if first.opcode() != PackedOpcode::Deallocate || !first.source_atomic() {
                continue;
            }
            let opcode = match second.opcode() {
                PackedOpcode::CallOnly => PackedOpcode::CallLast,
                PackedOpcode::CallExtOnly => PackedOpcode::CallExtLast,
                _ => continue,
            };
            let Ok(index) = u16::try_from(call_lasts.len()) else {
                continue;
            };
            call_lasts.try_reserve(1).map_err(|_| allocation())?;
            call_lasts.push((
                second.source() as u16,
                first.source() as u16,
                second.target() as u32,
            ));
            instructions[ip] = PackedInsn::registers(opcode, index, 0);
        }
        let mut nomination_refusals = Vec::new();
        nomination_refusals
            .try_reserve_exact(module.functions.len())
            .map_err(|_| allocation())?;
        nomination_refusals.resize_with(module.functions.len(), || AtomicU8::new(0));
        Ok(Self {
            instructions: instructions.into_boxed_slice(),
            call_lasts: call_lasts.into_boxed_slice(),
            nomination_refusals: nomination_refusals.into_boxed_slice(),
            immediates: immediates.into_boxed_slice(),
            literal_roots: literal_roots.into_boxed_slice(),
            select_ranges: select_ranges.into_boxed_slice(),
            select_cases: select_cases.into_boxed_slice(),
            init_y_regs: init_y_regs.into_boxed_slice(),
            tuple_ranges: tuple_ranges.into_boxed_slice(),
            tuple_operands: tuple_operands.into_boxed_slice(),
            tagged_tuples: tagged_tuples.into_boxed_slice(),
            bif0_ops: bif0_ops.into_boxed_slice(),
            bif1_ops: bif1_ops.into_boxed_slice(),
            bif2_ops: bif2_ops.into_boxed_slice(),
            compare_branches: compare_branches.into_boxed_slice(),
            record_updates: record_updates.into_boxed_slice(),
            record_update_fields: record_update_fields.into_boxed_slice(),
            map_lookups: map_lookups.into_boxed_slice(),
            map_lookup_keys: map_lookup_keys.into_boxed_slice(),
            map_lookup_sources: map_lookup_sources.into_boxed_slice(),
            map_lookup_dsts: map_lookup_dsts.into_boxed_slice(),
            make_funs: make_funs.into_boxed_slice(),
            fun_env_operands: fun_env_operands.into_boxed_slice(),
        })
    }

    /// Resolve a source-atomic tail pair as (arity, deallocation, target).
    #[inline]
    pub fn call_last(&self, index: usize) -> Option<(u16, u16, u32)> {
        self.call_lasts.get(index).copied()
    }

    /// Borrow the compact instruction slice directly.
    #[must_use]
    #[inline(always)]
    pub fn instructions(&self) -> &[PackedInsn] {
        &self.instructions
    }

    /// Fetch the compact instruction at an original canonical IR offset.
    #[must_use]
    #[inline(always)]
    pub fn instruction(&self, ir_ip: usize) -> Option<PackedInsn> {
        self.instructions.get(ir_ip).copied()
    }

    /// Borrow a process-independent value qualified at this VM's activation.
    /// Compound literal coordinates never enter this pool.
    #[must_use]
    #[inline(always)]
    pub fn immediate(&self, index: usize) -> Option<dreamvm_term::ExecutionWord> {
        self.immediates.get(index).copied()
    }

    /// Read a pre-validated public literal root coordinate in this generation's
    /// `ResidentLiteralArea`.
    #[must_use]
    #[inline(always)]
    pub fn literal_root(&self, index: usize) -> Option<dreamvm_term::PublicLiteralAreaRoot> {
        self.literal_roots.get(index).copied()
    }

    /// Resolve a compiled case key, including its authored default target.
    #[must_use]
    #[inline]
    pub fn select_target(&self, index: usize, key: u64) -> Option<usize> {
        let range = self.select_ranges.get(index)?;
        let start = range.start as usize;
        let cases = self
            .select_cases
            .get(start..start.checked_add(range.len as usize)?)?;
        Some(
            cases
                .binary_search_by_key(&key, |(key, _)| *key)
                .map_or(range.fail, |index| cases[index].1) as usize,
        )
    }

    /// Borrow one tuple instruction's flat, process-independent operand list.
    #[must_use]
    #[inline]
    pub fn tuple_operands(&self, index: usize) -> Option<&[PackedValueSource]> {
        let range = self.tuple_ranges.get(index)?;
        let start = range.start as usize;
        self.tuple_operands
            .get(start..start.checked_add(range.len as usize)?)
    }

    /// Read a compiled tuple guard's arity, pre-minted tag word, and failure IP.
    #[must_use]
    #[inline]
    pub fn tagged_tuple_guard(
        &self,
        index: usize,
    ) -> Option<(u32, dreamvm_term::ExecutionWord, u32)> {
        self.tagged_tuples.get(index).copied()
    }

    /// Borrow the exact authored Y-register list for one clear operation.
    #[must_use]
    #[inline]
    pub fn init_y_regs(&self, start: usize, len: usize) -> Option<&[u16]> {
        self.init_y_regs.get(start..start.checked_add(len)?)
    }

    /// Read a compiled `Bif0` side-table entry.
    #[must_use]
    #[inline]
    pub fn bif0(&self, index: usize) -> Option<PackedBif0> {
        self.bif0_ops.get(index).copied()
    }

    /// Read a compiled `Bif1` / `GcBif1` side-table entry.
    #[must_use]
    #[inline]
    pub fn bif1(&self, index: usize) -> Option<PackedBif1> {
        self.bif1_ops.get(index).copied()
    }

    /// Read a compiled `Bif2` / `GcBif2` side-table entry.
    #[must_use]
    #[inline]
    pub fn bif2(&self, index: usize) -> Option<PackedBif2> {
        self.bif2_ops.get(index).copied()
    }

    /// Read a compiled `CompareBranch` side-table entry.
    #[must_use]
    #[inline]
    pub fn compare_branch(&self, index: usize) -> Option<PackedCompareBranch> {
        self.compare_branches.get(index).copied()
    }

    /// Borrow a compiled `UpdateRecord` descriptor and its `(0-based index, value)` slice.
    #[must_use]
    #[inline]
    pub fn record_update(
        &self,
        index: usize,
    ) -> Option<(PackedRecordUpdate, &[(u32, PackedValueSource)])> {
        let desc = *self.record_updates.get(index)?;
        let start = desc.updates_start as usize;
        let fields = self
            .record_update_fields
            .get(start..start.checked_add(usize::from(desc.updates_len))?)?;
        Some((desc, fields))
    }

    /// Borrow a compiled `MapLookup` descriptor, immediate key slice, and optional destination slice.
    #[must_use]
    #[inline]
    pub fn map_lookup(&self, index: usize) -> Option<PackedMapLookupView<'_>> {
        let desc = *self.map_lookups.get(index)?;
        let len = usize::from(desc.len);
        let keys_start = desc.keys_start as usize;
        let keys = if desc.uses_sources {
            PackedMapLookupKeys::Sources(
                self.map_lookup_sources
                    .get(keys_start..keys_start.checked_add(len)?)?,
            )
        } else {
            PackedMapLookupKeys::Immediates(
                self.map_lookup_keys
                    .get(keys_start..keys_start.checked_add(len)?)?,
            )
        };
        let dsts = if desc.dsts_start == u32::MAX {
            None
        } else {
            let dsts_start = desc.dsts_start as usize;
            Some(
                self.map_lookup_dsts
                    .get(dsts_start..dsts_start.checked_add(len)?)?,
            )
        };
        Some(PackedMapLookupView { desc, keys, dsts })
    }

    /// Borrow a compiled `MakeFun3` descriptor and its captured environment sources.
    #[must_use]
    #[inline]
    pub fn make_fun3(&self, index: usize) -> Option<(PackedMakeFun3, &[PackedValueSource])> {
        let desc = *self.make_funs.get(index)?;
        let start = desc.env_start as usize;
        let env = self
            .fun_env_operands
            .get(start..start.checked_add(usize::from(desc.env_len))?)?;
        Some((desc, env))
    }

    #[inline]
    pub(super) fn nomination_is_refused(
        &self,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
        product: NativeExecutionProduct,
    ) -> bool {
        self.refusal_slot(module, entry_ip, arity)
            .is_some_and(|slot| slot.load(Ordering::Relaxed) & product_bit(product) != 0)
    }

    #[inline]
    pub(super) fn nomination_products_are_refused(
        &self,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
        products: &[NativeExecutionProduct],
    ) -> bool {
        let mut mask = 0;
        for product in products {
            let bit = product_bit(*product);
            if bit == 0 {
                return false;
            }
            mask |= bit;
        }
        mask == 0
            || self
                .refusal_slot(module, entry_ip, arity)
                .is_some_and(|slot| slot.load(Ordering::Relaxed) & mask == mask)
    }

    pub(super) fn record_nomination_refusal(
        &self,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
        product: NativeExecutionProduct,
    ) {
        if let Some(slot) = self.refusal_slot(module, entry_ip, arity) {
            slot.fetch_or(product_bit(product), Ordering::Relaxed);
        }
    }

    #[inline]
    pub(super) fn function_slot_index(
        &self,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
    ) -> Option<usize> {
        let index = self.instructions.get(entry_ip)?.function_index()?;
        let function = module.functions.get(index)?;
        if function.arity != arity {
            return None;
        }
        Some(index)
    }

    #[inline]
    fn refusal_slot(&self, module: &DreamModule, entry_ip: usize, arity: u32) -> Option<&AtomicU8> {
        let index = self.function_slot_index(module, entry_ip, arity)?;
        self.nomination_refusals.get(index)
    }
}

fn immediate_value(
    module: &DreamModule,
    atoms: &[dreamvm_term::AtomIndex],
    literals: &dreamvm_term::ActivatedModuleLiteralCohort,
    value: &ModuleValue,
) -> Option<dreamvm_term::ExecutionWord> {
    let proof = dreamvm_term::execution_word_proof();
    match value {
        ModuleValue::Small(value) => proof.small(*value).ok(),
        ModuleValue::Nil => Some(proof.nil()),
        ModuleValue::Atom(locus) => {
            let atom = module.atom_image.project_dense(*locus, atoms)?;
            proof.atom(atom.index()).ok()
        }
        ModuleValue::Image(index) => {
            let role = module
                .literal_image
                .project_dense(*index, literals.roles())?;
            let selected = literals.select_role(role)?;
            matches!(
                selected.with_term_ref(|term| term.tuple_arity()),
                Ok(Ok(Some(0)))
            )
            .then_some(proof.empty_tuple())
        }
    }
}

fn intern_public_literal(
    module: &DreamModule,
    literals: &dreamvm_term::ActivatedModuleLiteralCohort,
    roots: &mut Vec<dreamvm_term::PublicLiteralAreaRoot>,
    indices: &mut HashMap<dreamvm_ir::ModuleTermIndex, u16>,
    value: &ModuleValue,
) -> Result<Option<u16>, ActivatedExecutionModuleBuildRejection> {
    let ModuleValue::Image(index) = value else {
        return Ok(None);
    };
    if let Some(&existing) = indices.get(index) {
        return Ok(Some(existing));
    }
    let Some(role) = module.literal_image.project_dense(*index, literals.roles()) else {
        return Ok(None);
    };
    let Some(root) = literals.public_literal_area_root(role) else {
        return Ok(None);
    };
    let Ok(slot) = u16::try_from(roots.len()) else {
        return Ok(None);
    };
    roots
        .try_reserve(1)
        .map_err(|_| ActivatedExecutionModuleBuildRejection::Allocation)?;
    indices
        .try_reserve(1)
        .map_err(|_| ActivatedExecutionModuleBuildRejection::Allocation)?;
    roots.push(root);
    indices.insert(*index, slot);
    Ok(Some(slot))
}

fn intern_immediate(
    values: &mut Vec<dreamvm_term::ExecutionWord>,
    indices: &mut HashMap<u64, u16>,
    value: dreamvm_term::ExecutionWord,
) -> Result<Option<u16>, ActivatedExecutionModuleBuildRejection> {
    let key = dreamvm_term::execution_word_proof().execution_bits(value);
    if let Some(index) = indices.get(&key) {
        return Ok(Some(*index));
    }
    let Ok(index) = u16::try_from(values.len()) else {
        return Ok(None);
    };
    values
        .try_reserve(1)
        .map_err(|_| ActivatedExecutionModuleBuildRejection::Allocation)?;
    indices
        .try_reserve(1)
        .map_err(|_| ActivatedExecutionModuleBuildRejection::Allocation)?;
    values.push(value);
    indices.insert(key, index);
    Ok(Some(index))
}

fn append_select_range(
    ranges: &mut Vec<SelectRange>,
    cases: &mut Vec<(u64, u32)>,
    fail: u32,
    values: impl ExactSizeIterator<Item = Option<(u64, u32)>>,
) -> Result<Option<u32>, ActivatedExecutionModuleBuildRejection> {
    let allocation = || ActivatedExecutionModuleBuildRejection::Allocation;
    let (Ok(index), Ok(start), Ok(len)) = (
        u32::try_from(ranges.len()),
        u32::try_from(cases.len()),
        u32::try_from(values.len()),
    ) else {
        return Ok(None);
    };
    if start.checked_add(len).is_none() {
        return Ok(None);
    }
    let mut selected = Vec::new();
    selected
        .try_reserve_exact(values.len())
        .map_err(|_| allocation())?;
    for value in values {
        let Some(value) = value else {
            return Ok(None);
        };
        selected.push(value);
    }
    selected.sort_unstable_by_key(|(key, _)| *key);
    // Duplicate authored cases preserve original first-match semantics via IR.
    if selected.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Ok(None);
    }
    ranges.try_reserve(1).map_err(|_| allocation())?;
    cases
        .try_reserve(selected.len())
        .map_err(|_| allocation())?;
    cases.extend_from_slice(&selected);
    ranges.push(SelectRange { start, len, fail });
    Ok(Some(index))
}

#[allow(clippy::too_many_arguments)]
fn compile_value_source(
    module: &DreamModule,
    atoms: &[dreamvm_term::AtomIndex],
    literals: &dreamvm_term::ActivatedModuleLiteralCohort,
    immediates: &mut Vec<dreamvm_term::ExecutionWord>,
    immediate_indices: &mut HashMap<u64, u16>,
    literal_roots: &mut Vec<dreamvm_term::PublicLiteralAreaRoot>,
    literal_root_indices: &mut HashMap<dreamvm_ir::ModuleTermIndex, u16>,
    operand: &Operand,
) -> Result<Option<PackedValueSource>, ActivatedExecutionModuleBuildRejection> {
    Ok(match operand {
        Operand::Register(Register::X(index)) => Some(PackedValueSource::X(*index)),
        Operand::Register(Register::Y(index)) => Some(PackedValueSource::Y(*index)),
        Operand::Literal(value) => match immediate_value(module, atoms, literals, value) {
            Some(word) => intern_immediate(immediates, immediate_indices, word)?
                .map(PackedValueSource::Immediate),
            None => {
                intern_public_literal(module, literals, literal_roots, literal_root_indices, value)?
                    .map(PackedValueSource::Literal)
            }
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn compile_compare_branch(
    module: &DreamModule,
    atoms: &[dreamvm_term::AtomIndex],
    literals: &dreamvm_term::ActivatedModuleLiteralCohort,
    immediates: &mut Vec<dreamvm_term::ExecutionWord>,
    immediate_indices: &mut HashMap<u64, u16>,
    literal_roots: &mut Vec<dreamvm_term::PublicLiteralAreaRoot>,
    literal_root_indices: &mut HashMap<dreamvm_ir::ModuleTermIndex, u16>,
    compare_branches: &mut Vec<PackedCompareBranch>,
    op: PackedCompareOp,
    a: &Operand,
    b: &Operand,
    fail: u32,
) -> Result<PackedInsn, ActivatedExecutionModuleBuildRejection> {
    let left = compile_value_source(
        module,
        atoms,
        literals,
        immediates,
        immediate_indices,
        literal_roots,
        literal_root_indices,
        a,
    )?;
    let right = compile_value_source(
        module,
        atoms,
        literals,
        immediates,
        immediate_indices,
        literal_roots,
        literal_root_indices,
        b,
    )?;
    match (left, right, u16::try_from(compare_branches.len())) {
        (Some(left), Some(right), Ok(index)) => {
            compare_branches
                .try_reserve(1)
                .map_err(|_| ActivatedExecutionModuleBuildRejection::Allocation)?;
            compare_branches.push(PackedCompareBranch {
                op,
                left,
                right,
                fail,
            });
            Ok(PackedInsn::registers(PackedOpcode::CompareBranch, index, 0))
        }
        _ => Ok(PackedInsn::cold()),
    }
}

#[allow(clippy::too_many_arguments)]
fn compile_bif2_fallback(
    module: &DreamModule,
    atoms: &[dreamvm_term::AtomIndex],
    literals: &dreamvm_term::ActivatedModuleLiteralCohort,
    immediates: &mut Vec<dreamvm_term::ExecutionWord>,
    immediate_indices: &mut HashMap<u64, u16>,
    literal_roots: &mut Vec<dreamvm_term::PublicLiteralAreaRoot>,
    literal_root_indices: &mut HashMap<dreamvm_ir::ModuleTermIndex, u16>,
    bif2_ops: &mut Vec<PackedBif2>,
    bif: dreamvm_term::BifRef,
    a: &Operand,
    b: &Operand,
    dst: Register,
    fail: dreamvm_ir::Label,
    live: u32,
    gc_aware: bool,
    target: &impl Fn(&dreamvm_ir::Label) -> Option<u32>,
) -> Result<PackedInsn, ActivatedExecutionModuleBuildRejection> {
    let fail_ip = if fail == dreamvm_ir::Label::NO_FAIL {
        Some(u32::MAX)
    } else {
        target(&fail).filter(|ip| *ip != u32::MAX)
    };
    let left = compile_value_source(
        module,
        atoms,
        literals,
        immediates,
        immediate_indices,
        literal_roots,
        literal_root_indices,
        a,
    )?;
    let right = compile_value_source(
        module,
        atoms,
        literals,
        immediates,
        immediate_indices,
        literal_roots,
        literal_root_indices,
        b,
    )?;
    match (fail_ip, left, right, u16::try_from(bif2_ops.len())) {
        (Some(fail), Some(left), Some(right), Ok(index)) => {
            bif2_ops
                .try_reserve(1)
                .map_err(|_| ActivatedExecutionModuleBuildRejection::Allocation)?;
            bif2_ops.push(PackedBif2 {
                bif,
                left,
                right,
                dst,
                fail,
                live,
                gc_aware,
            });
            Ok(PackedInsn::registers(PackedOpcode::Bif2, index, 0))
        }
        _ => Ok(PackedInsn::cold()),
    }
}
