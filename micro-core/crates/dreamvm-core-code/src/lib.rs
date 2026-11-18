#![forbid(unsafe_code)]

//! # `dreamvm-core-code` (Layer 6)
//!
//! 64-bit `Insn(u64)` `BytecodeStream`, compact `Op16` / `Reg16` operand descriptors,
//! inline-cache side-tables (`24 B` `ExportIC`, `24 B` `MapKeyIC`, `16 B` `BifIC`),
//! `SelectVal` / `SelectTupleArity` `JumpTableDesc` (`DenseInt` `O(1)` + `SortedWord`
//! binary search), real OTP 29 `.beam` loader (`beam_loader`) materializing `LitT`
//! directly into `SPACE_LITERAL`, `OriginAlloc<Code>`-accounted `CodeModule`, and
//! transactional `CodeServer` `on_load` staging powered by Rust `1.100.0` `std::mem::DropGuard`.

pub mod beam_loader;

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashMap;
use std::mem::DropGuard;
use std::sync::Arc;

use dreamvm_core_bif::{Bif1Id, Bif2Id, Bif3Id};
use dreamvm_core_heap::{Code, OriginAlloc};
use dreamvm_core_word::{
    HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_KEY_TUPLE, HDR_LOCAL_REF,
    HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_LITERAL, TAG_HEADER,
    TAG_MASK,
};

pub const NUM_X_REGS: usize = 16;
pub const NUM_F_REGS: usize = 16;
pub const WAIT_FOREVER_MS: u32 = u32::MAX;
pub const NO_FAIL_PC: u32 = u32::MAX;
pub const NO_FAIL_PC24: u32 = 0x00FF_FFFF;
pub const CALL_FRAME_BEAM_MARKER: u8 = 0xFF;

// Fault reason codes carried in `TurnOutcome::fault(u32)`.
pub const FAULT_BAD_PC: u32 = 100;
pub const FAULT_BAD_INSN: u32 = 101;
pub const FAULT_BAD_ARITH: u32 = 102;
pub const FAULT_BAD_LITERAL: u32 = 103;
pub const FAULT_BAD_TUPLE_ELEM: u32 = 104;
pub const FAULT_BAD_MAP_GET: u32 = 105;
pub const FAULT_BAD_CALL_FRAME: u32 = 106;
pub const FAULT_BAD_BS_MATCH: u32 = 107;
pub const FAULT_BAD_JUMP_TABLE: u32 = 108;
pub const FAULT_UNCAUGHT_EXCEPTION: u32 = 109;
pub const FAULT_UNIMPLEMENTED_BEAM_OP: u32 = 110;

/// 16-bit register descriptor (`bit 0 == 0` -> `X(idx)`, `bit 0 == 1` -> `Y(idx)`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
#[repr(transparent)]
pub struct Reg16(pub u16);

impl Reg16 {
    #[inline(always)]
    pub const fn x(idx: u16) -> Self {
        Self((idx & 0x7FFF) << 1)
    }

    #[inline(always)]
    pub const fn y(idx: u16) -> Self {
        Self(((idx & 0x7FFF) << 1) | 1)
    }

    #[inline(always)]
    pub const fn is_y(self) -> bool {
        (self.0 & 1) != 0
    }

    #[inline(always)]
    pub const fn index(self) -> usize {
        (self.0 >> 1) as usize
    }
}

/// 16-bit compact operand descriptor (`07-otp29-opcode-lowering-and-crate-apis.md`):
/// `bits 0..2` kind (`00 = XReg`, `01 = YReg`, `10 = SmallImm14`, `11 = LiteralIdx14`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
#[repr(transparent)]
pub struct Op16(pub u16);

impl Op16 {
    pub const KIND_X: u8 = 0b00;
    pub const KIND_Y: u8 = 0b01;
    pub const KIND_SMALL14: u8 = 0b10;
    pub const KIND_LIT14: u8 = 0b11;

    pub const SMALL14_MIN: i64 = -(1 << 13);
    pub const SMALL14_MAX: i64 = (1 << 13) - 1;

    #[inline(always)]
    pub const fn x_reg(idx: u16) -> Self {
        Self((idx & 0x3FFF) << 2)
    }

    #[inline(always)]
    pub const fn y_reg(idx: u16) -> Self {
        Self(((idx & 0x3FFF) << 2) | 0b01)
    }

    #[inline(always)]
    pub const fn small_imm14(val: i16) -> Self {
        Self((((val as u16) & 0x3FFF) << 2) | 0b10)
    }

    #[inline(always)]
    pub const fn literal_idx14(idx: u16) -> Self {
        Self(((idx & 0x3FFF) << 2) | 0b11)
    }

    #[inline(always)]
    pub const fn kind(self) -> u8 {
        (self.0 & 0b11) as u8
    }

    #[inline(always)]
    pub const fn payload_u16(self) -> u16 {
        self.0 >> 2
    }

    #[inline(always)]
    pub const fn as_signed_i14(self) -> i64 {
        ((self.0 as i16) >> 2) as i64
    }
}

/// Type-test discriminant carried in `flags` of `Opcode::BIsType`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum TypeTestKind {
    Integer = 0,
    Float = 1,
    Number = 2,
    Atom = 3,
    Pid = 4,
    Reference = 5,
    Port = 6,
    Nil = 7,
    Binary = 8,
    Bitstr = 9,
    List = 10,
    NonemptyList = 11,
    Tuple = 12,
    Map = 13,
    Boolean = 14,
    Function = 15,
}

