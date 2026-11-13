//! Compact runtime fetch and immutable function-head coordinates.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

use dreamvm_ir::{DreamModule, Instruction, ModuleValue, Operand, Register};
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
    /// A bounded binary scalar candidate for an ordinary BIF opcode.
    Arithmetic2 = 21,
    /// A bounded binary scalar candidate with its original live-root hint.
    GcArithmetic2 = 22,
    /// Publish a VM-qualified immediate into an X register.
    MoveImmX = 23,
    /// Publish a VM-qualified immediate into a Y register.
    MoveImmY = 24,
    /// Compare two resident immediate registers exactly.
    IsEqExact = 25,
    /// Compare two resident immediate registers for exact inequality.
    IsNeExact = 26,
    /// Compare a resident immediate with one qualified module constant.
    IsEqExactImm = 27,
    /// Compare a resident immediate with a module constant for inequality.
    IsNeExactImm = 28,
    /// Enter an unintercepted local callee with an ordinary return frame.
    Call = 29,
    /// Enter an unintercepted local tail callee.
    CallOnly = 30,
    /// Restore an ordinary same-module return continuation.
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
    /// Build a fitting cons from register or qualified immediate operands.
    PutList = 41,
    /// Build a fitting tuple from a flat compiled operand slice.
    PutTuple = 42,
    /// Test a tuple tag with its original qualified projection.
    IsTaggedTuple = 43,
    /// Swap two already allocated registers.
    Swap = 44,
    /// Attempt the original fitting map writer using its IR operand payload.
    PutMap = 45,
}

/// One process-independent source for a compact construction operand.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum PackedValueSource {
    /// Read one current X register.
    X(u16),
    /// Read one current Y register.
    Y(u16),
    /// Read the generation's qualified immediate pool.
    Immediate(u16),
}

/// An eight-byte runtime instruction. Construction stays in the compiler.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PackedInsn(u64);

impl PackedInsn {
    fn registers(opcode: PackedOpcode, source: u16, destination: u16) -> Self {
        Self(opcode as u64 | (u64::from(source) << 16) | (u64::from(destination) << 32))
    }