impl TypeTestKind {
    #[inline(always)]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Integer),
            1 => Some(Self::Float),
            2 => Some(Self::Number),
            3 => Some(Self::Atom),
            4 => Some(Self::Pid),
            5 => Some(Self::Reference),
            6 => Some(Self::Port),
            7 => Some(Self::Nil),
            8 => Some(Self::Binary),
            9 => Some(Self::Bitstr),
            10 => Some(Self::List),
            11 => Some(Self::NonemptyList),
            12 => Some(Self::Tuple),
            13 => Some(Self::Map),
            14 => Some(Self::Boolean),
            15 => Some(Self::Function),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Opcode {
    // --- Synthetic fast micro-core opcodes (1..=34) ---
    LoadSmall = 1,
    LoadAtom = 2,
    LoadLiteral = 3,
    Move = 4,
    AddSmall = 5,
    SubSmall = 6,
    Jump = 7,
    JumpIfSmallLt = 8,
    JumpIfEq = 9,
    CallLocal = 10,
    Return = 11,
    Cons = 12,
    Tuple2 = 13,
    GetTupleElem = 14,
    MapGetAtomIc = 15,
    MapUpdateExactIc = 16,
    CallBif1 = 17,
    CallBif2 = 18,
    CallBif3 = 19,
    Send = 20,
    RecvPeekOrWait = 21,
    TrapYield = 22,
    RecvMark = 23,
    RecvSet = 24,
    RecvPeekCursorOrWait = 25,
    RecvRemoveCursor = 26,
    RecvNextCursor = 27,
    BsStartMatch = 28,
    BsGetU8 = 29,
    BsGetU16Be = 30,
    BsGetU32Be = 31,
    BsGetBinaryReg = 32,
    BsJumpIfTailZero = 33,
    SelectValJump = 34,

    // --- Lowered OTP 29 `.beam` instructions (`0x40..=0x9F`, 1 `Insn` per PC) ---
    BAllocate = 0x40,
    BDeallocate = 0x41,
    BTrim = 0x42,
    BTestHeap = 0x43,
    BInitYreg = 0x44,
    BMove = 0x45,
    BSwap = 0x46,
    BCall = 0x47,
    BCallOnly = 0x48,
    BCallExt = 0x49,
    BCallExtOnly = 0x4A,
    BReturn = 0x4B,

    BIsType = 0x4C,
    BIsFunction2 = 0x4D,
    BIsLt = 0x4E,
    BIsGe = 0x4F,
    BIsEqExact = 0x50,
    BIsNeExact = 0x51,
    BIsEq = 0x52,
    BIsNe = 0x53,
    BTestArity = 0x54,
    BIsTaggedTuple = 0x55,
    BSelectVal = 0x56,
    BSelectTupleArity = 0x57,

    BPutList = 0x58,
    BGetList = 0x59,
    BGetHd = 0x5A,
    BGetTl = 0x5B,
    BPutTuple2 = 0x5C,
    BPutTuple = 0x5D,
    BGetTupleElem = 0x5E,
    BUpdateRecord = 0x5F,

    BAdd = 0x60,
    BSub = 0x61,
    BMul = 0x62,
    BDiv = 0x63,
    BRem = 0x64,
    BBand = 0x65,
    BBor = 0x66,
    BBxor = 0x67,
    BBsl = 0x68,
    BBsr = 0x69,
    BNeg = 0x6A,
    BBnot = 0x6B,
    BBifCall = 0x6C,

    BFuncInfo = 0x6D,
    BBadmatch = 0x6E,
    BCaseEnd = 0x6F,
    BIfEnd = 0x70,
    BBadrecord = 0x71,
    BTryCaseEnd = 0x72,

    // Closures, maps, exceptions, floats, and actor receive (`0x73..=0x9F`)
    BMakeFun3 = 0x73,
    BCallFun = 0x74,
    BApply = 0x75,
    BPutMapAssoc = 0x76,
    BPutMapExact = 0x77,
    BGetMapElements = 0x78,
    BHasMapFields = 0x79,
    BCatch = 0x7A,
    BCatchEnd = 0x7B,
    BTry = 0x7C,
    BTryEnd = 0x7D,
    BTryCase = 0x7E,
    BRaise = 0x7F,
    BRawRaise = 0x80,
    BBuildStacktrace = 0x81,
    BFconv = 0x82,
    BFload = 0x83,
    BFstore = 0x84,
    BFadd = 0x85,
    BFsub = 0x86,
    BFmul = 0x87,
    BFdiv = 0x88,
    BFnegate = 0x89,
    BBeamSend = 0x8A,
    BLoopRec = 0x8B,
    BLoopRecEnd = 0x8C,
    BRemoveMessage = 0x8D,
    BWait = 0x8E,
    BWaitTimeout = 0x8F,
    BTimeout = 0x90,
    BNop = 0x91,
    BUnimplemented = 0x9F,
}

/// Flat 64-bit bytecode instruction word (`#[repr(transparent)] u64`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct Insn(pub u64);

impl Insn {
    #[inline(always)]
    pub const fn pack(op: Opcode, a: u8, b: u8, c: u8, imm: u32) -> Self {
        Self(
            (op as u64)
                | ((a as u64) << 8)
                | ((b as u64) << 16)
                | ((c as u64) << 24)
                | ((imm as u64) << 32),
        )
    }

    /// Canonical 3-operand 16-bit format (`op:8 | flags:8 | a16:16 | b16:16 | c16:16`).
    #[inline(always)]
    pub const fn pack_rrr(op: Opcode, flags: u8, a16: u16, b16: u16, c16: u16) -> Self {
        Self(
            (op as u64)
                | ((flags as u64) << 8)
                | ((a16 as u64) << 16)
                | ((b16 as u64) << 32)
                | ((c16 as u64) << 48),
        )
    }

    /// Canonical 16-bit + 32-bit immediate format (`op:8 | flags:8 | a16:16 | imm32:32`).
    #[inline(always)]
    pub const fn pack_ri32(op: Opcode, flags: u8, a16: u16, imm32: u32) -> Self {
        Self((op as u64) | ((flags as u64) << 8) | ((a16 as u64) << 16) | ((imm32 as u64) << 32))
    }

    /// Canonical 2-operand 16-bit + 24-bit target PC format (`a16`, `b16`, `pc24`).
    #[inline(always)]
    pub const fn pack_ab_pc24(op: Opcode, a16: u16, b16: u16, pc24: u32) -> Self {
        let hi8 = ((pc24 >> 16) & 0xFF) as u8;
        let lo16 = (pc24 & 0xFFFF) as u16;
        Self::pack_rrr(op, hi8, a16, b16, lo16)
    }

    #[inline(always)]
    pub const fn load_small(dst: u8, val: i32) -> Self {
        Self::pack(Opcode::LoadSmall, dst, 0, 0, val as u32)
    }

    #[inline(always)]
    pub const fn load_atom(dst: u8, atom_idx: u32) -> Self {
        Self::pack(Opcode::LoadAtom, dst, 0, 0, atom_idx)
    }

    #[inline(always)]
    pub const fn load_literal(dst: u8, lit_slot: u32) -> Self {
        Self::pack(Opcode::LoadLiteral, dst, 0, 0, lit_slot)
    }

    #[inline(always)]
    pub const fn mov(dst: u8, src: u8) -> Self {
        Self::pack(Opcode::Move, dst, src, 0, 0)
    }

    #[inline(always)]
    pub const fn add_small(dst: u8, lhs: u8, rhs: u8) -> Self {
        Self::pack(Opcode::AddSmall, dst, lhs, rhs, 0)
    }

    #[inline(always)]
    pub const fn sub_small(dst: u8, lhs: u8, rhs: u8) -> Self {
        Self::pack(Opcode::SubSmall, dst, lhs, rhs, 0)
    }

    #[inline(always)]
    pub const fn jump(target_pc: u32) -> Self {
        Self::pack(Opcode::Jump, 0, 0, 0, target_pc)
    }

    #[inline(always)]
    pub const fn jump_if_small_lt(lhs: u8, rhs: u8, target_pc: u32) -> Self {
        Self::pack(Opcode::JumpIfSmallLt, lhs, rhs, 0, target_pc)
    }

    #[inline(always)]
    pub const fn jump_if_eq(lhs: u8, rhs: u8, target_pc: u32) -> Self {
        Self::pack(Opcode::JumpIfEq, lhs, rhs, 0, target_pc)
    }

    #[inline(always)]
    pub const fn call_local(ret_dst: u8, save_count: u8, target_pc: u32) -> Self {
        Self::pack(Opcode::CallLocal, ret_dst, save_count, 0, target_pc)
    }

    #[inline(always)]
    pub const fn ret(src: u8) -> Self {
        Self::pack(Opcode::Return, src, 0, 0, 0)
    }

    #[inline(always)]
    pub const fn cons(dst: u8, head: u8, tail: u8) -> Self {
        Self::pack(Opcode::Cons, dst, head, tail, 0)
    }

    #[inline(always)]
    pub const fn tuple2(dst: u8, elem1: u8, elem2: u8) -> Self {
        Self::pack(Opcode::Tuple2, dst, elem1, elem2, 0)
    }

    #[inline(always)]
    pub const fn get_tuple_elem(dst: u8, src: u8, index_1based: u8) -> Self {
        Self::pack(Opcode::GetTupleElem, dst, src, index_1based, 0)
    }

    #[inline(always)]
    pub const fn map_get_atom_ic(dst: u8, map_reg: u8, ic_idx: u8, atom_idx: u32) -> Self {
        Self::pack(Opcode::MapGetAtomIc, dst, map_reg, ic_idx, atom_idx)
    }

    #[inline(always)]
    pub const fn map_update_exact_ic(
        dst: u8,
        map_reg: u8,
        val_reg: u8,
        ic_idx: u16,
        atom_idx: u32,
    ) -> Self {
        Self(
            (Opcode::MapUpdateExactIc as u64)
                | (((dst & 0xF) as u64) << 8)
                | (((map_reg & 0xF) as u64) << 12)
                | (((val_reg & 0xF) as u64) << 16)
                | (((ic_idx & 0xFFF) as u64) << 20)
                | ((atom_idx as u64) << 32),
        )
    }

    #[inline(always)]
    pub const fn call_bif1(dst: u8, bif: Bif1Id, arg0: u8) -> Self {
        Self::pack(Opcode::CallBif1, dst, bif as u8, arg0, 0)
    }

    #[inline(always)]
    pub const fn call_bif2(dst: u8, bif: Bif2Id, arg0: u8, arg1: u8) -> Self {
        Self::pack(
            Opcode::CallBif2,
            dst,
            bif as u8,
            (arg0 & 0xF) | ((arg1 & 0xF) << 4),
            0,
        )
    }

    #[inline(always)]
    pub const fn call_bif3(dst: u8, bif: Bif3Id, arg0: u8, arg1: u8, arg2: u8) -> Self {
        Self::pack(
            Opcode::CallBif3,
            dst,
            bif as u8,
            (arg0 & 0xF) | ((arg1 & 0xF) << 4),
            (arg2 & 0xF) as u32,
        )
    }

    #[inline(always)]
    pub const fn send(dst_pid_reg: u8, msg_reg: u8) -> Self {
        Self::pack(Opcode::Send, dst_pid_reg, msg_reg, 0, 0)
    }

    #[inline(always)]
    pub const fn recv_peek_or_wait(dst: u8, timeout_ms: u32) -> Self {
        Self::pack(Opcode::RecvPeekOrWait, dst, 0, 0, timeout_ms)
    }

    #[inline(always)]
    pub const fn trap_yield() -> Self {
        Self::pack(Opcode::TrapYield, 0, 0, 0, 0)
    }

    #[inline(always)]
    pub const fn recv_mark(marker_slot: u8) -> Self {
        Self::pack(Opcode::RecvMark, marker_slot, 0, 0, 0)
    }

    #[inline(always)]
    pub const fn recv_set(marker_slot: u8) -> Self {
        Self::pack(Opcode::RecvSet, marker_slot, 0, 0, 0)
    }