    fn fields(opcode: PackedOpcode, fields: [u16; 3], flags: u8) -> Self {
        Self(
            opcode as u64
                | (u64::from(flags) << 8)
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
        let mut instruction =
            Self::register_fields(opcode, [source, Register::X(0), Register::X(0)]);
        instruction.0 |= u64::from(target) << 32;
        instruction
    }

    fn arithmetic(
        opcode: PackedOpcode,
        bif: dreamvm_term::BifRef,
        operands: [&Operand; 2],
        destination: Register,
        live: u32,
    ) -> Option<Self> {
        let bif = u16::try_from(bif.index()).ok()?;
        let live = u8::try_from(live).ok()?;
        let mut flags = 0_u8;
        let mut values = [0_u8; 2];
        for (index, operand) in operands.into_iter().enumerate() {
            values[index] = match operand {
                Operand::Register(Register::X(value)) => u8::try_from(*value).ok()?,
                Operand::Register(Register::Y(value)) => {
                    flags |= 1 << index;
                    u8::try_from(*value).ok()?
                }
                Operand::Literal(value) => match value.as_ref() {
                    ModuleValue::Small(value) => {
                        flags |= 8 << index;
                        i8::try_from(*value).ok()? as u8
                    }
                    _ => return None,
                },
            };
        }
        let destination = match destination {
            Register::X(value) => u8::try_from(value).ok()?,
            Register::Y(value) => {
                flags |= 4;
                u8::try_from(value).ok()?
            }
        };
        Some(Self(
            opcode as u64
                | (u64::from(flags) << 8)
                | (u64::from(values[0]) << 16)
                | (u64::from(values[1]) << 24)
                | (u64::from(destination) << 32)
                | (u64::from(bif) << 40)
                | (u64::from(live) << 56),
        ))
    }

    /// Decode the operation without accessing the portable instruction enum.
    #[must_use]
    #[inline]
    pub fn opcode(self) -> PackedOpcode {
        match self.0 as u8 {
            1 => PackedOpcode::Label,
            2 => PackedOpcode::Line,
            3 => PackedOpcode::MoveXX,
            4 => PackedOpcode::MoveXY,
            5 => PackedOpcode::MoveYX,
            6 => PackedOpcode::MoveYY,
            7 => PackedOpcode::GetList,
            8 => PackedOpcode::GetHd,
            9 => PackedOpcode::GetTl,
            10 => PackedOpcode::GetTupleElement,
            11 => PackedOpcode::IsInteger,
            12 => PackedOpcode::IsNil,
            13 => PackedOpcode::IsAtom,
            14 => PackedOpcode::IsTuple,
            15 => PackedOpcode::IsNonemptyList,
            16 => PackedOpcode::IsList,
            17 => PackedOpcode::IsMap,
            18 => PackedOpcode::IsBinary,
            19 => PackedOpcode::Jump,
            20 => PackedOpcode::Deallocate,
            21 => PackedOpcode::Arithmetic2,
            22 => PackedOpcode::GcArithmetic2,
            23 => PackedOpcode::MoveImmX,
            24 => PackedOpcode::MoveImmY,
            25 => PackedOpcode::IsEqExact,
            26 => PackedOpcode::IsNeExact,
            27 => PackedOpcode::IsEqExactImm,
            28 => PackedOpcode::IsNeExactImm,
            29 => PackedOpcode::Call,
            30 => PackedOpcode::CallOnly,
            31 => PackedOpcode::Return,
            32 => PackedOpcode::Allocate,
            33 => PackedOpcode::AllocateHeap,
            34 => PackedOpcode::TestHeap,
            35 => PackedOpcode::SelectVal,
            36 => PackedOpcode::SelectTupleArity,
            37 => PackedOpcode::TestArity,
            38 => PackedOpcode::Trim,
            39 => PackedOpcode::InitYregs,
            40 => PackedOpcode::IsBoolean,
            41 => PackedOpcode::PutList,
            42 => PackedOpcode::PutTuple,
            43 => PackedOpcode::IsTaggedTuple,
            44 => PackedOpcode::Swap,
            45 => PackedOpcode::PutMap,
            _ => PackedOpcode::ColdIr,
        }
    }

    /// Source register index for a register move.
    #[must_use]
    #[inline]
    pub fn source(self) -> usize {
        usize::from((self.0 >> 16) as u16)
    }

    /// Destination register index for a register move.
    #[must_use]
    #[inline]
    pub fn destination(self) -> usize {
        usize::from((self.0 >> 32) as u16)
    }

    /// Third narrow operand, used for a register or tuple element index.
    #[must_use]
    #[inline]
    pub fn third(self) -> usize {
        (self.0 >> 48) as usize
    }

    /// Pre-resolved branch target in canonical coordinates.
    #[must_use]
    #[inline]
    pub fn target(self) -> usize {
        (self.0 >> 32) as usize
    }

    /// First register, qualified by its compiled X/Y flag.
    #[must_use]
    #[inline]
    pub fn first_register(self) -> Register {
        if self.0 & (1 << 8) == 0 {
            Register::X(self.source() as u16)
        } else {
            Register::Y(self.source() as u16)
        }
    }

    /// Second register, qualified by its compiled X/Y flag.
    #[must_use]
    #[inline]
    pub fn second_register(self) -> Register {
        if self.0 & (2 << 8) == 0 {
            Register::X(self.destination() as u16)
        } else {
            Register::Y(self.destination() as u16)
        }
    }

    /// Third register, qualified by its compiled X/Y flag.
    #[must_use]
    #[inline]
    pub fn third_register(self) -> Register {
        if self.0 & (4 << 8) == 0 {
            Register::X(self.third() as u16)
        } else {
            Register::Y(self.third() as u16)
        }
    }

    /// Decode one of a cons instruction's compiled value sources.
    #[must_use]
    #[inline]
    pub fn cons_source(self, right: bool) -> Option<PackedValueSource> {
        let index = if right {
            self.destination()
        } else {
            self.source()
        } as u16;
        match (self.0 >> (8 + 2 * u32::from(right))) & 3 {
            0 => Some(PackedValueSource::X(index)),
            1 => Some(PackedValueSource::Y(index)),
            2 => Some(PackedValueSource::Immediate(index)),
            _ => None,
        }
    }

    /// Destination register of a cons construction.
    #[must_use]
    #[inline]
    pub fn cons_destination(self) -> Register {
        if self.0 & (16 << 8) == 0 {
            Register::X(self.third() as u16)
        } else {
            Register::Y(self.third() as u16)
        }
    }

    /// Source-atomic provenance compiled for a deallocation.
    #[must_use]
    #[inline]
    pub fn source_atomic(self) -> bool {
        self.0 & (1 << 8) != 0
    }

    /// An encoded small scalar literal; otherwise the operand is a register.
    #[must_use]
    #[inline]
    pub fn arithmetic_literal(self, right: bool) -> Option<i64> {
        let index = u32::from(right);
        (self.0 & (8_u64 << (8 + index)) != 0)
            .then_some(((self.0 >> (16 + index * 8)) as u8 as i8) as i64)
    }

    /// The register source when the scalar operand is not a literal.
    #[must_use]
    #[inline]
    pub fn arithmetic_register(self, right: bool) -> Register {
        let index = u32::from(right);
        let value = u16::from((self.0 >> (16 + index * 8)) as u8);
        if self.0 & (1_u64 << (8 + index)) == 0 {
            Register::X(value)
        } else {
            Register::Y(value)
        }
    }

    /// Original immutable provider handle for a scalar candidate.
    #[must_use]
    #[inline]
    pub fn arithmetic_bif(self) -> dreamvm_term::BifRef {
        dreamvm_term::BifRef::new(u32::from((self.0 >> 40) as u16))
    }

    /// Original destination for a scalar candidate.
    #[must_use]
    #[inline]
    pub fn arithmetic_destination(self) -> Register {
        let value = u16::from((self.0 >> 32) as u8);
        if self.0 & (4 << 8) == 0 {
            Register::X(value)
        } else {
            Register::Y(value)
        }
    }

    /// Original live X prefix for a GC-safe scalar candidate.
    #[must_use]
    #[inline]
    pub fn arithmetic_live(self) -> u32 {
        (self.0 >> 56) as u32
    }

    #[inline]
    fn function_index(self) -> Option<usize> {
        let index = (self.0 >> 16) as u32;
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
    nomination_refusals: Box<[AtomicU8]>,
    immediates: Box<[dreamvm_term::ExecutionWord]>,
    select_ranges: Box<[SelectRange]>,
    select_cases: Box<[(u64, u32)]>,
    init_y_regs: Box<[u16]>,
    tuple_ranges: Box<[OperandRange]>,
    tuple_operands: Box<[PackedValueSource]>,
    tagged_tuples: Box<[(u32, dreamvm_ir::ModuleAtomIndex, u32)]>,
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
        let mut select_ranges = Vec::new();
        let mut select_cases = Vec::new();
        let mut init_y_regs = Vec::new();
        let mut tuple_ranges = Vec::new();
        let mut tuple_operands = Vec::new();
        let mut tagged_tuples = Vec::new();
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
                    PackedInsn(PackedOpcode::Label as u64 | (u64::from(index) << 16))
                }
                Instruction::Line { .. } => PackedInsn(PackedOpcode::Line as u64),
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
                            None => PackedInsn(0),
                        }
                    }
                    None => PackedInsn(0),
                },
                Instruction::IsEqExact { fail, a, b } | Instruction::IsNeExact { fail, a, b } => {
                    let target = (*fail != dreamvm_ir::Label::NO_FAIL)
                        .then(|| target(fail))
                        .flatten()
                        .and_then(|target| u16::try_from(target).ok());
                    match target {
                        None => PackedInsn(0),
                        Some(target) => {
                            let equal = matches!(instruction, Instruction::IsEqExact { .. });
                            match (a, b) {
                                (Operand::Register(left), Operand::Register(right)) => {
                                    PackedInsn::register_fields(
                                        if equal {
                                            PackedOpcode::IsEqExact
                                        } else {
                                            PackedOpcode::IsNeExact
                                        },
                                        [*left, *right, Register::X(target)],
                                    )
                                }
                                (Operand::Register(source), Operand::Literal(value))
                                | (Operand::Literal(value), Operand::Register(source)) => {
                                    match immediate_value(module, atoms, literals, value.as_ref()) {
                                        Some(word) => match intern_immediate(
                                            &mut immediates,
                                            &mut immediate_indices,
                                            word,
                                        )? {
                                            Some(index) => PackedInsn::register_fields(
                                                if equal {
                                                    PackedOpcode::IsEqExactImm
                                                } else {
                                                    PackedOpcode::IsNeExactImm
                                                },
                                                [*source, Register::X(index), Register::X(target)],
                                            ),
                                            None => PackedInsn(0),
                                        },
                                        None => PackedInsn(0),
                                    }
                                }
                                _ => PackedInsn(0),
                            }
                        }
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
                } if u16::try_from(*index).is_ok() => {
                    let mut packed = PackedInsn::register_fields(
                        PackedOpcode::GetTupleElement,
                        [*source, *dst, Register::X(0)],
                    );
                    packed.0 |= u64::from(*index) << 48;
                    packed
                }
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
                        PackedInsn(0)
                    } else {
                        target(fail).map_or(PackedInsn(0), |target| {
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
                    match (u32::try_from(tagged_tuples.len()), target(fail)) {
                        (Ok(index), Some(fail)) => {
                            tagged_tuples.try_reserve(1).map_err(|_| allocation())?;
                            tagged_tuples.push((*arity, *tag, fail));
                            PackedInsn::branch(PackedOpcode::IsTaggedTuple, *source, index)
                        }
                        _ => PackedInsn(0),
                    }
                }
                Instruction::PutList { head, tail, dst } => {
                    let left = compile_value_source(
                        module,
                        atoms,
                        literals,
                        &mut immediates,
                        &mut immediate_indices,
                        head,
                    )?;
                    let right = compile_value_source(
                        module,
                        atoms,
                        literals,
                        &mut immediates,
                        &mut immediate_indices,
                        tail,
                    )?;
                    match (left, right) {
                        (Some(left), Some(right)) => {
                            let encode = |source| match source {
                                PackedValueSource::X(index) => (index, 0_u8),
                                PackedValueSource::Y(index) => (index, 1_u8),
                                PackedValueSource::Immediate(index) => (index, 2_u8),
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
                        _ => PackedInsn(0),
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
                        _ => PackedInsn(0),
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
                            Some((
                                dreamvm_term::execution_word_proof().execution_bits(word),
                                target(label)?,
                            ))
                        }),
                    )?
                    .map_or(PackedInsn(0), |index| {
                        PackedInsn::branch(PackedOpcode::SelectVal, *source, index)
                    }),
                    None => PackedInsn(0),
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
                    .map_or(PackedInsn(0), |index| {
                        PackedInsn::branch(PackedOpcode::SelectTupleArity, *source, index)
                    }),
                    None => PackedInsn(0),
                },
                Instruction::TestArity {
                    src: Operand::Register(source),
                    fail,
                    arity,
                } if *fail != dreamvm_ir::Label::NO_FAIL && u16::try_from(*arity).is_ok() => {
                    target(fail).and_then(|ip| u16::try_from(ip).ok()).map_or(
                        PackedInsn(0),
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
                    .map_or(PackedInsn(0), |fail| {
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
                        _ => PackedInsn(0),
                    }
                }
                Instruction::Call { arity, label } | Instruction::CallOnly { arity, label }
                    if u16::try_from(*arity).is_ok() =>
                {
                    target(label).map_or(PackedInsn(0), |target| {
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
                Instruction::PutMapAssoc { .. } | Instruction::PutMapExact { .. } => {
                    PackedInsn(PackedOpcode::PutMap as u64)
                }
                Instruction::Return => PackedInsn(PackedOpcode::Return as u64),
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
                Instruction::Jump { label } => target(label).map_or(PackedInsn(0), |target| {
                    PackedInsn::branch(PackedOpcode::Jump, Register::X(0), target)
                }),
                Instruction::Deallocate { n } => PackedInsn::fields(
                    PackedOpcode::Deallocate,
                    [*n, 0, 0],
                    u8::from(module.is_source_atomic_tail_call_deallocation(ir_ip)),
                ),
                Instruction::GcBif2 {
                    bif,
                    a,
                    b,
                    dst,
                    live,
                    ..
                } => PackedInsn::arithmetic(PackedOpcode::GcArithmetic2, *bif, [a, b], *dst, *live)
                    .unwrap_or(PackedInsn(0)),
                Instruction::Bif2 { bif, a, b, dst, .. } => {
                    PackedInsn::arithmetic(PackedOpcode::Arithmetic2, *bif, [a, b], *dst, 0)
                        .unwrap_or(PackedInsn(0))
                }
                _ => PackedInsn(PackedOpcode::ColdIr as u64),
            };
            instructions.push(packed);
        }
        let mut nomination_refusals = Vec::new();
        nomination_refusals
            .try_reserve_exact(module.functions.len())
            .map_err(|_| allocation())?;
        nomination_refusals.resize_with(module.functions.len(), || AtomicU8::new(0));
        Ok(Self {
            instructions: instructions.into_boxed_slice(),
            nomination_refusals: nomination_refusals.into_boxed_slice(),
            immediates: immediates.into_boxed_slice(),
            select_ranges: select_ranges.into_boxed_slice(),
            select_cases: select_cases.into_boxed_slice(),
            init_y_regs: init_y_regs.into_boxed_slice(),
            tuple_ranges: tuple_ranges.into_boxed_slice(),
            tuple_operands: tuple_operands.into_boxed_slice(),
            tagged_tuples: tagged_tuples.into_boxed_slice(),
        })
    }

    /// Fetch the compact instruction at an original canonical IR offset.
    #[must_use]
    #[inline]
    pub fn instruction(&self, ir_ip: usize) -> Option<PackedInsn> {
        self.instructions.get(ir_ip).copied()
    }

    /// Borrow a process-independent value qualified at this VM's activation.
    /// Compound literal coordinates never enter this pool.
    #[must_use]
    #[inline]
    pub fn immediate(&self, index: usize) -> Option<dreamvm_term::ExecutionWord> {
        self.immediates.get(index).copied()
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

    /// Read a compiled tuple guard's arity, opaque atom locus and failure IP.
    #[must_use]
    #[inline]
    pub fn tagged_tuple_guard(
        &self,
        index: usize,
    ) -> Option<(u32, dreamvm_ir::ModuleAtomIndex, u32)> {
        self.tagged_tuples.get(index).copied()
    }

    /// Borrow the exact authored Y-register list for one clear operation.
    #[must_use]
    #[inline]
    pub fn init_y_regs(&self, start: usize, len: usize) -> Option<&[u16]> {
        self.init_y_regs.get(start..start.checked_add(len)?)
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
    fn refusal_slot(&self, module: &DreamModule, entry_ip: usize, arity: u32) -> Option<&AtomicU8> {
        let index = self.instructions.get(entry_ip)?.function_index()?;
        let function = module.functions.get(index)?;
        if function.arity != arity {
            return None;
        }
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

fn compile_value_source(
    module: &DreamModule,
    atoms: &[dreamvm_term::AtomIndex],
    literals: &dreamvm_term::ActivatedModuleLiteralCohort,
    immediates: &mut Vec<dreamvm_term::ExecutionWord>,
    indices: &mut HashMap<u64, u16>,
    operand: &Operand,
) -> Result<Option<PackedValueSource>, ActivatedExecutionModuleBuildRejection> {
    Ok(match operand {
        Operand::Register(Register::X(index)) => Some(PackedValueSource::X(*index)),
        Operand::Register(Register::Y(index)) => Some(PackedValueSource::Y(*index)),
        Operand::Literal(value) => match immediate_value(module, atoms, literals, value) {
            Some(word) => {
                intern_immediate(immediates, indices, word)?.map(PackedValueSource::Immediate)
            }
            None => None,
        },
    })
}