    #[inline(always)]
    pub const fn recv_peek_cursor_or_wait(dst: u8, timeout_ms: u32) -> Self {
        Self::pack(Opcode::RecvPeekCursorOrWait, dst, 0, 0, timeout_ms)
    }

    #[inline(always)]
    pub const fn recv_remove_cursor() -> Self {
        Self::pack(Opcode::RecvRemoveCursor, 0, 0, 0, 0)
    }

    #[inline(always)]
    pub const fn recv_next_cursor(loop_pc: u32) -> Self {
        Self::pack(Opcode::RecvNextCursor, 0, 0, 0, loop_pc)
    }

    #[inline(always)]
    pub const fn bs_start_match(dst_mctx: u8, src_bin: u8) -> Self {
        Self::pack(Opcode::BsStartMatch, dst_mctx, src_bin, 0, 0)
    }

    #[inline(always)]
    pub const fn bs_get_u8(dst: u8, mctx: u8) -> Self {
        Self::pack(Opcode::BsGetU8, dst, mctx, 0, 0)
    }

    #[inline(always)]
    pub const fn bs_get_u16_be(dst: u8, mctx: u8) -> Self {
        Self::pack(Opcode::BsGetU16Be, dst, mctx, 0, 0)
    }

    #[inline(always)]
    pub const fn bs_get_u32_be(dst: u8, mctx: u8) -> Self {
        Self::pack(Opcode::BsGetU32Be, dst, mctx, 0, 0)
    }

    #[inline(always)]
    pub const fn bs_get_binary_reg(dst: u8, mctx: u8, len_reg: u8) -> Self {
        Self::pack(Opcode::BsGetBinaryReg, dst, mctx, len_reg, 0)
    }

    #[inline(always)]
    pub const fn bs_jump_if_tail_zero(mctx: u8, target_pc: u32) -> Self {
        Self::pack(Opcode::BsJumpIfTailZero, mctx, 0, 0, target_pc)
    }

    #[inline(always)]
    pub const fn select_val_jump(src_reg: u8, jump_table_idx: u32) -> Self {
        Self::pack(Opcode::SelectValJump, src_reg, 0, 0, jump_table_idx)
    }

    #[inline(always)]
    pub const fn op_byte(self) -> u8 {
        (self.0 & 0xFF) as u8
    }

    #[inline(always)]
    pub const fn flags_u8(self) -> u8 {
        ((self.0 >> 8) & 0xFF) as u8
    }

    #[inline(always)]
    pub const fn a(self) -> usize {
        ((self.0 >> 8) as usize) & 0xF
    }

    #[inline(always)]
    pub const fn b(self) -> usize {
        ((self.0 >> 16) as usize) & 0xF
    }

    #[inline(always)]
    pub const fn b_u8(self) -> u8 {
        ((self.0 >> 16) & 0xFF) as u8
    }

    #[inline(always)]
    pub const fn c(self) -> usize {
        ((self.0 >> 24) as usize) & 0xF
    }

    #[inline(always)]
    pub const fn c_u8(self) -> u8 {
        ((self.0 >> 24) & 0xFF) as u8
    }

    #[inline(always)]
    pub const fn a16(self) -> u16 {
        ((self.0 >> 16) & 0xFFFF) as u16
    }

    #[inline(always)]
    pub const fn b16(self) -> u16 {
        ((self.0 >> 32) & 0xFFFF) as u16
    }

    #[inline(always)]
    pub const fn c16(self) -> u16 {
        ((self.0 >> 48) & 0xFFFF) as u16
    }

    #[inline(always)]
    pub const fn reg_a16(self) -> Reg16 {
        Reg16(self.a16())
    }

    #[inline(always)]
    pub const fn reg_b16(self) -> Reg16 {
        Reg16(self.b16())
    }

    #[inline(always)]
    pub const fn reg_c16(self) -> Reg16 {
        Reg16(self.c16())
    }

    #[inline(always)]
    pub const fn op_a16(self) -> Op16 {
        Op16(self.a16())
    }

    #[inline(always)]
    pub const fn op_b16(self) -> Op16 {
        Op16(self.b16())
    }

    #[inline(always)]
    pub const fn op_c16(self) -> Op16 {
        Op16(self.c16())
    }

    #[inline(always)]
    pub const fn target_pc24(self) -> u32 {
        (((self.0 >> 8) & 0xFF) << 16 | ((self.0 >> 48) & 0xFFFF)) as u32
    }

    #[inline(always)]
    pub const fn imm_u32(self) -> u32 {
        (self.0 >> 32) as u32
    }

    #[inline(always)]
    pub const fn imm_i32(self) -> i32 {
        (self.0 >> 32) as i32
    }
}

// ============================================================================
// Exact-Size Inline-Cache Side-Tables (`ExportIC` = 24B, `MapKeyIC` = 24B, `BifIC` = 16B)
// ============================================================================

/// 24-byte cross-module export call inline cache (`mfa_packed`, `epoch`, `(mod_id << 32) | entry_pc`).
#[repr(C)]
pub struct ExportIC {
    pub mfa_packed: u64,
    pub cached_epoch: AtomicU64,
    pub target_mod_and_pc: AtomicU64,
}

const _: () = assert!(core::mem::size_of::<ExportIC>() == 24);

impl ExportIC {
    pub const fn new(mfa_packed: u64) -> Self {
        Self {
            mfa_packed,
            cached_epoch: AtomicU64::new(0),
            target_mod_and_pc: AtomicU64::new(0),
        }
    }

    #[inline(always)]
    pub fn probe(&self, current_epoch: u64) -> Option<(u32, u32)> {
        if current_epoch != 0 && self.cached_epoch.load(Ordering::Acquire) == current_epoch {
            let packed = self.target_mod_and_pc.load(Ordering::Relaxed);
            Some(((packed >> 32) as u32, packed as u32))
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn populate(&self, epoch: u64, mod_id: u32, entry_pc: u32) {
        let packed = ((mod_id as u64) << 32) | (entry_pc as u64);
        self.target_mod_and_pc.store(packed, Ordering::Relaxed);
        self.cached_epoch.store(epoch, Ordering::Release);
    }
}

/// 24-byte shared module-level `FlatMap` key inline cache (`atom_idx`, `encoded_ic`, `hits`).
#[repr(C)]
pub struct MapKeyIC {
    pub atom_idx: u64,
    pub encoded_ic: AtomicU64,
    pub hits: AtomicU64,
}

const _: () = assert!(core::mem::size_of::<MapKeyIC>() == 24);

impl MapKeyIC {
    pub const fn new(atom_idx: u32) -> Self {
        Self {
            atom_idx: atom_idx as u64,
            encoded_ic: AtomicU64::new(0),
            hits: AtomicU64::new(0),
        }
    }
}

/// 16-byte direct BIF inline cache (`arity_and_name_hash`, `resolved_bif_table_slot`).
pub const BIF_IC_UNRESOLVED: u64 = u64::MAX;
pub const BIF_IC_NOT_FOUND: u64 = u64::MAX - 1;

#[repr(C)]
pub struct BifIC {
    pub arity_and_name: u64,
    pub resolved_slot: AtomicU64,
}

const _: () = assert!(core::mem::size_of::<BifIC>() == 16);

impl BifIC {
    pub const fn new(arity_and_name: u64) -> Self {
        Self {
            arity_and_name,
            resolved_slot: AtomicU64::new(BIF_IC_UNRESOLVED),
        }
    }

    /// Probes the cached `CoreBifRegistry` slot:
    /// - `None` -> cold unresolved (`BIF_IC_UNRESOLVED`)
    /// - `Some(None)` -> cached negative hit (`BIF_IC_NOT_FOUND`, not in `CoreBifRegistry`)
    /// - `Some(Some(slot))` -> `O(1)` static function pointer slot in `CORE_BIF_TABLE`!
    #[inline(always)]
    pub fn probe_slot(&self) -> Option<Option<usize>> {
        match self.resolved_slot.load(Ordering::Acquire) {
            BIF_IC_UNRESOLVED => None,
            BIF_IC_NOT_FOUND => Some(None),
            slot => Some(Some(slot as usize)),
        }
    }

    #[inline(always)]
    pub fn populate_slot(&self, slot: Option<usize>) {
        let encoded = match slot {
            Some(idx) => idx as u64,
            None => BIF_IC_NOT_FOUND,
        };
        self.resolved_slot.store(encoded, Ordering::Release);
    }
}

// ============================================================================
// Jump Tables & `.beam` Side-Table Descriptors Accounted Under `OriginAlloc<Code>`
// ============================================================================

pub enum JumpTableDesc {
    /// `O(1)` dense small-integer jump table (`select_val` over contiguous integer ranges).
    DenseInt {
        min_val: i64,
        targets: Box<[u32], OriginAlloc<Code>>,
        fail_pc: u32,
    },
    /// `O(log N)` sorted immediate/atom jump table (`select_val` over sparse atoms/integers).
    SortedWord {
        keys: Box<[RawWord], OriginAlloc<Code>>,
        targets: Box<[u32], OriginAlloc<Code>>,
        fail_pc: u32,
    },
    /// Tuple arity dispatch table (`select_tuple_arity`).
    TupleArity {
        arities: Box<[u32], OriginAlloc<Code>>,
        targets: Box<[u32], OriginAlloc<Code>>,
        fail_pc: u32,
    },
}

impl JumpTableDesc {
    pub fn dense_int(min_val: i64, targets_slice: &[u32], fail_pc: u32) -> Self {
        Self::DenseInt {
            min_val,
            targets: alloc_code_slice(targets_slice),
            fail_pc,
        }
    }

    pub fn sorted_word(mut pairs: Vec<(RawWord, u32)>, fail_pc: u32) -> Self {
        pairs.sort_by(|(ka, _), (kb, _)| ka.immediate_key_cmp(*kb));
        let keys: Vec<RawWord> = pairs.iter().map(|(k, _)| *k).collect();
        let targets: Vec<u32> = pairs.iter().map(|(_, t)| *t).collect();
        Self::SortedWord {
            keys: alloc_code_slice(&keys),
            targets: alloc_code_slice(&targets),
            fail_pc,
        }
    }

    pub fn tuple_arity(mut pairs: Vec<(u32, u32)>, fail_pc: u32) -> Self {
        pairs.sort_by_key(|(a, _)| *a);
        let arities: Vec<u32> = pairs.iter().map(|(a, _)| *a).collect();
        let targets: Vec<u32> = pairs.iter().map(|(_, t)| *t).collect();
        Self::TupleArity {
            arities: alloc_code_slice(&arities),
            targets: alloc_code_slice(&targets),
            fail_pc,
        }
    }

    #[inline(always)]
    pub fn resolve(&self, val: RawWord) -> u32 {
        match self {
            Self::DenseInt {
                min_val,
                targets,
                fail_pc,
            } => {
                let Some(v) = val.as_small() else {
                    return *fail_pc;
                };
                if v < *min_val {
                    return *fail_pc;
                }
                let off = (v - *min_val) as usize;
                targets.get(off).copied().unwrap_or(*fail_pc)
            }
            Self::SortedWord {
                keys,
                targets,
                fail_pc,
            } => match keys.binary_search_by(|probe| probe.immediate_key_cmp(val)) {
                Ok(idx) => targets.get(idx).copied().unwrap_or(*fail_pc),
                Err(_) => *fail_pc,
            },
            Self::TupleArity { fail_pc, .. } => *fail_pc,
        }
    }

    #[inline(always)]
    pub fn resolve_tuple_arity(&self, arity: u32) -> u32 {
        match self {
            Self::TupleArity {
                arities,
                targets,
                fail_pc,
            } => match arities.binary_search(&arity) {
                Ok(idx) => targets.get(idx).copied().unwrap_or(*fail_pc),
                Err(_) => *fail_pc,
            },
            Self::DenseInt { fail_pc, .. } | Self::SortedWord { fail_pc, .. } => *fail_pc,
        }
    }
}

/// Maps compile-time `receive` block IDs to actor mailbox marker slots (`0..4`).
pub struct RecvMarkerTable {
    pub slots: Box<[u32], OriginAlloc<Code>>,
}

impl RecvMarkerTable {
    pub fn new(markers: &[u32]) -> Self {
        Self {
            slots: alloc_code_slice(markers),
        }
    }
}

pub(crate) fn alloc_code_slice<T: Copy>(src: &[T]) -> Box<[T], OriginAlloc<Code>> {
    let mut vec: Vec<T, OriginAlloc<Code>> = Vec::with_capacity_in(src.len(), OriginAlloc::new());
    vec.extend_from_slice(src);
    vec.into_boxed_slice()
}

pub(crate) fn alloc_code_vec_with<T>(
    len: usize,
    mut f: impl FnMut(usize) -> T,
) -> Box<[T], OriginAlloc<Code>> {
    let mut vec: Vec<T, OriginAlloc<Code>> = Vec::with_capacity_in(len, OriginAlloc::new());
    for i in 0..len {
        vec.push(f(i));
    }
    vec.into_boxed_slice()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FunctionDesc {
    pub fun_atom: u32,
    pub arity: u8,
    pub is_exported: bool,
    pub func_info_pc: u32,
    pub entry_pc: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtCallDesc {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub arity: u8,
    pub export_ic_idx: u32,
    pub bif_ic_idx: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BifSiteDesc {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub arity: u8,
    pub live: u8,
    pub dst: Reg16,
    pub fail_pc: u32,
    pub args: [Op16; 3],
    pub bif_ic_idx: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaggedTupleDesc {
    pub fail_pc: u32,
    pub arity: u32,
    pub tag_atom: u32,
}

pub struct TupleBuildDesc {
    pub elems: Box<[Op16], OriginAlloc<Code>>,
}

pub struct UpdateRecordDesc {
    pub size: u32,
    pub src: Op16,
    pub updates: Box<[(u32, Op16)], OriginAlloc<Code>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LambdaDesc {
    pub fun_atom: u32,
    pub arity: u8,
    pub num_free: u16,
    pub entry_pc: u32,
    pub index: u32,
    pub old_uniq: u32,
}

pub struct MakeFunDesc {
    pub lambda_idx: u32,
    pub env: Box<[Op16], OriginAlloc<Code>>,
}

pub struct MapOpDesc {
    pub fail_pc: u32,
    pub src: Op16,
    pub live: u8,
    /// Optional pre-interned `SPACE_LITERAL` `KeyTuple` when all keys in `put_map_*` are static literals.
    pub literal_key_tuple: Option<RawWord>,
    /// Pairs of `(key: Op16, val_or_dst: u16, map_key_ic_idx: u32)`.
    /// For `put_map_*`, `val_or_dst` is `Op16(u16)`; for `get_map_elements`, `Reg16(u16)`;
    /// for `has_map_fields`, `0`.
    pub entries: Box<[(Op16, u16, u32)], OriginAlloc<Code>>,
}

/// Saved caller activation record indexing into `BeamHome::saved_words`.
#[derive(Clone, Copy, Debug)]
pub struct CallFrame {
    pub caller_mod_id: u32,
    pub ret_pc: u32,
    pub saved_base: u32,
    pub ret_dst: u8,
    pub saved_count: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum CatchKind {
    LegacyCatch = 0,
    StructuredTry = 1,
}

#[derive(Clone, Copy, Debug)]
pub struct CatchFrame {
    pub kind: CatchKind,
    pub mod_id: u32,
    pub handler_pc: u32,
    pub call_depth: u32,
    pub y_stack_depth: u32,
}

/// Immutable compiled bytecode module with `OriginAlloc<Code>`-accounted instruction stream
/// and side-tables + shared `SPACE_LITERAL` pool.
pub struct CodeModule {
    pub name_atom: u32,
    pub insns: Box<[Insn], OriginAlloc<Code>>,
    pub literal_pool: Arc<[RawWord]>,
    pub root_literals: Box<[RawWord], OriginAlloc<Code>>,
    pub jump_tables: Vec<JumpTableDesc, OriginAlloc<Code>>,
    pub recv_markers: RecvMarkerTable,
    pub export_ics: Box<[ExportIC], OriginAlloc<Code>>,
    pub map_key_ics: Box<[MapKeyIC], OriginAlloc<Code>>,
    pub bif_ics: Box<[BifIC], OriginAlloc<Code>>,
    pub functions: Box<[FunctionDesc], OriginAlloc<Code>>,
    pub exports: HashMap<(u32, u8), u32>,
    pub ext_calls: Box<[ExtCallDesc], OriginAlloc<Code>>,
    pub bif_sites: Box<[BifSiteDesc], OriginAlloc<Code>>,
    pub tagged_tuples: Box<[TaggedTupleDesc], OriginAlloc<Code>>,
    pub tuple_builds: Vec<TupleBuildDesc, OriginAlloc<Code>>,
    pub update_records: Vec<UpdateRecordDesc, OriginAlloc<Code>>,
    pub lambdas: Box<[LambdaDesc], OriginAlloc<Code>>,
    pub make_funs: Vec<MakeFunDesc, OriginAlloc<Code>>,
    pub map_ops: Vec<MapOpDesc, OriginAlloc<Code>>,
    pub ic_count: usize,
}

impl CodeModule {
    pub fn new(
        name_atom: u32,
        insns: &[Insn],
        literal_pool: Arc<[RawWord]>,
        root_literals: &[RawWord],
        ic_count: usize,
    ) -> Self {
        Self::with_tables(
            name_atom,
            insns,
            literal_pool,
            root_literals,
            Vec::new(),
            &[],
            ic_count,
        )
    }

    pub fn with_tables(
        name_atom: u32,
        insns: &[Insn],
        literal_pool: Arc<[RawWord]>,
        root_literals: &[RawWord],
        jump_tables_in: Vec<JumpTableDesc>,
        recv_markers: &[u32],
        ic_count: usize,
    ) -> Self {
        let literal_pool = if literal_pool.is_empty() {
            Arc::from([RawWord::nil()])
        } else {
            literal_pool
        };
        let mut jt: Vec<JumpTableDesc, OriginAlloc<Code>> =
            Vec::with_capacity_in(jump_tables_in.len(), OriginAlloc::new());
        jt.extend(jump_tables_in);
        Self {
            name_atom,
            insns: alloc_code_slice(insns),
            literal_pool,
            root_literals: alloc_code_slice(root_literals),
            jump_tables: jt,
            recv_markers: RecvMarkerTable::new(recv_markers),
            export_ics: alloc_code_vec_with(0, |_| ExportIC::new(0)),
            map_key_ics: alloc_code_vec_with(ic_count, |i| MapKeyIC::new(i as u32)),
            bif_ics: alloc_code_vec_with(0, |_| BifIC::new(0)),
            functions: alloc_code_slice(&[]),
            exports: HashMap::new(),
            ext_calls: alloc_code_slice(&[]),
            bif_sites: alloc_code_slice(&[]),
            tagged_tuples: alloc_code_slice(&[]),
            tuple_builds: Vec::new_in(OriginAlloc::new()),
            update_records: Vec::new_in(OriginAlloc::new()),
            lambdas: alloc_code_slice(&[]),
            make_funs: Vec::new_in(OriginAlloc::new()),
            map_ops: Vec::new_in(OriginAlloc::new()),
            ic_count,
        }
    }

    #[inline]
    pub fn find_export(&self, fun_atom: u32, arity: u8) -> Option<u32> {
        self.exports.get(&(fun_atom, arity)).copied()
    }

    #[inline]
    pub fn find_function(&self, fun_atom: u32, arity: u8) -> Option<&FunctionDesc> {
        self.functions
            .iter()
            .find(|f| f.fun_atom == fun_atom && f.arity == arity)
    }

    pub fn function_containing_pc(&self, pc: u32) -> Option<&FunctionDesc> {
        let mut best: Option<&FunctionDesc> = None;
        for f in &*self.functions {
            if f.func_info_pc <= pc {
                match best {
                    None => best = Some(f),
                    Some(prev) if f.func_info_pc >= prev.func_info_pc => best = Some(f),
                    _ => {}
                }
            }
        }
        best
    }
}

/// Module registry with `O(1)` `mod_id` indexing (`0` `Arc` clones per `ExportIC` call!),
/// epoch-counted hot code swap, and transactional `on_load` staging guarded by
/// Rust `1.100.0` `std::mem::DropGuard`.
pub struct CodeServer {
    epoch: u64,
    active: HashMap<u32, u32>,
    modules_by_id: Vec<Arc<CodeModule>>,
    staged_on_load: HashMap<u32, Arc<CodeModule>>,
    global_lit_words: Vec<RawWord>,
    global_lit_arc: Arc<[RawWord]>,
    pub ets: dreamvm_core_heap::ets::EtsRegistry,
}

impl Default for CodeServer {
    fn default() -> Self {
        Self::new()
    }
}

impl CodeServer {
    pub fn new() -> Self {
        let global_lit_words = vec![RawWord::nil()];
        let global_lit_arc: Arc<[RawWord]> = Arc::from(global_lit_words.as_slice());
        Self {
            epoch: 1,
            active: HashMap::new(),
            modules_by_id: Vec::new(),
            staged_on_load: HashMap::new(),
            global_lit_words,
            global_lit_arc,
            ets: dreamvm_core_heap::ets::EtsRegistry::new(),
        }
    }

    #[inline(always)]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    #[inline(always)]
    pub fn global_literals(&self) -> &Arc<[RawWord]> {
        &self.global_lit_arc
    }

    pub fn get_active(&self, name_atom: u32) -> Option<&Arc<CodeModule>> {
        let &mod_id = self.active.get(&name_atom)?;
        self.modules_by_id.get(mod_id as usize)
    }

    #[inline(always)]
    pub fn get_by_id(&self, mod_id: u32) -> Option<&CodeModule> {
        self.modules_by_id
            .get(mod_id as usize)
            .map(|arc| arc.as_ref())
    }

    #[inline(always)]
    pub fn get_arc_by_id(&self, mod_id: u32) -> Option<&Arc<CodeModule>> {
        self.modules_by_id.get(mod_id as usize)
    }

    #[inline]
    pub fn active_id_of(&self, name_atom: u32) -> Option<u32> {
        self.active.get(&name_atom).copied()
    }

    /// Resolves `(mod_atom, fun_atom, arity)` to `(mod_id, entry_pc)` on `ExportIC` miss.
    pub fn resolve_export(&self, mod_atom: u32, fun_atom: u32, arity: u8) -> Option<(u32, u32)> {
        let &mod_id = self.active.get(&mod_atom)?;
        let module = self.modules_by_id.get(mod_id as usize)?;
        let entry_pc = module.find_export(fun_atom, arity)?;
        Some((mod_id, entry_pc))
    }

    pub fn register_module(&mut self, module: CodeModule) -> Arc<CodeModule> {
        let Ok(arc) = self.load_with_on_load::<core::convert::Infallible>(module, |_| Ok(()));
        arc
    }

    /// Stages `module` into `staged_on_load`, runs `on_load_hook(&module)`, and promotes it
    /// to `active` (bumping `epoch`) ONLY on `Ok(())`. If `on_load_hook` returns `Err` or
    /// unwinds, Rust `1.100.0` `std::mem::DropGuard` automatically purges the staged entry!
    pub fn load_with_on_load<E>(
        &mut self,
        mut module: CodeModule,
        on_load_hook: impl FnOnce(&CodeModule) -> Result<(), E>,
    ) -> Result<Arc<CodeModule>, E> {
        let saved_lit_len = self.global_lit_words.len();
        self.relocate_module_literals(&mut module);

        let name_atom = module.name_atom;
        let arc_mod = Arc::new(module);
        self.staged_on_load.insert(name_atom, Arc::clone(&arc_mod));

        let guard = DropGuard::new(
            (&mut self.staged_on_load, &mut self.global_lit_words),
            move |(staged, lit_words)| {
                staged.remove(&name_atom);
                lit_words.truncate(saved_lit_len);
            },
        );

        on_load_hook(&arc_mod)?;

        let (staged, _) = DropGuard::dismiss(guard);
        staged.remove(&name_atom);
        self.global_lit_arc = Arc::from(self.global_lit_words.as_slice());
        let mod_id = self.modules_by_id.len() as u32;
        self.modules_by_id.push(Arc::clone(&arc_mod));
        self.epoch = self.epoch.wrapping_add(1);
        self.active.insert(name_atom, mod_id);
        Ok(arc_mod)
    }

    fn relocate_module_literals(&mut self, module: &mut CodeModule) {
        if module.literal_pool.len() <= 1 {
            module.literal_pool = Arc::clone(&self.global_lit_arc);
            return;
        }
        // Module's literal pool reserves index `0` as `Nil` and places objects starting at `1`.
        let delta = self.global_lit_words.len() - 1;
        let tail = &module.literal_pool[1..];
        let mut cursor = 0usize;
        while cursor < tail.len() {
            let w0 = tail[cursor];
            if (w0.0 & TAG_MASK) != TAG_HEADER {
                // 2-word `Cons` cell in `SPACE_LITERAL`.
                self.global_lit_words.push(shift_lit_ptr(w0, delta));
                self.global_lit_words
                    .push(shift_lit_ptr(tail[cursor + 1], delta));
                cursor += 2;
            } else {
                let payload = RawWord::header_payload(w0.0);
                let (total, traced_start, traced_end) = match w0.0 & HDR_SUBTAG_MASK {
                    HDR_TUPLE | HDR_KEY_TUPLE => (1 + payload, 1, 1 + payload),
                    HDR_FLATMAP => (2 + payload, 1, 2 + payload),
                    HDR_HEAP_BIN => (1 + payload.div_ceil(8), 0, 0),
                    HDR_REFC_BIN | HDR_FLOAT | HDR_LOCAL_REF => (2, 0, 0),
                    HDR_SUB_BIN => (4, 1, 2),
                    HDR_HAMT_NODE => {
                        let c = RawWord::hamt_child_len(w0.0);
                        (1 + c, 1, 1 + c)
                    }
                    HDR_CLOSURE => (2 + payload, 2, 2 + payload),
                    _ => (1, 0, 0),
                };
                for off in 0..total {
                    let w = tail[cursor + off];
                    if off >= traced_start && off < traced_end {
                        self.global_lit_words.push(shift_lit_ptr(w, delta));
                    } else {
                        self.global_lit_words.push(w);
                    }
                }
                cursor += total;
            }
        }
        for root in module.root_literals.iter_mut() {
            *root = shift_lit_ptr(*root, delta);
        }
        for map_op in module.map_ops.iter_mut() {
            if let Some(kt) = map_op.literal_key_tuple.as_mut() {
                *kt = shift_lit_ptr(*kt, delta);
            }
        }
        module.literal_pool = Arc::from(self.global_lit_words.as_slice());
    }
}

#[inline(always)]
fn shift_lit_ptr(w: RawWord, delta: usize) -> RawWord {
    if w.is_direct_ptr() && w.ptr_space() == SPACE_LITERAL {
        RawWord::direct(w.tag(), SPACE_LITERAL, w.ptr_index() + delta)
    } else {
        w
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_heap::AllocCategory;

    #[test]
    fn code_module_jump_tables_and_drop_guard_on_load_rollback() {
        let dense = JumpTableDesc::dense_int(10, &[100, 101, 102], 999);
        assert_eq!(dense.resolve(RawWord::small(10)), 100);
        assert_eq!(dense.resolve(RawWord::small(12)), 102);
        assert_eq!(dense.resolve(RawWord::small(9)), 999);
        assert_eq!(dense.resolve(RawWord::atom(1)), 999);

        let sorted =
            JumpTableDesc::sorted_word(vec![(RawWord::atom(5), 50), (RawWord::atom(2), 20)], 888);
        assert_eq!(sorted.resolve(RawWord::atom(2)), 20);
        assert_eq!(sorted.resolve(RawWord::atom(5)), 50);
        assert_eq!(sorted.resolve(RawWord::atom(3)), 888);

        let mut server = CodeServer::new();
        let failed_mod = CodeModule::new(
            77,
            &[Insn::load_small(0, 42), Insn::ret(0)],
            Arc::from([RawWord::nil()]),
            &[],
            2,
        );
        let res: Result<_, &'static str> =
            server.load_with_on_load(failed_mod, |_| Err("on_load_aborted"));
        assert!(res.is_err());
        assert!(server.get_active(77).is_none());
        assert!(!server.staged_on_load.contains_key(&77));

        let ok_mod = CodeModule::new(
            77,
            &[Insn::load_small(0, 42), Insn::ret(0)],
            Arc::from([RawWord::nil()]),
            &[],
            2,
        );
        let loaded = server.load_with_on_load::<()>(ok_mod, |_| Ok(())).unwrap();
        assert!(Code::live_bytes() > 0);
        assert_eq!(loaded.insns.len(), 2);
    }
}
