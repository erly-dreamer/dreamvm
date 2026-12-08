#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Internal runtime crate for loading BEAM modules. Applications embed DREAM
//! through the [`dreamvm` SDK](https://docs.rs/dreamvm).
//!
//! The loader translates compiled `.beam` files into instructions for the
//! interpreter and native compiler. The [`CodeServer`] tracks current and old
//! module versions. When a replacement defines an `on_load` callback, the code
//! server waits for it to succeed before exposing the new exports to callers.

/// The OTP release version pinned in the workspace `mise.toml`.
pub const SUPPORTED_OTP_RELEASE: &str = env!("DREAMVM_SUPPORTED_OTP_RELEASE");

/// The Rebar version pinned in the workspace `mise.toml`, or the checked
/// release fallback from `build.rs` when `mise.toml` is unavailable or omits
/// a non-empty `rebar` entry.
pub const MISE_PIN_REBAR: &str = env!("DREAMVM_MISE_PIN_REBAR");

/// The Gleam version pinned in the workspace `mise.toml`, or the checked
/// release fallback from `build.rs` when `mise.toml` is unavailable or omits
/// a non-empty `gleam` entry.
pub const MISE_PIN_GLEAM: &str = env!("DREAMVM_MISE_PIN_GLEAM");

#[cfg(feature = "loader")]
pub mod beam_loader;
pub mod breakpoints;
#[cfg(feature = "loader")]
pub mod bundle;
mod code_op_receipts;
pub mod cpu_topology;
#[cfg(feature = "loader")]
pub mod debug_info;
pub mod debugger;
pub mod eep54;
mod line_breakpoints;
pub mod nif_interception;
pub mod snapshot_codec;
pub mod type_table;
pub use dreamvm_core_bif::{
    AllowedModules, BifVisibilityMask, SandboxPolicy, SandboxPolicyError, SandboxSurface,
};
#[doc(hidden)]
pub use inventory;

pub use eep54::{
    ActualValueInfo, ArgTypeMismatch, CallerFrameDiagnostic, Eep54ExceptionDiagnostic,
    describe_actual_word, diagnose_call_type_mismatch, materialize_eep54_error_info_map,
};
pub use type_table::{
    AdtVariantHint, BehaviourCheckWarning, BoundReverseImport, CallbackEntry, FuncTypeSummary,
    IncompatibleSignatureError, IntBounds, ModuleTypeTable, NO_ADT_TAG, NO_ROOT_LIT_IDX,
    NO_SPEC_TEXT, NO_STRUCT_SHAPE, ParamTypeSummary, SpecTextEntry, StructShapeHint,
    TypeSourceFlags, TypeTagBits, TypedImportContract, UNTYPED_SIG_FINGERPRINT,
    gleam_constructor_to_erlang_atom, gleam_module_to_beam_name,
};
#[cfg(feature = "loader")]
pub use type_table::{
    DRMT_CHUNK_ID, DrmtFunctionEntry, DrmtImportEntry, DrmtTypeDesc, append_drmt_chunk,
    encode_drmt_v1,
};

#[cfg(feature = "loader")]
pub use app_descriptor::{
    AppCallback, AppKeys, AppKeysLoadError, MaxLimit as AppMaxLimit,
    kernel_app_keys_from_code_path, load_app_keys_from_bytes, pack_app_descriptor_etf,
};
#[cfg(feature = "loader")]
pub use application_bundle::{
    APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER, ApplicationBundle, ApplicationBundleError,
    EmbeddedApplication, MAX_APP_RESOURCE_BYTES, MAX_APPLICATION_FILE_BYTES, MAX_APPLICATION_FILES,
    MAX_APPLICATION_TOTAL_BYTES, validate_application_archive, validate_application_identity,
};
#[cfg(feature = "loader")]
pub use archive_entry::MAX_ARCHIVE_ENTRY_BYTES;
#[cfg(feature = "loader")]
pub use artifacts::{
    App, AppResourceError, SysConfig, SysConfigError, VmArgs, VmArgsError, parse_app_resource,
    parse_sys_config, parse_vm_args, vm_args_code_dirs,
};
#[cfg(feature = "loader")]
pub use boot::{ApplyEntry, BootInstruction, KernelProcessEntry};
#[cfg(feature = "loader")]
pub(crate) use bundle::archive_entry;
#[cfg(feature = "loader")]
pub use bundle::{
    app_descriptor, application_bundle, artifacts, boot, code_path, embedded, erts_bindir,
    runtime_bundle,
};
use code_op_receipts::CodeOpReceipts;
pub use code_op_receipts::{
    CodeOpReceipt, CodeOpWait, CodeOpWaitCanceller, CodeOpWatch, SettledCodeOpWatch,
};
#[cfg(feature = "loader")]
pub use code_path::{
    CodePath, CodePathSources, ModuleReadError, ModuleReadErrorKind, ModuleSourceKind,
    OBJFILE_EXTENSION, ResolvedModule,
};
#[cfg(feature = "loader")]
pub use embedded::{
    EMBEDDED_ELIXIR_LIB, EMBEDDED_ELIXIR_ROOT, EMBEDDED_OTP_ROOT, EmbeddedArchive,
    EmbeddedFileMetadata, EmbeddedFileType,
};
#[cfg(feature = "loader")]
pub use erts_bindir::otp_bindir;
#[cfg(feature = "loader")]
pub use runtime_bundle::{
    RuntimeArchiveError, RuntimeBundle, RuntimeBundleError, RuntimeBundleProvenance,
    RuntimeProfile, RuntimeProfileParseError,
};

use core::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::collections::HashMap;
use std::mem::DropGuard;
use std::sync::Arc;

use dreamvm_core_bif::{Bif1Id, Bif2Id, Bif3Id};
use dreamvm_core_heap::literal_pool::{LiteralPool, LiteralSnapshot};
use dreamvm_core_heap::{Code, MaxHeapSize, OriginAlloc};
use dreamvm_core_word::{
    HDR_BIG_INT, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF,
    HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_LITERAL,
    TAG_HEADER, TAG_MASK,
};

/// X registers BEAM code may address (OTP `MAX_REG`, `erl_vm.h`).
pub const MAX_X_REGS: usize = 1024;
/// Largest function arity (OTP `MAX_ARG`, `erl_vm.h`).
pub const MAX_ARG: usize = 255;
/// X registers a synthetic module may touch: its instructions carry `u8` register fields.
pub const SYNTHETIC_X_REGS: u32 = 256;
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
/// An opcode the disassembler recognized but the loader has no lowering for
/// executes as [`Opcode::BUnimplemented`], whose immediate carries the raw
/// OTP opcode number; the loader also logs it. The interpreter and JIT fault
/// with this fixed reason.
pub const FAULT_UNIMPLEMENTED_BEAM_OP: u32 = 110;
pub const FAULT_MAX_HEAP_KILLED: u32 = 111;

/// 16-bit register descriptor (`bit 0 == 0` -> `X(idx)`, `bit 0 == 1` -> `Y(idx)`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
#[repr(transparent)]
pub struct Reg16(pub u16);

impl Reg16 {
    /// Packs an X register. `idx` is masked to 15 bits; the loader rejects
    /// registers at or above [`MAX_X_REGS`] before packing, so a producer must
    /// bound the index the same way.
    #[inline(always)]
    pub const fn x(idx: u16) -> Self {
        Self((idx & 0x7FFF) << 1)
    }

    /// Packs a Y register. `idx` is masked to 15 bits; the loader rejects
    /// registers at or above its `MAX_Y_REGS` bound before packing, so a
    /// producer must bound the index the same way.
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

/// 16-bit compact operand descriptor:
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

    /// Packs a small immediate. Only values in [`Self::SMALL14_MIN`]
    /// ..=[`Self::SMALL14_MAX`] round-trip through [`Self::as_signed_i14`];
    /// other values are masked, so the producer must range-check first (the
    /// loader does before encoding).
    #[inline(always)]
    pub const fn small_imm14(val: i16) -> Self {
        Self((((val as u16) & 0x3FFF) << 2) | 0b10)
    }

    /// Packs a literal-table index. `idx` is masked to 14 bits; the loader
    /// rejects indices at or above `0x4000` (tables exceeding `16,384` entries)
    /// before packing, so a producer must bound `idx < 0x4000` the same way.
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

    // OTP 29 `.beam` zero-`ColdSlot` bit-syntax matching & construction opcodes (`0x92..=0x9C`)
    BBsStartMatch4 = 0x92,
    BBsGetPos = 0x93,
    BBsSetPos = 0x94,
    BBsGetU8 = 0x95,
    BBsGetU16Be = 0x96,
    BBsGetU32Be = 0x97,
    BBsGetBinary = 0x98,
    BBsTestTail = 0x99,
    BBsGeneral = 0x9A,
    BBsCreateBin = 0x9B,
    BBsInitWritable = 0x9C,
    BRecvMarker = 0x9D,
    BNativeRecord = 0x9E,

    BUnimplemented = 0x9F,
    /// An instrumented `debug_line` (`i_debug_line`): `a16` is its live X count.
    /// Unarmed, it skips the breakpoint call after it; armed, it saves the live X
    /// registers in a Y frame and loads `x0..x3` with `M, F, A, Line` for the
    /// `erts_internal:breakpoint/4` call that follows (`beam_bp.c`).
    BDebugLine = 0xA0,
    /// Restores the X registers a [`Opcode::BDebugLine`] saved and drops their Y
    /// frame (`i_line_breakpoint_cleanup`); `a16` is the live X count.
    BDebugLineRestore = 0xA1,
    /// Native runtime line coverage probe (`executable_line`): `flags_u8 != 0` increments
    /// `line_counters[imm_u32]` atomically; `flags_u8 == 0` stores `1`.
    BExecutableLine = 0xA2,
    /// Native runtime function-entry coverage probe injected at `entry_pc` when loaded with
    /// `CoverageMode != None`: `flags_u8 != 0` increments `func_counters[imm_u32]` atomically;
    /// `flags_u8 == 0` stores `1`.
    BCoverageFunc = 0xA3,
}

/// `pc24` sentinel on `BBsStartMatch4` indicating `no_fail` (type-verified bitstring input).
pub const BS_START_PC24_NO_FAIL: u32 = 0xFF_FFFF;
/// `pc24` sentinel on `BBsStartMatch4` indicating `resume` (zero-alloc existing `HDR_MATCH_CTX`).
pub const BS_START_PC24_RESUME: u32 = 0xFF_FFFE;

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
    /// `pc24` is truncated to its low 24 bits: producers must bound resolved PCs
    /// below the reserved sentinel range first (`NO_FAIL_PC24`, and
    /// [`BS_START_PC24_RESUME`] on [`Opcode::BBsStartMatch4`]); the loader does
    /// so before every packing site.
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

    /// First byte operand in the synthetic instruction layout.
    #[inline(always)]
    pub const fn a(self) -> usize {
        self.flags_u8() as usize
    }

    /// Second byte operand in the synthetic instruction layout.
    #[inline(always)]
    pub const fn b(self) -> usize {
        self.b_u8() as usize
    }

    #[inline(always)]
    pub const fn b_u8(self) -> u8 {
        ((self.0 >> 16) & 0xFF) as u8
    }

    /// Third byte operand in the synthetic instruction layout.
    #[inline(always)]
    pub const fn c(self) -> usize {
        self.c_u8() as usize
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

/// Cross-module export call cache shared by the interpreter and native code.
/// The interpreter caches the bytecode destination. Native publication can also
/// cache an ABI-tagged executable entry for that destination.
#[repr(C)]
pub struct ExportIC {
    cached_epoch: AtomicU64,
    target_rx_ptr: AtomicU64,
    target_mod_and_pc: AtomicU64,
}

const _: () = assert!(core::mem::size_of::<ExportIC>() == 24);

impl Default for ExportIC {
    fn default() -> Self {
        Self::new()
    }
}

impl ExportIC {
    /// Byte offsets read by generated native code.
    pub const EPOCH_OFFSET: usize = core::mem::offset_of!(Self, cached_epoch);
    pub const RX_ENTRY_OFFSET: usize = core::mem::offset_of!(Self, target_rx_ptr);
    pub const MOD_AND_PC_OFFSET: usize = core::mem::offset_of!(Self, target_mod_and_pc);

    pub const fn new() -> Self {
        Self {
            cached_epoch: AtomicU64::new(0),
            target_rx_ptr: AtomicU64::new(0),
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

    /// Reads the cached native entry for comparison during publication.
    #[inline]
    pub fn rx_entry(&self) -> u64 {
        self.target_rx_ptr.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn probe_with_rx(&self, current_epoch: u64) -> Option<(u32, u32, u64)> {
        if current_epoch != 0 && self.cached_epoch.load(Ordering::Acquire) == current_epoch {
            let packed = self.target_mod_and_pc.load(Ordering::Relaxed);
            let rx = self.target_rx_ptr.load(Ordering::Acquire);
            Some(((packed >> 32) as u32, packed as u32, rx))
        } else {
            None
        }
    }

    /// Caches a bytecode destination with an empty native entry.
    #[inline(always)]
    pub fn populate(&self, epoch: u64, mod_id: u32, entry_pc: u32) {
        self.populate_with_rx(epoch, mod_id, entry_pc, 0);
    }

    /// Caches the bytecode destination and its native entry for the given epoch.
    ///
    /// # Safety
    /// A nonzero entry must point to executable code for `mod_id` and `entry_pc`
    /// at `epoch`, with the tag for its calling convention. The generation must
    /// retain the executable owner for as long as native code can use the entry.
    pub const POPULATE_WITH_RX: unsafe fn(&Self, u64, u32, u32, u64) = Self::populate_with_rx;

    #[inline(always)]
    fn populate_with_rx(&self, epoch: u64, mod_id: u32, entry_pc: u32, rx_ptr: u64) {
        if epoch != 0 {
            let packed = ((mod_id as u64) << 32) | (entry_pc as u64);
            self.target_mod_and_pc.store(packed, Ordering::Relaxed);
            self.target_rx_ptr.store(rx_ptr, Ordering::Release);
            self.cached_epoch.store(epoch, Ordering::Release);
        }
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

/// Cold initial `resolved_slot` state of [`BifIC`]: no resolution attempt yet.
pub const BIF_IC_UNRESOLVED: u64 = u64::MAX;
/// Cached negative resolution: the name is not in `CoreBifRegistry`.
pub const BIF_IC_NOT_FOUND: u64 = u64::MAX - 1;
/// Cached resolution: the call site resolves to a host NIF interception.
pub const BIF_IC_HOST_INTERCEPT: u64 = u64::MAX - 2;
/// Cached negative resolution: the callee is pure BEAM code with no BIF slot.
pub const BIF_IC_PURE_BEAM: u64 = u64::MAX - 3;

/// 16-byte direct BIF inline cache (`arity_and_name_hash`, `resolved_bif_table_slot`).
///
/// `resolved_slot` holds a `CORE_BIF_TABLE` slot index once resolved positively,
/// one of the `BIF_IC_*` resolution states otherwise, and [`BIF_IC_UNRESOLVED`]
/// until the first call probes it.
#[repr(C)]
pub struct BifIC {
    /// Preserved only for snapshot round-tripping: it is written at
    /// construction, serialized, and never read during call resolution
    /// (resolution reads [`BifSiteDesc`] and [`ExtCallDesc`]). The packed
    /// `module << 32 | function << 8 | arity` layout overlaps for wide atom
    /// ids, so the stored value is not a reliable decoded key.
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
    /// - `Some(None)` -> cached negative hit (`>= BIF_IC_PURE_BEAM`, not in `CoreBifRegistry`)
    /// - `Some(Some(slot))` -> `O(1)` static function pointer slot in `CORE_BIF_TABLE`!
    #[inline(always)]
    pub fn probe_slot(&self) -> Option<Option<usize>> {
        match self.resolved_slot.load(Ordering::Acquire) {
            BIF_IC_UNRESOLVED => None,
            BIF_IC_NOT_FOUND | BIF_IC_HOST_INTERCEPT | BIF_IC_PURE_BEAM => Some(None),
            slot => Some(Some(slot as usize)),
        }
    }

    #[inline(always)]
    pub fn raw_state(&self) -> u64 {
        self.resolved_slot.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn store_raw_state(&self, state: u64) {
        self.resolved_slot.store(state, Ordering::Release);
    }

    #[inline]
    pub fn populate_slot(&self, slot: Option<usize>) {
        let encoded = match slot {
            Some(idx) => idx as u64,
            None => BIF_IC_NOT_FOUND,
        };
        self.resolved_slot.store(encoded, Ordering::Release);
    }

    /// Resets cached negative resolution (`BIF_IC_NOT_FOUND` / `BIF_IC_HOST_INTERCEPT` / `BIF_IC_PURE_BEAM`)
    /// back to `BIF_IC_UNRESOLVED` so newly added dev-reload NIFs resolve on the next call.
    /// The clear is conditional on the observed state, so a positive slot a
    /// concurrent caller publishes between the read and the write is kept.
    #[inline]
    pub fn clear_negative_cache(&self) {
        let mut cur = self.resolved_slot.load(Ordering::Acquire);
        while matches!(
            cur,
            BIF_IC_NOT_FOUND | BIF_IC_HOST_INTERCEPT | BIF_IC_PURE_BEAM
        ) {
            match self.resolved_slot.compare_exchange(
                cur,
                BIF_IC_UNRESOLVED,
                Ordering::Release,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(observed) => cur = observed,
            }
        }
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
    /// Exact-equality (`=:=`) dispatch table when `select_val` contains boxed literal keys
    /// (e.g. `Float` or `BigInt` literals in `SPACE_LITERAL`).
    LinearLiteral {
        keys: Box<[Op16], OriginAlloc<Code>>,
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

    pub fn linear_literal(pairs: &[(Op16, u32)], fail_pc: u32) -> Self {
        let keys: Vec<Op16> = pairs.iter().map(|(k, _)| *k).collect();
        let targets: Vec<u32> = pairs.iter().map(|(_, t)| *t).collect();
        Self::LinearLiteral {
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
                // A `min_val` from outside the TAG_SMALL domain (the public
                // constructor and the snapshot decoder accept a full `i64`)
                // makes the difference overflow; such a value selects nothing.
                let Some(off) = v
                    .checked_sub(*min_val)
                    .and_then(|diff| usize::try_from(diff).ok())
                else {
                    return *fail_pc;
                };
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
            Self::TupleArity { fail_pc, .. } | Self::LinearLiteral { fail_pc, .. } => *fail_pc,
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
            Self::DenseInt { fail_pc, .. }
            | Self::SortedWord { fail_pc, .. }
            | Self::LinearLiteral { fail_pc, .. } => *fail_pc,
        }
    }
}

impl Clone for JumpTableDesc {
    fn clone(&self) -> Self {
        match self {
            Self::DenseInt {
                min_val,
                targets,
                fail_pc,
            } => Self::DenseInt {
                min_val: *min_val,
                targets: alloc_code_slice(targets),
                fail_pc: *fail_pc,
            },
            Self::SortedWord {
                keys,
                targets,
                fail_pc,
            } => Self::SortedWord {
                keys: alloc_code_slice(keys),
                targets: alloc_code_slice(targets),
                fail_pc: *fail_pc,
            },
            Self::TupleArity {
                arities,
                targets,
                fail_pc,
            } => Self::TupleArity {
                arities: alloc_code_slice(arities),
                targets: alloc_code_slice(targets),
                fail_pc: *fail_pc,
            },
            Self::LinearLiteral {
                keys,
                targets,
                fail_pc,
            } => Self::LinearLiteral {
                keys: alloc_code_slice(keys),
                targets: alloc_code_slice(targets),
                fail_pc: *fail_pc,
            },
        }
    }
}

/// Maps compile-time `receive` block IDs to actor mailbox marker slots (`0..4`).
pub struct RecvMarkerTable {
    pub slots: Box<[u32], OriginAlloc<Code>>,
}

impl Clone for RecvMarkerTable {
    fn clone(&self) -> Self {
        Self {
            slots: alloc_code_slice(&self.slots),
        }
    }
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

pub(crate) fn clone_code_box<T: Clone>(src: &[T]) -> Box<[T], OriginAlloc<Code>> {
    let mut vec: Vec<T, OriginAlloc<Code>> = Vec::with_capacity_in(src.len(), OriginAlloc::new());
    for item in src {
        vec.push(item.clone());
    }
    vec.into_boxed_slice()
}

pub(crate) fn clone_code_vec<T: Clone>(src: &[T]) -> Vec<T, OriginAlloc<Code>> {
    let mut vec: Vec<T, OriginAlloc<Code>> = Vec::with_capacity_in(src.len(), OriginAlloc::new());
    for item in src {
        vec.push(item.clone());
    }
    vec
}

/// Moves an already-owned std vector into `OriginAlloc<Code>` final storage.
/// Elements transfer without cloning, so nested leaf buffers are decoded once.
pub(crate) fn into_code_box<T>(src: Vec<T>) -> Box<[T], OriginAlloc<Code>> {
    let mut vec: Vec<T, OriginAlloc<Code>> = Vec::with_capacity_in(src.len(), OriginAlloc::new());
    for item in src {
        vec.push(item);
    }
    vec.into_boxed_slice()
}

/// Immutable bytecode instruction stream shared zero-copy (`Static` `.rodata` or `Arc`-backed
/// `OriginAlloc<Code>`) across host and sandboxed `CoreVm` isolates.
pub enum CodeSlice<T: 'static> {
    Static(&'static [T]),
    Shared(Arc<Box<[T], OriginAlloc<Code>>>),
}

impl<T: 'static> CodeSlice<T> {
    #[inline]
    #[must_use]
    pub const fn from_static(slice: &'static [T]) -> Self {
        Self::Static(slice)
    }

    #[inline]
    #[must_use]
    pub fn from_boxed(boxed: Box<[T], OriginAlloc<Code>>) -> Self {
        Self::Shared(Arc::new(boxed))
    }

    #[inline]
    #[must_use]
    pub fn from_slice(src: &[T]) -> Self
    where
        T: Copy,
    {
        Self::from_boxed(alloc_code_slice(src))
    }

    #[inline(always)]
    #[must_use]
    pub fn as_slice(&self) -> &[T] {
        match self {
            Self::Static(s) => s,
            Self::Shared(b) => b.as_ref().as_ref(),
        }
    }
}

impl<T: 'static> Clone for CodeSlice<T> {
    #[inline]
    fn clone(&self) -> Self {
        match self {
            Self::Static(s) => Self::Static(s),
            Self::Shared(arc) => Self::Shared(Arc::clone(arc)),
        }
    }
}

impl<T: core::fmt::Debug + 'static> core::fmt::Debug for CodeSlice<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl<T: 'static> core::ops::Deref for CodeSlice<T> {
    type Target = [T];

    #[inline(always)]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T: 'static> AsRef<[T]> for CodeSlice<T> {
    #[inline(always)]
    fn as_ref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<'a, T: 'static> IntoIterator for &'a CodeSlice<T> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;

    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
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
pub struct ImportDesc {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub arity: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FunLabelDesc {
    pub fun_atom: u32,
    pub arity: u32,
    pub label: u32,
    /// Resolved first-instruction PC. A [`CodeModule::locals_table`] entry
    /// whose label no `label` instruction defines carries [`NO_FAIL_PC24`]
    /// instead: OTP validates LocT labels only as `label >= 0`, so such an
    /// entry loads and has no PC to publish. `exports_table` entries are
    /// always resolved.
    pub entry_pc: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisasmFunDesc {
    pub fun_atom: u32,
    pub arity: u32,
    pub entry_label: u32,
    pub raw_insn_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtCallDesc {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub arity: u8,
    pub export_ic_idx: u32,
    pub bif_ic_idx: u32,
}

/// Canonical external BIF call recognized at `.beam` load time for inline Cranelift lowering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ExtCallInlineKind {
    #[default]
    None = 0,
    ErlangListAppend2 = 1,
    ListsReverse2 = 2,
}

/// Compact static register type hint extracted from the OTP `.beam` `"Type"` chunk
/// (`Operand::TypedReg`) for source operands of a lowered `Insn`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct RegTypeHint(pub u8);

impl RegTypeHint {
    pub const UNKNOWN: Self = Self(0);
    pub const SMALL_I61: Self = Self(1);
    pub const INTEGER: Self = Self(2);
    pub const FINITE_FLOAT: Self = Self(3);
    pub const NUMBER: Self = Self(4);
    pub const ATOM: Self = Self(5);
    pub const BOOLEAN: Self = Self(6);
    pub const CONS: Self = Self(7);
    pub const NIL: Self = Self(8);
    pub const LIST: Self = Self(9);
    pub const EMPTY_TUPLE: Self = Self(10);
    pub const TUPLE: Self = Self(11);
    pub const MAP: Self = Self(12);
    pub const BINARY: Self = Self(13);
    pub const BITSTRING: Self = Self(14);
    pub const PID: Self = Self(15);
    pub const PORT: Self = Self(16);
    pub const REFERENCE: Self = Self(17);
    pub const FUN: Self = Self(18);
}

/// Per-PC source-operand `"Type"`-chunk hints (`2` bytes per `Insn`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct InsnTypeHints {
    pub a: RegTypeHint,
    pub b: RegTypeHint,
}

const _: () = assert!(core::mem::size_of::<InsnTypeHints>() == 2);

/// Guard or scalar BIF lowered directly in Cranelift SSA without helper callouts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum InlineBifKind {
    #[default]
    None = 0,
    Self0 = 1,
    Node0 = 2,
    Hd1 = 3,
    Tl1 = 4,
    TupleSize1 = 5,
    MapSize1 = 6,
    ByteSize1 = 7,
    BitSize1 = 8,
    Element2 = 9,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BifSiteDesc {
    pub mod_atom: u32,
    pub fun_atom: u32,
    pub arity: u8,
    /// The producer's live-register count for GC, truncated to `u8`
    /// (values the field cannot hold saturate). A consumer that tracks
    /// fewer registers bounds the count to its own tracked window.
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

impl Clone for TupleBuildDesc {
    fn clone(&self) -> Self {
        Self {
            elems: alloc_code_slice(&self.elems),
        }
    }
}

pub struct UpdateRecordDesc {
    /// The declared arity of the source tuple. The compiler proves it and OTP's validator
    /// rejects code that disagrees; a source tuple of any other arity is `{badrecord, Src}`.
    pub size: u32,
    pub src: Op16,
    pub updates: Box<[(u32, Op16)], OriginAlloc<Code>>,
}

impl Clone for UpdateRecordDesc {
    fn clone(&self) -> Self {
        Self {
            size: self.size,
            src: self.src,
            updates: alloc_code_slice(&self.updates),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LambdaDesc {
    pub fun_atom: u32,
    pub arity: u8,
    pub num_free: u16,
    pub entry_pc: u32,
    pub index: u32,
    pub old_index: u32,
    pub old_uniq: u32,
}

/// The lambda table of a module generation that a purge removed. A fun keeps naming its
/// generation after the code is gone, so `fun_info/1`, printing, the external term format
/// and `call_fun` still read its module, `uniq` and lambdas from here.
#[derive(Debug)]
pub struct RetiredLambdas {
    pub module: u32,
    pub md5: [u8; 16],
    pub lambdas: Box<[LambdaDesc]>,
}

/// The defining code of a fun: a loaded generation or the lambdas a purge retained.
pub enum FunCode<'a> {
    Loaded(&'a CodeModule),
    Retired(Arc<RetiredLambdas>),
}

impl FunCode<'_> {
    pub fn module(&self) -> u32 {
        match self {
            Self::Loaded(m) => m.name_atom,
            Self::Retired(r) => r.module,
        }
    }

    pub fn md5(&self) -> [u8; 16] {
        match self {
            Self::Loaded(m) => m.md5,
            Self::Retired(r) => r.md5,
        }
    }

    pub fn lambdas(&self) -> &[LambdaDesc] {
        match self {
            Self::Loaded(m) => &m.lambdas,
            Self::Retired(r) => &r.lambdas,
        }
    }
}

pub struct MakeFunDesc {
    pub lambda_idx: u32,
    pub env: Box<[Op16], OriginAlloc<Code>>,
}

impl Clone for MakeFunDesc {
    fn clone(&self) -> Self {
        Self {
            lambda_idx: self.lambda_idx,
            env: alloc_code_slice(&self.env),
        }
    }
}

pub struct MapOpDesc {
    pub fail_pc: u32,
    pub src: Op16,
    /// Optional pre-interned `SPACE_LITERAL` keys tuple when all keys in `put_map_assoc` are static literals.
    pub literal_key_tuple: Option<RawWord>,
    /// Pairs of `(key: Op16, val_or_dst: u16, map_key_ic_idx: u32)`.
    /// For `put_map_*`, `val_or_dst` is `Op16(u16)`; for `get_map_elements`, `Reg16(u16)`;
    /// for `has_map_fields`, `0`.
    pub entries: Box<[(Op16, u16, u32)], OriginAlloc<Code>>,
}

impl Clone for MapOpDesc {
    fn clone(&self) -> Self {
        Self {
            fail_pc: self.fail_pc,
            src: self.src,
            literal_key_tuple: self.literal_key_tuple,
            entries: alloc_code_slice(&self.entries),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BsBinaryDesc {
    pub fail_pc: u32,
    pub ctx: Op16,
    pub size: Op16,
    pub unit: u8,
    pub size_all: bool,
    pub preserve_pos: bool,
    pub dst: Reg16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BsTailDesc {
    pub fail_pc: u32,
    pub ctx: Op16,
    pub bits: u64,
    pub unit: u32,
    pub exact: bool,
}

pub enum BsGeneralOp {
    Int {
        ctx: Op16,
        size_units: Op16,
        unit: u8,
        signed: bool,
        little: bool,
        dst: Reg16,
    },
    Float {
        ctx: Op16,
        size_units: Op16,
        unit: u8,
        little: bool,
        dst: Reg16,
    },
    Utf8 {
        ctx: Op16,
        dst: Option<Reg16>,
    },
    Utf16 {
        ctx: Op16,
        little: bool,
        dst: Option<Reg16>,
    },
    Utf32 {
        ctx: Op16,
        little: bool,
        dst: Option<Reg16>,
    },
    Skip {
        ctx: Op16,
        size_units: Op16,
        unit: u32,
    },
    EqBits {
        ctx: Op16,
        bits: u64,
        value: i64,
    },
    MatchString {
        ctx: Op16,
        bits: u32,
        bytes: Box<[u8], OriginAlloc<Code>>,
    },
    NeverMatches,
}

pub struct BsGeneralDesc {
    pub fail_pc: u32,
    pub op: BsGeneralOp,
}

impl Clone for BsGeneralOp {
    fn clone(&self) -> Self {
        match self {
            Self::Int {
                ctx,
                size_units,
                unit,
                signed,
                little,
                dst,
            } => Self::Int {
                ctx: *ctx,
                size_units: *size_units,
                unit: *unit,
                signed: *signed,
                little: *little,
                dst: *dst,
            },
            Self::Float {
                ctx,
                size_units,
                unit,
                little,
                dst,
            } => Self::Float {
                ctx: *ctx,
                size_units: *size_units,
                unit: *unit,
                little: *little,
                dst: *dst,
            },
            Self::Utf8 { ctx, dst } => Self::Utf8 {
                ctx: *ctx,
                dst: *dst,
            },
            Self::Utf16 { ctx, little, dst } => Self::Utf16 {
                ctx: *ctx,
                little: *little,
                dst: *dst,
            },
            Self::Utf32 { ctx, little, dst } => Self::Utf32 {
                ctx: *ctx,
                little: *little,
                dst: *dst,
            },
            Self::Skip {
                ctx,
                size_units,
                unit,
            } => Self::Skip {
                ctx: *ctx,
                size_units: *size_units,
                unit: *unit,
            },
            Self::EqBits { ctx, bits, value } => Self::EqBits {
                ctx: *ctx,
                bits: *bits,
                value: *value,
            },
            Self::MatchString { ctx, bits, bytes } => Self::MatchString {
                ctx: *ctx,
                bits: *bits,
                bytes: alloc_code_slice(bytes),
            },
            Self::NeverMatches => Self::NeverMatches,
        }
    }
}

impl Clone for BsGeneralDesc {
    fn clone(&self) -> Self {
        Self {
            fail_pc: self.fail_pc,
            op: self.op.clone(),
        }
    }
}

/// Lowered segment operation for `Opcode::BBsCreateBin`.
pub enum BsCreateSegOp {
    Integer {
        seg: u32,
        flags: u8,
        unit: u16,
        size: Op16,
        value: Op16,
    },
    Float {
        seg: u32,
        flags: u8,
        unit: u16,
        size: Op16,
        value: Op16,
    },
    Utf8 {
        seg: u32,
        value: Op16,
    },
    Utf16 {
        seg: u32,
        flags: u8,
        value: Op16,
    },
    Utf32 {
        seg: u32,
        flags: u8,
        value: Op16,
    },
    Binary {
        seg: u32,
        unit: u16,
        size: Option<Op16>,
        value: Op16,
    },
    String {
        seg: u32,
        bytes: Box<[u8], OriginAlloc<Code>>,
    },
    Append {
        seg: u32,
        unit: u16,
        private: bool,
        value: Op16,
    },
}

impl BsCreateSegOp {
    /// The segment's 1-based number in the source construction, as OTP's
    /// failure cause names it.
    #[must_use]
    pub const fn seg(&self) -> u32 {
        match *self {
            Self::Integer { seg, .. }
            | Self::Float { seg, .. }
            | Self::Utf8 { seg, .. }
            | Self::Utf16 { seg, .. }
            | Self::Utf32 { seg, .. }
            | Self::Binary { seg, .. }
            | Self::String { seg, .. }
            | Self::Append { seg, .. } => seg,
        }
    }
}

pub struct BsCreateBinDesc {
    pub fail_pc: u32,
    pub dst: Reg16,
    pub alloc_words: u32,
    pub segs: Box<[BsCreateSegOp], OriginAlloc<Code>>,
}

impl Clone for BsCreateSegOp {
    fn clone(&self) -> Self {
        match self {
            Self::Integer {
                seg,
                flags,
                unit,
                size,
                value,
            } => Self::Integer {
                seg: *seg,
                flags: *flags,
                unit: *unit,
                size: *size,
                value: *value,
            },
            Self::Float {
                seg,
                flags,
                unit,
                size,
                value,
            } => Self::Float {
                seg: *seg,
                flags: *flags,
                unit: *unit,
                size: *size,
                value: *value,
            },
            Self::Utf8 { seg, value } => Self::Utf8 {
                seg: *seg,
                value: *value,
            },
            Self::Utf16 { seg, flags, value } => Self::Utf16 {
                seg: *seg,
                flags: *flags,
                value: *value,
            },
            Self::Utf32 { seg, flags, value } => Self::Utf32 {
                seg: *seg,
                flags: *flags,
                value: *value,
            },
            Self::Binary {
                seg,
                unit,
                size,
                value,
            } => Self::Binary {
                seg: *seg,
                unit: *unit,
                size: *size,
                value: *value,
            },
            Self::String { seg, bytes } => Self::String {
                seg: *seg,
                bytes: alloc_code_slice(bytes),
            },
            Self::Append {
                seg,
                unit,
                private,
                value,
            } => Self::Append {
                seg: *seg,
                unit: *unit,
                private: *private,
                value: *value,
            },
        }
    }
}

impl Clone for BsCreateBinDesc {
    fn clone(&self) -> Self {
        Self {
            fail_pc: self.fail_pc,
            dst: self.dst,
            alloc_words: self.alloc_words,
            segs: clone_code_box(&self.segs),
        }
    }
}

/// OTP 29 native-record definition decoded from the `"Recs"` chunk.
pub struct RecordDefDesc {
    pub name_atom: u32,
    pub is_exported: bool,
    /// Pre-interned `SPACE_LITERAL` tuple of `field_atom`s in definition order.
    pub keys_lit_word: RawWord,
    /// `(field_atom, default_val: Option<Op16>)` in definition order (`None` = mandatory).
    pub fields: Box<[(u32, Option<Op16>)], OriginAlloc<Code>>,
}

impl Clone for RecordDefDesc {
    fn clone(&self) -> Self {
        Self {
            name_atom: self.name_atom,
            is_exported: self.is_exported,
            keys_lit_word: self.keys_lit_word,
            fields: alloc_code_slice(&self.fields),
        }
    }
}

/// Lowered OTP 29 native-record instruction descriptor (`Opcode::BNativeRecord`).
pub enum NativeRecordOp {
    Put {
        fail_pc: u32,
        id: Op16,
        src: Op16,
        dst: Reg16,
        updates: Box<[(u32, Op16)], OriginAlloc<Code>>,
    },
    GetElements {
        fail_pc: u32,
        src: Op16,
        elems: Box<[(u32, Reg16)], OriginAlloc<Code>>,
    },
    GetField {
        fail_pc: u32,
        src: Op16,
        id: Op16,
        field_atom: u32,
        dst: Reg16,
    },
    IsNativeRecord {
        fail_pc: u32,
        src: Op16,
        target: Option<(u32, u32)>,
    },
    IsAccessible {
        fail_pc: u32,
        src: Op16,
        external_only: bool,
    },
}

impl Clone for NativeRecordOp {
    fn clone(&self) -> Self {
        match self {
            Self::Put {
                fail_pc,
                id,
                src,
                dst,
                updates,
            } => Self::Put {
                fail_pc: *fail_pc,
                id: *id,
                src: *src,
                dst: *dst,
                updates: alloc_code_slice(updates),
            },
            Self::GetElements {
                fail_pc,
                src,
                elems,
            } => Self::GetElements {
                fail_pc: *fail_pc,
                src: *src,
                elems: alloc_code_slice(elems),
            },
            Self::GetField {
                fail_pc,
                src,
                id,
                field_atom,
                dst,
            } => Self::GetField {
                fail_pc: *fail_pc,
                src: *src,
                id: *id,
                field_atom: *field_atom,
                dst: *dst,
            },
            Self::IsNativeRecord {
                fail_pc,
                src,
                target,
            } => Self::IsNativeRecord {
                fail_pc: *fail_pc,
                src: *src,
                target: *target,
            },
            Self::IsAccessible {
                fail_pc,
                src,
                external_only,
            } => Self::IsAccessible {
                fail_pc: *fail_pc,
                src: *src,
                external_only: *external_only,
            },
        }
    }
}

impl NativeRecordOp {
    #[inline]
    pub const fn fail_pc(&self) -> u32 {
        match self {
            Self::Put { fail_pc, .. }
            | Self::GetElements { fail_pc, .. }
            | Self::GetField { fail_pc, .. }
            | Self::IsNativeRecord { fail_pc, .. }
            | Self::IsAccessible { fail_pc, .. } => *fail_pc,
        }
    }
}

pub const JIT_WARMUP_THRESHOLD: u8 = 8;
pub const JIT_STATE_COMPILING: u8 = 9;
pub const JIT_STATE_READY: u8 = 10;
pub const JIT_STATE_REFUSED: u8 = 0xFF;

/// Whole-module compilation claim of a [`CodeModule`]: no one is compiling it.
pub const WHOLE_MODULE_IDLE: u8 = 0;
/// A [`JitClaimToken`] holder is compiling the module.
pub const WHOLE_MODULE_COMPILING: u8 = 1;
/// The module's functions are published one by one, so it is not published as a whole.
pub const WHOLE_MODULE_SPLIT: u8 = 2;
/// The module's native entries are published.
pub const WHOLE_MODULE_READY: u8 = 3;
/// The module stays interpreted: it cannot be compiled, or its published entries
/// were retired.
pub const WHOLE_MODULE_REFUSED: u8 = 4;

/// Source of [`CodeModule::instance_id`].
static NEXT_CODE_MODULE_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_code_module_instance_id() -> u64 {
    NEXT_CODE_MODULE_INSTANCE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Whole-module Cranelift lowering threshold: modules up to this instruction count lower as
/// one multi-entry Cranelift unit so intra-module mutual recursion keeps zero-overhead direct
/// SSA jumps. Larger modules compile per BEAM function on demand with no upper module size cap.
pub const JIT_WHOLE_MODULE_INSN_LIMIT: usize = 512;

/// Single-function safety cap for per-function Cranelift lowering.
pub const JIT_FUNC_INSN_LIMIT: usize = 8_192;

/// Per-function entry hotness weight for functions in large modules (`32` entries reach `256`).
pub const JIT_FUNC_ENTRY_WEIGHT: u32 = 8;

/// Per-function hotness threshold (`JIT_FUNC_ENTRY_WEIGHT` per entry + `1` per loop backedge)
/// for functions in large modules.
pub const JIT_FUNC_WARMUP_HOTNESS: u32 = 256;

/// Compilation unit claimed by [`CodeModule::try_claim_tierup`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitTierClaim {
    WholeModule,
    Function(usize),
}

/// The one claim on compiling a unit of a module, from [`CodeModule::try_claim_tierup`].
///
/// [`Self::finish`] settles it. A token dropped before that, by a cancelled job or an
/// unwinding worker, releases the unit to be claimed again.
#[must_use = "dropping the token releases the claim"]
pub struct JitClaimToken {
    module: Arc<CodeModule>,
    claim: JitTierClaim,
    /// [`CodeModule::jit_epoch`] when claimed.
    epoch: u32,
}

/// What [`CodeModule`]'s `jit_state` lock guards besides the claims, native entries and
/// owner cells, which are only written while holding it.
#[derive(Default)]
struct JitState {
    /// See [`CodeModule::jit_epoch`].
    epoch: u32,
}

/// Keeps published native code and its backing data alive.
pub type NativeOwner = Arc<dyn core::any::Any + Send + Sync>;

/// A function's native entries and the code that owns them, from one publication.
#[derive(Clone, Copy)]
pub struct NativeEntry<'a> {
    /// The dispatcher.
    pub rx: u64,
    /// The function's fast entry, or `0`.
    pub fast_rx: u64,
    pub owner: &'a NativeOwner,
}

impl JitClaimToken {
    #[must_use]
    pub fn module(&self) -> &Arc<CodeModule> {
        &self.module
    }

    #[must_use]
    pub fn claim(&self) -> JitTierClaim {
        self.claim
    }

    /// The epoch to publish the compiled unit with.
    #[must_use]
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Ends the claim for good: the unit keeps the native code it or another compiler
    /// published, and one left without any is never claimed again.
    pub fn finish(self) {
        self.settle(WHOLE_MODULE_REFUSED, JIT_STATE_REFUSED);
        // `Drop` finds the claim settled and leaves it.
    }

    /// Moves a claim that is still in flight to its given state.
    fn settle(&self, whole_module: u8, function: u8) {
        let module = &self.module;
        let state = module.lock_jit_state();
        if state.epoch != self.epoch {
            return;
        }
        let (cell, in_flight, settled) = match self.claim {
            JitTierClaim::WholeModule => (
                &module.whole_module_claim,
                WHOLE_MODULE_COMPILING,
                whole_module,
            ),
            JitTierClaim::Function(idx) => (
                &module.func_jit_slots[idx].state,
                JIT_STATE_COMPILING,
                function,
            ),
        };
        if cell.load(Ordering::Acquire) == in_flight {
            cell.store(settled, Ordering::Release);
        }
    }
}

impl Drop for JitClaimToken {
    fn drop(&mut self) {
        self.settle(WHOLE_MODULE_IDLE, JIT_WARMUP_THRESHOLD);
    }
}

/// Lock-free per-function JIT warmup and tier-up slot: one slot per function of
/// a module, indexed alongside the function directory and its fast-entry table.
/// A scheduler thread warms `state` toward the claim threshold
/// [`JIT_FUNC_WARMUP_HOTNESS`], a tier-up claims the function
/// ([`JitTierClaim`]), and publication stores the RX entry.
#[repr(C)]
pub struct FuncJitSlot {
    /// `0..=7`: small-module warmup count; `8`: ready to claim; `9`: compiling; `10`: RX ready; `0xFF`: refused.
    state: AtomicU8,
    /// Cached sort order of the module's function directory, kept on slot `0`
    /// (`0`: unchecked, `1`: sorted by both `func_info_pc` and `entry_pc`, `2`:
    /// unsorted), populated on the first directory lookup.
    sorted_cache: AtomicU8,
    _pad: [u8; 2],
    /// Per-function hotness counter (entries + loop backedges) for per-function tier-up.
    hotness: AtomicU32,
    /// Non-zero native RX entry address once `state == JIT_STATE_READY` (`10`).
    rx_entry_ptr: AtomicU64,
}

const _: () = assert!(core::mem::size_of::<FuncJitSlot>() == 16);

impl Default for FuncJitSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl FuncJitSlot {
    /// Byte offset of the RX entry in the native slot layout.
    pub const RX_ENTRY_OFFSET: usize = core::mem::offset_of!(Self, rx_entry_ptr);

    #[inline]
    pub fn state(&self, order: Ordering) -> u8 {
        self.state.load(order)
    }

    #[inline]
    pub fn hotness(&self, order: Ordering) -> u32 {
        self.hotness.load(order)
    }

    #[inline]
    pub fn rx_entry(&self, order: Ordering) -> u64 {
        self.rx_entry_ptr.load(order)
    }

    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            sorted_cache: AtomicU8::new(0),
            _pad: [0; 2],
            hotness: AtomicU32::new(0),
            rx_entry_ptr: AtomicU64::new(0),
        }
    }
}

/// Saved caller activation record indexing into `BeamHome::saved_words`.
#[repr(C)]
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

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CatchFrame {
    pub kind: CatchKind,
    pub mod_id: u32,
    pub handler_pc: u32,
    pub call_depth: u32,
    pub y_stack_depth: u32,
}

/// Atomic invalidation counter shared by the code server's module generations.
///
/// The generation index stores zero where a module has no current code or only
/// a pending load, so every published generation carries a nonzero epoch and a
/// stale cached epoch stops matching after a delete or reload
/// (delete-and-reinstall bumps the counter for each transition).
/// [`ModuleEpoch::default`] starts at `1`, [`ModuleEpoch::new`] accepts any
/// start, and [`ModuleEpoch::bump`] never returns zero: a `u64` wrap skips it.
/// The practical assumption is that the counter never wraps within a VM's
/// lifetime; a wrap would reuse values but keep the zero sentinel intact.
pub struct ModuleEpoch {
    counter: AtomicU64,
}

impl Default for ModuleEpoch {
    fn default() -> Self {
        Self::new(1)
    }
}

impl ModuleEpoch {
    pub const fn new(initial: u64) -> Self {
        Self {
            counter: AtomicU64::new(initial),
        }
    }

    #[inline(always)]
    pub fn get(&self) -> u64 {
        self.counter.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn bump(&self) -> u64 {
        let next = |epoch: u64| epoch.wrapping_add(1).max(1);
        let previous = self
            .counter
            .update(Ordering::AcqRel, Ordering::Acquire, next);
        next(previous)
    }
}

pub const MODULE_FLAG_ON_LOAD_PENDING: u8 = 1 << 0;
pub const MODULE_FLAG_OLD_GEN: u8 = 1 << 1;
/// Set once `erlang:load_nif/2` commits a NIF library to this exact module instance
/// (`erl_nif.c` `this_mi->nif`).
pub const MODULE_FLAG_NIF_LOADED: u8 = 1 << 2;
pub use dreamvm_core_word::CLOSURE_FLAG_HAS_MOD_ID;
/// High-32-bit tag in `TurnOutcome::TRAP` `payload` indicating an external caller parked
/// awaiting initial `on_load` completion for `mod_atom` (`payload as u32`).
pub const TRAP_ON_LOAD_MAGIC: u32 = 0x4F4E_4C44;
/// High-32-bit tag in `TurnOutcome::TRAP` `payload` requesting lazy `.beam` autoloading
/// for `mod_atom` (`payload as u32`).
pub const TRAP_AUTOLOAD_MAGIC: u32 = 0x4155_544F;
/// High-32-bit tag in `TurnOutcome::TRAP` `payload` requesting VM halt (`(payload as u32) as i32`).
pub const TRAP_HALT_MAGIC: u32 = 0x4841_4C54;
/// High-32-bit tag in `TurnOutcome::TRAP` `payload` committing a staged `code:load_binary/3`
/// or `erlang:load_module/2` `.beam` payload for `mod_atom` (`payload as u32`).
pub const TRAP_LOAD_BINARY_MAGIC: u32 = 0x4C42_494E;
/// High-32-bit tag in `TurnOutcome::TRAP` `payload` indicating an actor with `DEBUG_BREAK`
/// hit an armed CoW line breakpoint at `line` (`payload as u32`).
pub const TRAP_COW_DEBUG_BREAK_MAGIC: u32 = 0x4442_4742;

#[inline(always)]
pub const fn pack_on_load_trap_payload(mod_atom: u32) -> u64 {
    ((TRAP_ON_LOAD_MAGIC as u64) << 32) | (mod_atom as u64)
}

#[inline(always)]
pub const fn unpack_on_load_trap_payload(payload: u64) -> Option<u32> {
    if (payload >> 32) as u32 == TRAP_ON_LOAD_MAGIC {
        Some(payload as u32)
    } else {
        None
    }
}

#[inline(always)]
pub const fn pack_autoload_trap_payload(mod_atom: u32) -> u64 {
    ((TRAP_AUTOLOAD_MAGIC as u64) << 32) | (mod_atom as u64)
}

#[inline(always)]
pub const fn unpack_autoload_trap_payload(payload: u64) -> Option<u32> {
    if (payload >> 32) as u32 == TRAP_AUTOLOAD_MAGIC {
        Some(payload as u32)
    } else {
        None
    }
}

/// BIFs the scheduler kernel evaluates whose `.beam` bodies are only
/// `nif_error` stubs. Their entries call the export, as OTP's loader makes a BIF
/// stub's code the BIF, so a local call from the same module reaches the BIF:
/// `erts_internal:breakpoint/4` calls `notify_breakpoint_hit/3` that way.
/// This also covers DREAM's `dreamvm_debug` extensions.
#[must_use]
pub fn is_kernel_bif_stub(module: &str, function: &str, arity: u8) -> bool {
    matches!(
        (module, function, arity),
        ("erts_internal", "notify_breakpoint_hit", 3)
            | ("erl_debugger", "supported", 0)
            | ("erl_debugger", "instrumentations", 0)
            | ("erl_debugger", "toggle_instrumentations", 1)
            | ("erl_debugger", "register", 1)
            | ("erl_debugger", "unregister", 2)
            | ("erl_debugger", "whereis", 0)
            | ("erl_debugger", "breakpoint", 3)
            | ("erl_debugger", "breakpoints", 1 | 3)
            | ("erl_debugger", "xregs_count", 1)
            | ("erl_debugger", "peek_xreg", 3)
            | ("erl_debugger", "stack_frames", 2)
            | ("erl_debugger", "peek_stack_frame_slot", 4)
            | ("erl_ddll", "loaded_drivers", 0)
            | ("erl_ddll", "info", 2)
            | ("erl_ddll", "try_load", 3)
            | ("erl_ddll", "try_unload", 2)
            | ("erl_ddll", "monitor", 2)
            | ("erl_ddll", "demonitor", 1)
            | ("erl_ddll", "format_error_int", 1)
            | ("dreamvm_debug", "shadow_stack", 1 | 2)
            | ("dreamvm_debug", "arm_break", 2)
            | ("dreamvm_debug", "breakpoint", 3)
            | ("dreamvm_debug", "breakpoints", 1)
            | ("dreamvm_debug", "freeze", 2 | 3)
            | ("dreamvm_debug", "thaw", 1)
            | ("dreamvm_debug", "guardrails", 0)
    )
}

/// OTP modules from `erts/preloaded/ebin` that the emulator loads before `init`
/// starts and `code:is_loaded/1` reports as `{file, preloaded}`.
/// DREAM uses this list at bootstrap and returns it in this order from
/// DREAM's `erlang:pre_loaded/0`. OTP derives its order from the platform's
/// preloaded module list.
pub const OTP_PRELOADED_MODULES: &[&str] = &[
    "persistent_term",
    "counters",
    "atomics",
    "erts_dirty_process_signal_handler",
    "erts_trace_cleaner",
    "erts_literal_area_collector",
    "erl_tracer",
    "erts_internal",
    "erlang",
    "erl_prim_loader",
    "prim_zip",
    "prim_net",
    "prim_socket",
    "socket_registry",
    "zlib",
    "prim_file",
    "prim_inet",
    "prim_eval",
    "prim_buffer",
    "init",
    "erl_init",
    "erts_code_purger",
];

#[inline(always)]
pub const fn pack_halt_trap_payload(status: i32) -> u64 {
    ((TRAP_HALT_MAGIC as u64) << 32) | ((status as u32) as u64)
}

#[inline(always)]
pub const fn unpack_halt_trap_payload(payload: u64) -> Option<i32> {
    if (payload >> 32) as u32 == TRAP_HALT_MAGIC {
        Some((payload as u32) as i32)
    } else {
        None
    }
}

#[inline(always)]
pub const fn pack_load_binary_trap_payload(mod_atom: u32) -> u64 {
    ((TRAP_LOAD_BINARY_MAGIC as u64) << 32) | (mod_atom as u64)
}

#[inline(always)]
pub const fn unpack_load_binary_trap_payload(payload: u64) -> Option<u32> {
    if (payload >> 32) as u32 == TRAP_LOAD_BINARY_MAGIC {
        Some(payload as u32)
    } else {
        None
    }
}

#[inline(always)]
pub const fn pack_cow_debug_break_trap_payload(line: u32) -> u64 {
    ((TRAP_COW_DEBUG_BREAK_MAGIC as u64) << 32) | (line as u64)
}

#[inline(always)]
pub const fn unpack_cow_debug_break_trap_payload(payload: u64) -> Option<u32> {
    if (payload >> 32) as u32 == TRAP_COW_DEBUG_BREAK_MAGIC {
        Some(payload as u32)
    } else {
        None
    }
}

/// Callback invoked between scheduler turns to resolve raw `.beam` bytes for `mod_name`,
/// consulting any runtime-added `dynamic_paths` first, then the VM's configured `CodePath`
/// (including Stored/Deflated embedded OTP & Elixir ZIP archives). It returns the bytes and
/// their lookup path. A `None` result means the source supplied no usable image,
/// including when a host read fails.
pub type BeamAutoloadFn = Arc<dyn Fn(&str, &[String]) -> Option<(Vec<u8>, String)> + Send + Sync>;

/// Callback invoked by `dreamvm_user_io:host_write/2` (`is_stderr: bool`, `bytes: &[u8]`).
pub type HostWriteFn = Arc<dyn Fn(bool, &[u8]) -> std::io::Result<()> + Send + Sync>;

/// Optional virtual-filesystem reader for embedded OTP/Elixir archives (`/__dream_embedded_*__`).
/// A `None` result means the reader supplied no bytes, including after a lookup or read failure.
pub type VirtualReadFn = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// Optional virtual-filesystem metadata lookup returning `(size_bytes, is_dir, unix_mode)`.
pub type VirtualStatFn = Arc<dyn Fn(&str) -> Option<(u64, bool, u32)> + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CodeGen {
    Current,
    Old,
    PendingOnLoad,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CodeLoadError {
    /// Cannot load or delete module because an unpurged `old` generation already exists.
    NotPurged,
    /// Another `on_load` transaction is already in progress for this module.
    OnLoadAlreadyPending,
    /// No `pending` `on_load` module was staged for `commit_on_load`.
    NoPendingOnLoad,
    /// [`PreparedCode`] that an earlier `erlang:finish_loading/1` installed.
    AlreadyLoaded,
    /// Strict hot-reload signature check rejected an export signature incompatible with a live caller.
    IncompatibleSignature(type_table::IncompatibleSignatureError),
}

/// A generation change a running process requests from the code coordinator, which
/// serializes it with module loads as ERTS's code-load permission does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StagedCodeOp {
    /// `erlang:delete_module/1`.
    Delete {
        module: u32,
        receipt: CodeOpReceiptKey,
    },
    /// One step of removing `module`'s old generation.
    Purge {
        module: u32,
        receipt: CodeOpReceiptKey,
        step: PurgeStep,
    },
    /// `erlang:finish_after_on_load(Module, Keep)`: make the image staged by
    /// `finish_loading/1` current (`keep`) or discard it, once its `on_load` ran.
    FinishOnLoad {
        module: u32,
        receipt: CodeOpReceiptKey,
        /// The pending generation the caller saw, the only one this may finish.
        expected_gen: u32,
        keep: bool,
    },
}

/// The purge step a [`StagedCodeOp::Purge`] asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PurgeStep {
    /// `erts_internal:purge_module(Module, prepare)`: closes the old generation to new
    /// callers and answers once every scheduler sees that.
    Prepare,
    /// `purge_module(Module, abort)`: reopens the prepared generation.
    Abort,
    /// `purge_module(Module, complete)`: removes the prepared generation.
    Complete,
    /// A Rust loader's purge, all steps in one: removes the old generation unless a
    /// process still uses it.
    Soft,
}

/// A load queued for the code coordinator.
pub enum StagedBinaryLoad {
    /// `code:load_binary/3`, `erlang:load_module/2`, or a load from Rust. The coordinator
    /// purges old code in the way and runs the image's `on_load` function.
    Image {
        module: u32,
        image: StagedImage,
        /// The receipt the caller waits for, when one does.
        receipt: Option<CodeOpReceiptKey>,
    },
    /// `erlang:finish_loading/1`, which [`CodeServer::finish_loading`] performs.
    Prepared {
        code: Vec<Arc<PreparedCode>>,
        receipt: CodeOpReceiptKey,
    },
}

/// What `code:load_binary/3` was told about where a module's code came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadOrigin {
    /// A file name.
    File(String),
    /// An atom that names no file, such as `cover_compiled`.
    Marker(u32),
    /// A proper list of integers that is no string, such as `[-1]` or `[1114112]`.
    /// `code:load_binary/3` keeps any such list as given.
    IntList(Vec<dreamvm_core_heap::bigint::BigInt>),
}

/// The image of a [`StagedBinaryLoad::Image`].
pub enum StagedImage {
    Bytes(Vec<u8>),
    /// A module its caller already decoded. The coordinator decodes it again if the VM's
    /// [`CodeServer::load_options`] change before it is installed.
    #[cfg(feature = "loader")]
    DecodedFrom(Box<CodeModule>, ImageSource),
}

/// What a module was decoded from.
#[cfg(feature = "loader")]
pub struct ImageSource {
    pub bytes: Vec<u8>,
    pub options: beam_loader::LoadOptions,
}

/// `erlang:prepare_loading/2`'s prepared code (OTP's magic binary, `beam_load.c`): a module
/// decoded once, which every copy of its handle shares and which loads once.
pub struct PreparedCode {
    name_atom: u32,
    has_on_load: bool,
    /// Taken only by [`CodeServer::finish_loading`], which puts it back if it refuses the
    /// batch. An empty slot therefore does not mean that the code is loaded.
    module: std::sync::Mutex<Option<Box<CodeModule>>>,
    /// Set once a batch with this code is accepted, and never cleared.
    loaded: core::sync::atomic::AtomicBool,
}

impl PreparedCode {
    #[must_use]
    pub fn new(module: CodeModule) -> Self {
        Self {
            name_atom: module.name_atom,
            has_on_load: module.on_load_entry_pc.is_some(),
            module: std::sync::Mutex::new(Some(Box::new(module))),
            loaded: core::sync::atomic::AtomicBool::new(false),
        }
    }

    #[must_use]
    pub const fn name_atom(&self) -> u32 {
        self.name_atom
    }

    #[must_use]
    pub const fn has_on_load(&self) -> bool {
        self.has_on_load
    }

    fn module(&self) -> std::sync::MutexGuard<'_, Option<Box<CodeModule>>> {
        self.module.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a `finish_loading/1` accepted this code. The view that holds the module may
    /// not be published yet.
    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.loaded.load(Ordering::Acquire)
    }
}

/// The call that requested a code operation.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum CodeOpKind {
    /// `code:load_binary/3`, `erlang:load_module/2`, or a load from Rust.
    LoadBinary,
    /// `erlang:finish_loading/1`.
    FinishLoading,
    /// `erlang:delete_module/1`.
    Delete,
    /// `erts_internal:purge_module/2`, or a purge from Rust.
    Purge,
    /// `erlang:finish_after_on_load/2`.
    FinishOnLoad,
}

/// Identifies one code operation, so its caller never reads the answer to another.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct CodeOpReceiptKey {
    /// The requesting process's pid word, or [`Self::RUST_CALLER`].
    pub caller: u64,
    /// From [`CodeServer::alloc_code_op_id`].
    pub op_id: u64,
    pub kind: CodeOpKind,
}

impl CodeOpReceiptKey {
    /// The caller of every operation a Rust thread asks for, outside the pid space.
    pub const RUST_CALLER: u64 = 1 << 62;
}

/// The code operation a process staged and waits for, kept while its call re-executes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PendingCodeOp {
    pub op_id: u64,
    pub kind: CodeOpKind,
    /// The module whose [`CodeEvent`] wakes the process.
    pub module: u32,
    /// The generation the operation must act on, when its caller chose one.
    pub expected_gen: Option<u32>,
}

impl PendingCodeOp {
    /// The key of this operation's receipt when `caller` staged it.
    #[must_use]
    pub const fn receipt_key(self, caller: u64) -> CodeOpReceiptKey {
        CodeOpReceiptKey {
            caller,
            op_id: self.op_id,
            kind: self.kind,
        }
    }

    /// Whether `result` answers this operation: it concerns the same module and, when the
    /// caller chose one, the same generation.
    #[must_use]
    pub fn is_answered_by(self, result: &CodeOpResult) -> bool {
        result.module == self.module
            && (self.expected_gen.is_none() || result.expected_gen == self.expected_gen)
    }
}

/// The coordinator's receipt for one code operation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CodeOpResult {
    pub module: u32,
    /// The id of the generation the operation installed, staged, deleted or purged, or
    /// was asked to finish.
    pub expected_gen: Option<u32>,
    /// The [`CodeServer::view_version`] that holds the result. A process consumes the
    /// receipt once its scheduler's view has reached this version.
    pub published_cs_ver: u64,
    pub outcome: CodeOpOutcome,
}

/// What a [`CodeEvent`] reports, and so which parked processes it concerns.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CodeEventKind {
    /// An autoload request was answered.
    Autoload,
    /// A staged load or generation change was answered.
    CodeOp,
    /// A module became current, or its `on_load` function finished.
    OnLoad,
}

/// Tells every scheduler that the code coordinator decided something about a module.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CodeEvent {
    pub kind: CodeEventKind,
    pub mod_atom: u32,
    /// The generation concerned, when there is one.
    pub mod_id: Option<u32>,
    /// The process running the generation's `on_load` function, if one does or did.
    pub owner_pid: Option<RawWord>,
    /// The waiting processes keep waiting, now for the module's `on_load` function.
    pub moved_to_on_load: bool,
}

/// The coordinator's answer to a [`StagedCodeOp`] or a [`StagedBinaryLoad`], which its
/// caller reads from the [`CodeOpResult`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CodeOpOutcome {
    /// `delete_module/1` moved the current generation to old (`true`).
    Deleted,
    /// The module was never loaded (`undefined`).
    NotLoaded,
    /// The old generation stays: a load or a delete needs it purged first, or a purge was
    /// aborted or found a process using it.
    NotPurged,
    /// `purge_module(_, prepare)` closed the old generation to new callers (`true`).
    PurgePrepared,
    /// A purge removed the old generation (`true`).
    Purged,
    /// A purge found no old generation (`false`).
    NoOldCode,
    /// A staged image became the current generation, after its `on_load`
    /// function returned `ok` when it has one.
    Loaded,
    /// A staged image's `on_load` function did not return `ok`, so the image was
    /// discarded (`code:load_binary/3` answers `{error, on_load_failure}`).
    OnLoadFailed,
    /// `finish_loading/1` staged an image whose `on_load` function its caller runs
    /// (`{on_load, [Module]}`).
    OnLoadPending,
    /// An earlier image of the module was still running its `on_load` function,
    /// so the staged image was discarded without loading.
    OnLoadInProgress,
    /// The code server refused the staged image, for example because strict reload
    /// checking found an incompatible export, or `finish_after_on_load/2` named an image
    /// that is no longer pending (`badarg`).
    Refused,
    /// `finish_loading/1` got prepared code that was already loaded (`badarg`).
    AlreadyLoaded,
    /// The VM halted or shut down first. Only a [`CodeOpWatch`] learns this.
    VmStopped,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExportLookup {
    Resolved {
        mod_id: u32,
        entry_pc: u32,
    },
    /// Module's initial load is running `on_load` (`curr` is `None`); external callers park!
    ParkOnLoadPending,
    Undef,
}

/// Runtime native code coverage mode (`code:set_coverage_mode/1`, `code:get_coverage_mode/0,1`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
#[repr(u8)]
pub enum CoverageMode {
    #[default]
    None = 0,
    Function = 1,
    FunctionCounters = 2,
    Line = 3,
    LineCounters = 4,
}

impl CoverageMode {
    #[inline]
    #[must_use]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::None),
            1 => Some(Self::Function),
            2 => Some(Self::FunctionCounters),
            3 => Some(Self::Line),
            4 => Some(Self::LineCounters),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub fn from_atom_str(name: &str) -> Option<Self> {
        match name {
            "none" => Some(Self::None),
            "function" => Some(Self::Function),
            "function_counters" => Some(Self::FunctionCounters),
            "line" => Some(Self::Line),
            "line_counters" => Some(Self::LineCounters),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn as_atom_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Function => "function",
            Self::FunctionCounters => "function_counters",
            Self::Line => "line",
            Self::LineCounters => "line_counters",
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_function_counters(self) -> bool {
        matches!(self, Self::FunctionCounters)
    }

    #[inline]
    #[must_use]
    pub const fn is_line_mode(self) -> bool {
        matches!(self, Self::Line | Self::LineCounters)
    }

    #[inline]
    #[must_use]
    pub const fn is_line_counters(self) -> bool {
        matches!(self, Self::LineCounters)
    }
}

/// Per-module native runtime coverage tables allocated under `OriginAlloc<Code>` (`None` when
/// the module was loaded under [`CoverageMode::None`] without `force_line_counters`).
pub struct ModuleCoverage {
    /// Latched coverage mode for this loaded module generation.
    pub mode: CoverageMode,
    /// `(fun_atom, arity)` for every tracked function in declaration order (excluding
    /// compiler-synthesized `module_info/0,1`).
    pub func_entries: Box<[(u32, u8)], OriginAlloc<Code>>,
    /// Per-function `(start, len)` slices into [`Self::func_line_slots`] used by `line` and
    /// `line_counters` modes to derive `get_coverage(function, Mod)` from executed line slots.
    pub func_line_ranges: Box<[(u32, u32)], OriginAlloc<Code>>,
    /// Flattened `line_counters` slot indices referenced by each tracked function.
    pub func_line_slots: Box<[u32], OriginAlloc<Code>>,
    /// Per-function atomic flags (`0`/`1` in `function`) or execution counters (`function_counters`).
    pub func_counters: Box<[AtomicU64], OriginAlloc<Code>>,
    /// `(line, cover_id)` per deduplicated valid `executable_line` location index in encounter order.
    pub line_entries: Box<[(u32, u32)], OriginAlloc<Code>>,
    /// Per-line atomic flags (`0`/`1` in `line`) or execution counters (`line_counters`).
    pub line_counters: Box<[AtomicU64], OriginAlloc<Code>>,
}

impl ModuleCoverage {
    /// Zeroes each function and line coverage counter independently
    /// (`code:reset_coverage/1`). Concurrent execution can increment individual
    /// counters during the reset.
    pub fn reset(&self) {
        for slot in &*self.func_counters {
            slot.store(0, Ordering::Relaxed);
        }
        for slot in &*self.line_counters {
            slot.store(0, Ordering::Relaxed);
        }
    }

    /// Clones static metadata with freshly zeroed counters for isolated module instances.
    #[must_use]
    pub fn clone_zeroed(&self) -> Self {
        Self {
            mode: self.mode,
            func_entries: alloc_code_slice(&self.func_entries),
            func_line_ranges: alloc_code_slice(&self.func_line_ranges),
            func_line_slots: alloc_code_slice(&self.func_line_slots),
            func_counters: alloc_code_vec_with(self.func_counters.len(), |_| AtomicU64::new(0)),
            line_entries: alloc_code_slice(&self.line_entries),
            line_counters: alloc_code_vec_with(self.line_counters.len(), |_| AtomicU64::new(0)),
        }
    }
}

/// One instrumented `debug_line` of a module: where its [`Opcode::BDebugLine`]
/// is and which source line it marks (`0` when the line table has none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DebugLineSite {
    pub pc: u32,
    pub line: u32,
}

/// Sparse PC -> `(file_idx, line)` entry decoded from a `.beam` `"Line"` chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineSpanEntry {
    pub pc: u32,
    pub file_idx: u16,
    pub line: u32,
}

/// Byte buffer owned by loaded code (`OriginAlloc<Code>`).
pub type CodeBytes = Box<[u8], OriginAlloc<Code>>;

/// Immutable compiled bytecode module with `OriginAlloc<Code>`-accounted instruction stream
/// and side-tables + shared `SPACE_LITERAL` pool.
pub struct CodeModule {
    /// See [`Self::instance_id`].
    instance_id: u64,
    pub name_atom: u32,
    pub flags: AtomicU8,
    pub on_load_entry_pc: Option<u32>,
    pub insns: CodeSlice<Insn>,
    /// The module's own literals until it loads. After that, empty: its literals are in the
    /// VM pool, read through [`CodeServer::global_literals`]. A pool snapshot kept here would
    /// hold a copy of the whole pool for as long as the module stays loaded.
    pub literal_pool: LiteralSnapshot,
    /// The VM pool block holding the module's literals once loaded, which purging the
    /// module retires.
    pub literal_block: Option<usize>,
    pub root_literals: Box<[RawWord], OriginAlloc<Code>>,
    pub jump_tables: Vec<JumpTableDesc, OriginAlloc<Code>>,
    pub recv_markers: RecvMarkerTable,
    pub export_ics: Box<[ExportIC], OriginAlloc<Code>>,
    pub map_key_ics: Box<[MapKeyIC], OriginAlloc<Code>>,
    pub bif_ics: Box<[BifIC], OriginAlloc<Code>>,
    /// Function directory for PC and entry lookups. Its sort order is cached on
    /// first lookup, so callers must not mutate or reorder entries afterward.
    pub functions: Box<[FunctionDesc], OriginAlloc<Code>>,
    /// Export entry PCs by function atom and arity. This map uses the global allocator.
    pub exports: HashMap<(u32, u8), u32>,
    pub ext_calls: Box<[ExtCallDesc], OriginAlloc<Code>>,
    pub ext_call_inline_kinds: Box<[ExtCallInlineKind], OriginAlloc<Code>>,
    pub insn_type_hints: Box<[InsnTypeHints], OriginAlloc<Code>>,
    pub bif_sites: Box<[BifSiteDesc], OriginAlloc<Code>>,
    pub bif_inline_kinds: Box<[InlineBifKind], OriginAlloc<Code>>,
    pub tagged_tuples: Box<[TaggedTupleDesc], OriginAlloc<Code>>,
    pub tuple_builds: Vec<TupleBuildDesc, OriginAlloc<Code>>,
    pub update_records: Vec<UpdateRecordDesc, OriginAlloc<Code>>,
    pub lambdas: Box<[LambdaDesc], OriginAlloc<Code>>,
    pub make_funs: Vec<MakeFunDesc, OriginAlloc<Code>>,
    pub map_ops: Vec<MapOpDesc, OriginAlloc<Code>>,
    pub bs_binaries: Box<[BsBinaryDesc], OriginAlloc<Code>>,
    pub bs_tails: Box<[BsTailDesc], OriginAlloc<Code>>,
    pub bs_generals: Box<[BsGeneralDesc], OriginAlloc<Code>>,
    pub bs_creates: Box<[BsCreateBinDesc], OriginAlloc<Code>>,
    pub record_defs: Box<[RecordDefDesc], OriginAlloc<Code>>,
    pub native_record_ops: Box<[NativeRecordOp], OriginAlloc<Code>>,
    /// Function entries the loader rewrote to call their own export because a
    /// native function was registered for them; see [`NifStubEntry`].
    pub nif_stub_entries: Box<[NifStubEntry], OriginAlloc<Code>>,
    pub md5: [u8; 16],
    /// The generation whose `mod_id` this generation's funs carry: the first of its
    /// module published with the same `md5`, as ERTS shares one fun entry between loads
    /// of the same code. Set when the code server publishes it.
    pub fun_entry_id: u32,
    pub raw_sha256: [u8; 32],
    pub attributes_lit: RawWord,
    pub compile_info_lit: RawWord,
    /// Whether the `.beam` carried a valid `"DbgB"` debug-information chunk
    /// (`erlc +beam_debug_info`); the decoded table is not retained.
    pub has_debug_table: bool,
    /// Whether the module was loaded with line-breakpoint instrumentation on
    /// (`+D` with `+Dibpl true`), OTP's `debugger_flags` snapshot.
    pub line_breakpoints_instrumented: bool,
    /// Each instrumented `debug_line`'s [`Opcode::BDebugLine`] pc and line, in pc order.
    pub debug_line_sites: Box<[DebugLineSite], OriginAlloc<Code>>,
    /// `true` on a per-actor CoW `ModuleGenerationSlot.instrumented` clone woven from `line_spans`.
    pub cow_line_debug: bool,
    /// Sorted `(pc, line)` executable line entry sites on a CoW-instrumented `CodeModule`.
    pub cow_line_sites: Box<[DebugLineSite], OriginAlloc<Code>>,
    /// `code:get_debug_info/1`'s literal list for a module with a debug table:
    /// its located items when loaded instrumented, else `[]`.
    pub debug_info_lit: RawWord,
    /// Optional runtime coverage tables. Loading under [`CoverageMode::None`]
    /// can still produce line counters when the compiler requests them; a
    /// compiler-forced module without executable lines loads with
    /// `line_counters` mode, where line coverage answers `[]` and function
    /// coverage is empty only when the module tracks no functions, as OTP's
    /// loader does.
    pub coverage: Option<Arc<ModuleCoverage>>,
    pub lit_table_roots: Box<[RawWord], OriginAlloc<Code>>,
    pub imports_table: Box<[ImportDesc], OriginAlloc<Code>>,
    pub exports_table: Box<[FunLabelDesc], OriginAlloc<Code>>,
    pub locals_table: Box<[FunLabelDesc], OriginAlloc<Code>>,
    pub disasm_functions: Box<[DisasmFunDesc], OriginAlloc<Code>>,
    pub line_files: Box<[CodeBytes], OriginAlloc<Code>>,
    /// Module-wide source spans in nondecreasing PC order.
    pub line_spans: Box<[LineSpanEntry], OriginAlloc<Code>>,
    pub type_table: type_table::LazyTypeTable,
    func_jit_slots: Box<[FuncJitSlot], OriginAlloc<Code>>,
    func_fast_rx_ptrs: Box<[AtomicU64], OriginAlloc<Code>>,
    func_jit_keepalives: Box<[std::sync::OnceLock<NativeOwner>], OriginAlloc<Code>>,
    pub pending_func_tierup: AtomicU32,
    module_rx_entry_ptr: AtomicU64,
    jit_keepalive: std::sync::OnceLock<NativeOwner>,
    /// Who may compile the module as one unit (`WHOLE_MODULE_*`). `func_jit_slots`
    /// only records when the module is warm enough to claim.
    whole_module_claim: AtomicU8,
    /// Serializes claiming, publishing and retiring native code. Compiling happens
    /// outside it, and running code reads the atomics above without it.
    jit_state: std::sync::Mutex<JitState>,
    pub ic_count: usize,
    /// Upper bound on the X registers this module's code reads or writes, including the
    /// registers implied by function and call arities. A process entering the module keeps
    /// at least this many registers live; it is at most [`MAX_X_REGS`].
    pub x_regs_needed: u32,
}

/// A function entry the loader rewrote to call the function's own export, so
/// that local calls reach the native function registered for it, as OTP's
/// loader makes a loaded NIF the function's code.
///
/// The rewrite depends on which native functions the loading executable
/// links. A boot image restored by an executable that links fewer of them
/// puts `original` back through [`CodeModule::unpatch_unlinked_nif_stubs`];
/// otherwise the export would call itself forever.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NifStubEntry {
    /// The rewritten instruction's pc.
    pub pc: u32,
    pub fun_atom: u32,
    pub arity: u8,
    /// The instruction the rewrite replaced.
    pub original: Insn,
}

impl CodeModule {
    /// Identifies this module instance in the process: every constructed or cloned
    /// module gets its own. A `mod_id` does not, since copies of a [`CodeServer`] can
    /// hold different instances under one id.
    #[inline]
    #[must_use]
    pub fn instance_id(&self) -> u64 {
        self.instance_id
    }

    fn lock_jit_state(&self) -> std::sync::MutexGuard<'_, JitState> {
        // Every holder leaves valid states behind, even by panicking.
        self.jit_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Counts how often this instance's native code was retired. Code is published with
    /// the epoch from before its compiler read the sandbox surface, and ignored when the
    /// module was cleared since.
    #[must_use]
    pub fn jit_epoch(&self) -> u32 {
        self.lock_jit_state().epoch
    }

    /// The whole-module compilation claim (`WHOLE_MODULE_*`).
    #[inline]
    #[must_use]
    pub fn whole_module_claim(&self, order: Ordering) -> u8 {
        self.whole_module_claim.load(order)
    }

    /// The identity a static AOT object compiled from this module carries:
    /// [`Self::raw_sha256`], folded with the pcs of its [`NifStubEntry`]
    /// rewrites when it has any.
    ///
    /// The rewrites follow the native functions the loading executable links,
    /// so an object compiled by one executable binds in another only when both
    /// rewrote the same stub entries; otherwise the module runs from its
    /// instructions. Closed-world direct calls follow the binding: they run only
    /// while the callee's export points at the object they were linked against.
    #[must_use]
    pub fn aot_key(&self) -> [u8; 32] {
        let mut key = self.raw_sha256;
        if !self.nif_stub_entries.is_empty() {
            // FNV-1a over the rewritten pcs separates rewrite sets of one module.
            let mut fold = 0xcbf2_9ce4_8422_2325_u64;
            for entry in self.nif_stub_entries.iter() {
                for byte in entry.pc.to_le_bytes() {
                    fold = (fold ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
                }
            }
            for (slot, byte) in key[24..].iter_mut().zip(fold.to_le_bytes()) {
                *slot ^= byte;
            }
        }
        key
    }

    /// Restores the Erlang entry of every rewritten NIF stub whose native
    /// function `is_linked(fun_atom, arity)` reports missing, so calls run the
    /// stub's own body (normally `erlang:nif_error/1`).
    pub fn unpatch_unlinked_nif_stubs(&mut self, is_linked: impl Fn(u32, u8) -> bool) {
        let (linked, unlinked): (Vec<NifStubEntry>, Vec<NifStubEntry>) = self
            .nif_stub_entries
            .iter()
            .partition(|entry| is_linked(entry.fun_atom, entry.arity));
        if unlinked.is_empty() {
            return;
        }
        let mut insns = self.insns.as_ref().to_vec();
        for entry in &unlinked {
            if let Some(slot) = insns.get_mut(entry.pc as usize) {
                *slot = entry.original;
            }
        }
        self.insns = CodeSlice::from_slice(&insns);
        self.nif_stub_entries = alloc_code_slice(&linked);
    }

    pub fn new(
        name_atom: u32,
        insns: &[Insn],
        literal_pool: impl AsRef<[RawWord]>,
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
        literal_pool: impl AsRef<[RawWord]>,
        root_literals: &[RawWord],
        jump_tables_in: Vec<JumpTableDesc>,
        recv_markers: &[u32],
        ic_count: usize,
    ) -> Self {
        let literal_pool = LiteralSnapshot::from_words(literal_pool.as_ref());
        let mut jt: Vec<JumpTableDesc, OriginAlloc<Code>> =
            Vec::with_capacity_in(jump_tables_in.len(), OriginAlloc::new());
        jt.extend(jump_tables_in);
        Self {
            instance_id: next_code_module_instance_id(),
            name_atom,
            flags: AtomicU8::new(0),
            on_load_entry_pc: None,
            insns: CodeSlice::from_slice(insns),
            literal_pool,
            literal_block: None,
            root_literals: alloc_code_slice(root_literals),
            jump_tables: jt,
            recv_markers: RecvMarkerTable::new(recv_markers),
            export_ics: alloc_code_vec_with(0, |_| ExportIC::new()),
            map_key_ics: alloc_code_vec_with(ic_count, |i| MapKeyIC::new(i as u32)),
            bif_ics: alloc_code_vec_with(0, |_| BifIC::new(0)),
            functions: alloc_code_slice(&[]),
            exports: HashMap::new(),
            ext_calls: alloc_code_slice(&[]),
            ext_call_inline_kinds: alloc_code_slice(&[]),
            insn_type_hints: alloc_code_slice(&[]),
            bif_sites: alloc_code_slice(&[]),
            bif_inline_kinds: alloc_code_slice(&[]),
            tagged_tuples: alloc_code_slice(&[]),
            tuple_builds: Vec::new_in(OriginAlloc::new()),
            update_records: Vec::new_in(OriginAlloc::new()),
            lambdas: alloc_code_slice(&[]),
            make_funs: Vec::new_in(OriginAlloc::new()),
            map_ops: Vec::new_in(OriginAlloc::new()),
            bs_binaries: alloc_code_slice(&[]),
            bs_tails: alloc_code_slice(&[]),
            bs_generals: alloc_code_vec_with(0, |_| unreachable!()),
            bs_creates: alloc_code_vec_with(0, |_| unreachable!()),
            record_defs: alloc_code_vec_with(0, |_| unreachable!()),
            native_record_ops: alloc_code_vec_with(0, |_| unreachable!()),
            nif_stub_entries: alloc_code_slice(&[]),
            md5: [0; 16],
            fun_entry_id: u32::MAX,
            raw_sha256: [0; 32],
            attributes_lit: RawWord::nil(),
            compile_info_lit: RawWord::nil(),
            has_debug_table: false,
            line_breakpoints_instrumented: false,
            debug_line_sites: alloc_code_slice(&[]),
            cow_line_debug: false,
            cow_line_sites: alloc_code_slice(&[]),
            debug_info_lit: RawWord::nil(),
            coverage: None,
            lit_table_roots: alloc_code_slice(&[]),
            imports_table: alloc_code_slice(&[]),
            exports_table: alloc_code_slice(&[]),
            locals_table: alloc_code_slice(&[]),
            disasm_functions: alloc_code_slice(&[]),
            line_files: alloc_code_vec_with(0, |_| unreachable!()),
            line_spans: alloc_code_slice(&[]),
            type_table: type_table::LazyTypeTable::empty(),
            func_jit_slots: alloc_code_vec_with(1, |_| FuncJitSlot::new()),
            func_fast_rx_ptrs: alloc_code_vec_with(1, |_| AtomicU64::new(0)),
            func_jit_keepalives: alloc_code_vec_with(1, |_| std::sync::OnceLock::new()),
            pending_func_tierup: AtomicU32::new(u32::MAX),
            module_rx_entry_ptr: AtomicU64::new(0),
            jit_keepalive: std::sync::OnceLock::new(),
            whole_module_claim: AtomicU8::new(WHOLE_MODULE_IDLE),
            jit_state: std::sync::Mutex::default(),
            ic_count,
            x_regs_needed: SYNTHETIC_X_REGS,
        }
    }

    /// Builds a 1-instruction `BCallExtOnly` trampoline module so `spawn(M, F, A)` targeting a
    /// native BIF (`erlang:apply/2,3`, `erlang:hibernate/3`, `ets:*`, etc.) dispatches through
    /// the unified native BIF & `.beam` fallback pipeline instead of entering `erlang.beam` stubs.
    pub fn new_ext_call_trampoline(mod_atom: u32, fun_atom: u32, arity: u8) -> Self {
        let mut m = Self::new(
            mod_atom,
            &[Insn::pack_ri32(
                Opcode::BCallExtOnly,
                0,
                u16::from(arity),
                0,
            )],
            Arc::from([RawWord::nil()]),
            &[],
            0,
        );
        m.export_ics = alloc_code_vec_with(1, |_| ExportIC::new());
        m.bif_ics = alloc_code_vec_with(1, |_| BifIC::new(0));
        m.ext_calls = alloc_code_slice(&[ExtCallDesc {
            mod_atom,
            fun_atom,
            arity,
            export_ic_idx: 0,
            bif_ic_idx: 0,
        }]);
        m.x_regs_needed = u32::from(arity);
        m
    }

    /// Creates a module instance with private inline caches and hotness.
    /// Shares the instruction stream and literal snapshot. Modules without coverage
    /// can also inherit published native entries and their shared mapping owners.
    /// Coverage, when present, starts with zeroed counters in the clone.
    #[must_use]
    pub fn clone_with_fresh_ics(&self) -> Self {
        self.clone_with_ics(true)
    }

    fn clone_with_ics(&self, inherit_jit: bool) -> Self {
        let inherit_jit = inherit_jit && self.coverage.is_none();
        let func_jit_slots = alloc_code_vec_with(self.func_jit_slots.len(), |_| FuncJitSlot::new());
        let func_fast_rx_ptrs =
            alloc_code_vec_with(self.func_fast_rx_ptrs.len(), |_| AtomicU64::new(0));
        let func_jit_keepalives = alloc_code_vec_with(self.func_jit_keepalives.len(), |_| {
            std::sync::OnceLock::new()
        });
        let jit_keepalive = std::sync::OnceLock::new();
        let mut mrx = 0;
        // A claim in flight belongs to this instance; the clone starts its own. Retired
        // code stays behind, so the clone can compile what replaces it.
        let mut whole_module_claim = WHOLE_MODULE_IDLE;
        if inherit_jit {
            // One publication must not be inherited in part.
            let _state = self.lock_jit_state();
            mrx = self.module_rx_entry_ptr.load(Ordering::Acquire);
            let claim = self.whole_module_claim.load(Ordering::Acquire);
            if mrx != 0 {
                if let Some(owner) = self.jit_keepalive.get() {
                    let _ = jit_keepalive.set(Arc::clone(owner));
                }
                whole_module_claim = WHOLE_MODULE_READY;
            } else if claim == WHOLE_MODULE_REFUSED && self.jit_keepalive.get().is_none() {
                whole_module_claim = WHOLE_MODULE_REFUSED;
            }
            for (i, (slot, src)) in func_jit_slots.iter().zip(&self.func_jit_slots).enumerate() {
                let rx = src.rx_entry_ptr.load(Ordering::Acquire);
                if rx == 0 {
                    continue;
                }
                if mrx == 0 {
                    if let Some(owner) = self.func_jit_keepalives[i].get() {
                        let _ = func_jit_keepalives[i].set(Arc::clone(owner));
                    }
                    whole_module_claim = WHOLE_MODULE_SPLIT;
                }
                func_fast_rx_ptrs[i].store(self.fast_jit_entry(i), Ordering::Release);
                slot.rx_entry_ptr.store(rx, Ordering::Release);
                slot.state.store(JIT_STATE_READY, Ordering::Release);
            }
        }
        let line_files = alloc_code_vec_with(self.line_files.len(), |i| {
            alloc_code_slice(&self.line_files[i])
        });
        Self {
            instance_id: next_code_module_instance_id(),
            name_atom: self.name_atom,
            flags: AtomicU8::new(self.flags.load(Ordering::Acquire)),
            on_load_entry_pc: self.on_load_entry_pc,
            insns: self.insns.clone(),
            literal_pool: self.literal_pool.clone(),
            literal_block: self.literal_block,
            root_literals: alloc_code_slice(&self.root_literals),
            jump_tables: clone_code_vec(&self.jump_tables),
            recv_markers: self.recv_markers.clone(),
            export_ics: alloc_code_vec_with(self.export_ics.len(), |_| ExportIC::new()),
            map_key_ics: alloc_code_vec_with(self.map_key_ics.len(), |i| {
                MapKeyIC::new(self.map_key_ics[i].atom_idx as u32)
            }),
            bif_ics: alloc_code_vec_with(self.bif_ics.len(), |i| {
                BifIC::new(self.bif_ics[i].arity_and_name)
            }),
            functions: alloc_code_slice(&self.functions),
            exports: self.exports.clone(),
            ext_calls: alloc_code_slice(&self.ext_calls),
            ext_call_inline_kinds: alloc_code_slice(&self.ext_call_inline_kinds),
            insn_type_hints: alloc_code_slice(&self.insn_type_hints),
            bif_sites: alloc_code_slice(&self.bif_sites),
            bif_inline_kinds: alloc_code_slice(&self.bif_inline_kinds),
            tagged_tuples: alloc_code_slice(&self.tagged_tuples),
            tuple_builds: clone_code_vec(&self.tuple_builds),
            update_records: clone_code_vec(&self.update_records),
            lambdas: alloc_code_slice(&self.lambdas),
            make_funs: clone_code_vec(&self.make_funs),
            map_ops: clone_code_vec(&self.map_ops),
            bs_binaries: alloc_code_slice(&self.bs_binaries),
            bs_tails: alloc_code_slice(&self.bs_tails),
            bs_generals: clone_code_box(&self.bs_generals),
            bs_creates: clone_code_box(&self.bs_creates),
            record_defs: clone_code_box(&self.record_defs),
            native_record_ops: clone_code_box(&self.native_record_ops),
            nif_stub_entries: alloc_code_slice(&self.nif_stub_entries),
            md5: self.md5,
            fun_entry_id: self.fun_entry_id,
            raw_sha256: self.raw_sha256,
            attributes_lit: self.attributes_lit,
            compile_info_lit: self.compile_info_lit,
            has_debug_table: self.has_debug_table,
            line_breakpoints_instrumented: self.line_breakpoints_instrumented,
            debug_line_sites: alloc_code_slice(&self.debug_line_sites),
            cow_line_debug: self.cow_line_debug,
            cow_line_sites: alloc_code_slice(&self.cow_line_sites),
            debug_info_lit: self.debug_info_lit,
            coverage: self.coverage.as_ref().map(|c| Arc::new(c.clone_zeroed())),
            lit_table_roots: alloc_code_slice(&self.lit_table_roots),
            imports_table: alloc_code_slice(&self.imports_table),
            exports_table: alloc_code_slice(&self.exports_table),
            locals_table: alloc_code_slice(&self.locals_table),
            disasm_functions: alloc_code_slice(&self.disasm_functions),
            line_files,
            line_spans: alloc_code_slice(&self.line_spans),
            type_table: self.type_table.clone(),
            func_jit_slots,
            func_fast_rx_ptrs,
            func_jit_keepalives,
            pending_func_tierup: AtomicU32::new(u32::MAX),
            module_rx_entry_ptr: AtomicU64::new(mrx),
            jit_keepalive,
            whole_module_claim: AtomicU8::new(whole_module_claim),
            jit_state: std::sync::Mutex::default(),
            ic_count: self.ic_count,
            x_regs_needed: self.x_regs_needed,
        }
    }

    /// Clears export and BIF caches and retires the published native entries.
    /// Retired mappings stay alive for existing users. Their occupied slots stay
    /// interpreted in this instance. Cloning without JIT artifacts frees the new
    /// instance to compile its own entries. A unit being compiled is not published;
    /// it can be claimed again.
    /// Call between turns, so that no running native code caches an entry after it.
    pub fn clear_jit_entries_and_ics(&self) {
        let mut state = self.lock_jit_state();
        self.clear_local_state(&mut state);
    }

    fn clear_local_state(&self, state: &mut JitState) {
        state.epoch = state.epoch.wrapping_add(1);
        self.module_rx_entry_ptr.store(0, Ordering::Release);
        let whole_module = self.jit_keepalive.get().is_some();
        if whole_module {
            self.whole_module_claim
                .store(WHOLE_MODULE_REFUSED, Ordering::Release);
        } else if self.whole_module_claim.load(Ordering::Acquire) == WHOLE_MODULE_COMPILING {
            self.whole_module_claim
                .store(WHOLE_MODULE_IDLE, Ordering::Release);
        }
        for (slot, owner) in self.func_jit_slots.iter().zip(&self.func_jit_keepalives) {
            slot.rx_entry_ptr.store(0, Ordering::Release);
            if whole_module || owner.get().is_some() {
                slot.state.store(JIT_STATE_REFUSED, Ordering::Release);
            } else if slot.state.load(Ordering::Acquire) == JIT_STATE_COMPILING {
                slot.state.store(JIT_WARMUP_THRESHOLD, Ordering::Release);
            }
        }
        self.pending_func_tierup.store(u32::MAX, Ordering::Release);
        for ptr in &self.func_fast_rx_ptrs {
            ptr.store(0, Ordering::Release);
        }
        self.clear_export_ics();
        for bic in &self.bif_ics {
            bic.store_raw_state(BIF_IC_UNRESOLVED);
        }
    }

    /// Forgets every cached export target, so each call site resolves again on its next call.
    fn clear_export_ics(&self) {
        for ic in &self.export_ics {
            ic.cached_epoch.store(0, Ordering::Release);
            ic.target_rx_ptr.store(0, Ordering::Release);
        }
    }

    /// Clears this instance in place when it is not `shared` and never held native code.
    /// Otherwise leaves it alone and returns a copy without native code, caches or
    /// hotness. The copy stands for the same loaded module, so both count coverage
    /// together.
    ///
    /// A shared instance is copied even while it is cold: its export caches could later
    /// take an entry from one code server whose owner the other one does not keep.
    fn cleared_or_detached(&self, shared: bool) -> Option<Self> {
        if !shared {
            let mut state = self.lock_jit_state();
            if self.accepts_jit_code(None) {
                self.clear_local_state(&mut state);
                return None;
            }
        }
        let mut copy = self.clone_with_fresh_ics_without_jit();
        copy.coverage.clone_from(&self.coverage);
        Some(copy)
    }

    /// Variant of [`CodeModule::clone_with_fresh_ics`] that also omits inherited JIT artifacts
    /// (used when isolating modules onto a lower [`dreamvm_core_bif::SandboxSurface`]).
    #[must_use]
    pub fn clone_with_fresh_ics_without_jit(&self) -> Self {
        self.clone_with_ics(false)
    }

    /// Whether this module lowers as a single multi-entry Cranelift unit (`<= 512` insns or
    /// synthetic modules without `functions` metadata). Larger modules compile per function.
    #[inline(always)]
    pub fn uses_whole_module_jit(&self) -> bool {
        self.functions.is_empty() || self.insns.len() <= JIT_WHOLE_MODULE_INSN_LIMIT
    }

    #[inline]
    pub fn func_slot_index_for_pc(&self, entry_pc: u32) -> Option<usize> {
        if self.functions.is_empty() {
            return (!self.func_jit_slots.is_empty()).then_some(0);
        }
        if let Ok(idx) = self
            .functions
            .binary_search_by_key(&entry_pc, |f| f.entry_pc)
        {
            return Some(idx);
        }
        self.functions.iter().position(|f| f.entry_pc == entry_pc)
    }

    /// Returns the slot whose function info begins at or before a trusted in-stream `pc`.
    /// Synthetic modules with no function metadata use slot zero.
    #[inline]
    pub fn func_slot_index_containing_pc(&self, pc: u32) -> Option<usize> {
        if self.functions.is_empty() {
            return (!self.func_jit_slots.is_empty()).then_some(0);
        }
        if self.functions_are_sorted() {
            let idx = self.functions.partition_point(|f| f.func_info_pc <= pc);
            return (idx > 0).then(|| idx - 1);
        }
        let mut best: Option<(usize, u32)> = None;
        for (i, f) in self.functions.iter().enumerate() {
            if f.func_info_pc <= pc && best.is_none_or(|(_, bpc)| f.func_info_pc >= bpc) {
                best = Some((i, f.func_info_pc));
            }
        }
        best.map(|(i, _)| i)
    }

    /// Returns the half-open bytecode PC range `[start_pc, end_pc)` owned by function `func_idx`.
    #[inline]
    pub fn function_pc_range(&self, func_idx: usize) -> Option<(usize, usize)> {
        if self.insns.is_empty() {
            return None;
        }
        if self.functions.is_empty() {
            return (func_idx == 0).then_some((0, self.insns.len()));
        }
        let f = self.functions.get(func_idx)?;
        let start = (f.func_info_pc as usize).min(self.insns.len());
        let end = if self.functions_are_sorted() {
            self.functions
                .get(func_idx + 1)
                .map_or(self.insns.len(), |next| {
                    (next.func_info_pc as usize).min(self.insns.len())
                })
        } else {
            self.functions
                .iter()
                .filter_map(|other| {
                    let sp = other.func_info_pc as usize;
                    (sp > start).then_some(sp)
                })
                .min()
                .unwrap_or(self.insns.len())
                .min(self.insns.len())
        };
        (start < end).then_some((start, end))
    }

    /// Returns the published native RX entry pointer for `pc` (whole-module or per-function),
    /// or `0` if not yet compiled.
    #[inline]
    pub fn rx_entry_for_pc(&self, pc: u32) -> u64 {
        let mrx = self.module_rx_entry_ptr.load(Ordering::Acquire);
        if mrx != 0 {
            return mrx;
        }
        let Some(idx) = self.func_slot_index_containing_pc(pc) else {
            return 0;
        };
        self.func_jit_slots
            .get(idx)
            .map_or(0, |slot| slot.rx_entry_ptr.load(Ordering::Acquire))
    }

    #[inline]
    pub fn module_rx_entry(&self, order: Ordering) -> u64 {
        self.module_rx_entry_ptr.load(order)
    }

    #[inline]
    pub fn func_jit_slots(&self) -> &[FuncJitSlot] {
        &self.func_jit_slots
    }

    #[inline]
    pub fn fast_jit_slots_len(&self) -> usize {
        self.func_fast_rx_ptrs.len()
    }

    #[inline]
    pub fn fast_jit_slots_ptr(&self) -> *const AtomicU64 {
        if self.func_fast_rx_ptrs.is_empty() {
            core::ptr::null()
        } else {
            self.func_fast_rx_ptrs.as_ptr()
        }
    }

    #[inline]
    pub fn fast_jit_entry(&self, func_idx: usize) -> u64 {
        self.func_fast_rx_ptrs
            .get(func_idx)
            .map_or(0, |slot| slot.load(Ordering::Acquire))
    }

    /// Returns the published `CallConv::Tail` fast native RX entry pointer for `pc`
    /// when `pc` is the exact `entry_pc` of an `expected_arity`-argument BEAM function,
    /// or `0` otherwise.
    #[inline]
    pub fn fast_rx_entry_for_pc(&self, pc: u32, expected_arity: u8) -> u64 {
        if self.functions.is_empty() {
            return 0;
        }
        let Some(idx) = self.func_slot_index_for_pc(pc) else {
            return 0;
        };
        if !self
            .functions
            .get(idx)
            .is_some_and(|f| f.entry_pc == pc && f.arity == expected_arity)
        {
            return 0;
        }
        self.fast_jit_entry(idx)
    }

    /// The native entries for calling the `expected_arity`-argument function at
    /// `entry_pc`, with the code that owns them. Takes no lock while there are none.
    pub fn native_entry_for_call(
        &self,
        entry_pc: u32,
        expected_arity: u8,
    ) -> Option<NativeEntry<'_>> {
        if self.rx_entry_for_pc(entry_pc) == 0 {
            return None;
        }
        let _state = self.lock_jit_state();
        // Cleared meanwhile, perhaps: a retired function keeps its owner.
        let rx = self.rx_entry_for_pc(entry_pc);
        if rx == 0 {
            return None;
        }
        Some(NativeEntry {
            rx,
            fast_rx: self.fast_rx_entry_for_pc(entry_pc, expected_arity),
            owner: self.jit_keepalive_for_pc(entry_pc)?,
        })
    }

    /// Lock-free borrowed access to the published native JIT artifact covering `pc`.
    #[inline]
    pub fn jit_keepalive_for_pc(&self, pc: u32) -> Option<&NativeOwner> {
        if self.module_rx_entry_ptr.load(Ordering::Acquire) != 0 {
            return self.jit_keepalive.get();
        }
        self.func_jit_keepalive(self.func_slot_index_containing_pc(pc)?)
    }

    #[inline]
    pub fn func_jit_keepalive(&self, func_idx: usize) -> Option<&NativeOwner> {
        let slot = self.func_jit_slots.get(func_idx)?;
        if slot.rx_entry_ptr.load(Ordering::Acquire) == 0 {
            return None;
        }
        self.func_jit_keepalives.get(func_idx)?.get()
    }

    /// Returns the latest module-wide source span at or before `pc`, which can
    /// belong to a preceding function. Line zero means unknown and returns `None`.
    /// An absent filename is returned as an empty byte slice.
    #[must_use]
    pub fn source_location(&self, pc: u32) -> Option<(&[u8], u32)> {
        let idx = self.line_spans.partition_point(|s| s.pc <= pc);
        let span = self.line_spans.get(idx.checked_sub(1)?)?;
        if span.line == 0 {
            return None;
        }
        let file = self
            .line_files
            .get(usize::from(span.file_idx))
            .map_or(&[][..], |b| &b[..]);
        Some((file, span.line))
    }

    /// Lock-free warmup counter incremented on interpreter function entry:
    /// - Small modules (`<= 512` insns): increments `slot.state` (`0..7 -> 8`) for whole-module tier-up.
    /// - Larger modules (`> 512` insns): adds `JIT_FUNC_ENTRY_WEIGHT` (`8`) to `slot.hotness`
    ///   (`>= 256 -> state 8`) for per-function Cranelift compilation.
    #[inline]
    pub fn note_warmup_call(&self, entry_pc: u32) -> u8 {
        if self.module_rx_entry_ptr.load(Ordering::Relaxed) != 0 {
            return JIT_STATE_READY;
        }
        if self.uses_whole_module_jit() {
            if let Some(f_idx) = self
                .func_slot_index_for_pc(entry_pc)
                .or_else(|| self.func_slot_index_containing_pc(entry_pc))
                && let Some(f_slot) = self.func_jit_slots.get(f_idx)
                && f_slot.hotness.load(Ordering::Relaxed) == 0
            {
                f_slot.hotness.store(1, Ordering::Relaxed);
            }
            if self.func_jit_slots.is_empty() {
                return 0;
            }
            return self.bump_slot_hotness(0, JIT_FUNC_ENTRY_WEIGHT).0;
        }
        let Some(idx) = self
            .func_slot_index_for_pc(entry_pc)
            .or_else(|| self.func_slot_index_containing_pc(entry_pc))
        else {
            return 0;
        };
        self.bump_slot_hotness(idx, JIT_FUNC_ENTRY_WEIGHT).0
    }

    /// Increments hotness on a loop backedge (`target_pc <= pc`) and returns `true` when
    /// native RX code covering `target_pc` is already published (mid-turn OSR ready) or
    /// this backedge just reached `JIT_WARMUP_THRESHOLD` so the driver can claim tier-up mid-turn.
    #[inline]
    pub fn note_backedge(&self, target_pc: u32) -> bool {
        if self.module_rx_entry_ptr.load(Ordering::Relaxed) != 0 {
            return true;
        }
        if self.uses_whole_module_jit() {
            return self.note_backedge_for_slot(0);
        }
        let Some(idx) = self.func_slot_index_containing_pc(target_pc) else {
            return false;
        };
        self.note_backedge_for_slot(idx)
    }

    /// Slot-indexed fast path for [`Self::note_backedge`], avoiding binary search when the caller
    /// already knows or caches the enclosing function slot index. Pass a slot index for this
    /// module, or zero for whole-module tier-up.
    #[inline]
    pub fn note_backedge_for_slot(&self, idx: usize) -> bool {
        if self.module_rx_entry_ptr.load(Ordering::Relaxed) != 0 {
            return true;
        }
        let (state, just_warmed) = self.bump_slot_hotness(idx, 1);
        if just_warmed {
            return true;
        }
        if state == JIT_STATE_READY {
            return self
                .func_jit_slots
                .get(idx)
                .is_some_and(|s| s.rx_entry_ptr.load(Ordering::Acquire) != 0);
        }
        false
    }

    #[inline]
    fn bump_slot_hotness(&self, idx: usize, delta: u32) -> (u8, bool) {
        let Some(slot) = self
            .func_jit_slots
            .get(idx)
            .or_else(|| self.func_jit_slots.first())
        else {
            return (0, false);
        };
        let cur = slot.state.load(Ordering::Relaxed);
        if cur >= JIT_WARMUP_THRESHOLD {
            if cur == JIT_WARMUP_THRESHOLD
                && !self.uses_whole_module_jit()
                && self.pending_func_tierup.load(Ordering::Relaxed) == u32::MAX
            {
                let _ = self.pending_func_tierup.compare_exchange(
                    u32::MAX,
                    idx as u32,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                );
            }
            return (cur, false);
        }
        if self.uses_whole_module_jit() {
            let mut st = cur;
            while st < JIT_WARMUP_THRESHOLD {
                match slot.state.compare_exchange_weak(
                    st,
                    st + 1,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        let next = st + 1;
                        return (next, next == JIT_WARMUP_THRESHOLD);
                    }
                    Err(actual) => st = actual,
                }
            }
            (st, false)
        } else {
            let h = slot
                .hotness
                .fetch_add(delta, Ordering::Relaxed)
                .saturating_add(delta);
            if h >= JIT_FUNC_WARMUP_HOTNESS {
                if slot
                    .state
                    .compare_exchange(
                        cur,
                        JIT_WARMUP_THRESHOLD,
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    )
                    .is_ok()
                {
                    self.pending_func_tierup
                        .store(idx as u32, Ordering::Release);
                    return (JIT_WARMUP_THRESHOLD, true);
                }
                return (slot.state.load(Ordering::Relaxed), false);
            }
            (cur, false)
        }
    }

    /// Whether whole-module compilation can be claimed: a function slot reached
    /// `JIT_WARMUP_THRESHOLD`, and no one compiled or is compiling the module.
    #[inline]
    fn is_whole_module_claimable(&self) -> bool {
        self.whole_module_claim.load(Ordering::Acquire) == WHOLE_MODULE_IDLE
            && self
                .func_jit_slots
                .iter()
                .any(|slot| slot.state.load(Ordering::Acquire) == JIT_WARMUP_THRESHOLD)
    }

    #[inline]
    fn is_func_claimable(&self, func_idx: usize) -> bool {
        self.func_jit_slots
            .get(func_idx)
            .is_some_and(|slot| slot.state.load(Ordering::Acquire) == JIT_WARMUP_THRESHOLD)
    }

    /// Claims function `func_idx` for per-function compilation, under the `jit_state` lock.
    fn claim_func_compile(&self, func_idx: usize) -> bool {
        if !self.is_func_claimable(func_idx) {
            return false;
        }
        let fits = self
            .function_pc_range(func_idx)
            .is_some_and(|(start, end)| end - start <= JIT_FUNC_INSN_LIMIT);
        let state = if fits {
            JIT_STATE_COMPILING
        } else {
            JIT_STATE_REFUSED
        };
        self.func_jit_slots[func_idx]
            .state
            .store(state, Ordering::Release);
        fits
    }

    /// Claims the next ready compilation unit for `pc`:
    /// - Small modules (`<= 512` insns): claims whole-module compilation once any slot warms up.
    /// - Larger modules (`> 512` insns, no upper module size cap): claims the hot function at `pc`
    ///   or tries one pending hint for single-function compilation (`<= 8,192` insns).
    ///   A newly warmed function can overwrite the hint. Later calls to a warm function
    ///   can offer it again.
    #[inline]
    pub fn try_claim_tierup(self: &Arc<Self>, pc: u32) -> Option<JitClaimToken> {
        // Line-breakpoint sites run only in the interpreter, which makes the
        // breakpoint call; an instrumented module stays interpreted.
        if self.insns.is_empty()
            || !self.debug_line_sites.is_empty()
            || self.module_rx_entry_ptr.load(Ordering::Acquire) != 0
        {
            return None;
        }
        // Every turn asks, so only a unit that looks ready takes the lock.
        let (claim, epoch) = if self.uses_whole_module_jit() {
            if !self.is_whole_module_claimable() {
                return None;
            }
            let state = self.lock_jit_state();
            if !self.is_whole_module_claimable() {
                return None;
            }
            self.whole_module_claim
                .store(WHOLE_MODULE_COMPILING, Ordering::Release);
            (JitTierClaim::WholeModule, state.epoch)
        } else {
            let here = self
                .func_slot_index_containing_pc(pc)
                .filter(|&idx| self.is_func_claimable(idx));
            let hinted = if here.is_none() {
                let hinted = self.pending_func_tierup.load(Ordering::Acquire);
                (hinted != u32::MAX).then_some(hinted as usize)
            } else {
                None
            };
            let idx = here.or(hinted)?;
            let state = self.lock_jit_state();
            if hinted.is_some() {
                self.pending_func_tierup.store(u32::MAX, Ordering::Release);
            }
            if self.module_rx_entry_ptr.load(Ordering::Acquire) != 0
                || !self.claim_func_compile(idx)
            {
                return None;
            }
            (JitTierClaim::Function(idx), state.epoch)
        };
        Some(JitClaimToken {
            module: Arc::clone(self),
            claim,
            epoch,
        })
    }

    /// Publishes the whole-module dispatcher and its per-function fast entries, compiled
    /// at the given [`Self::jit_epoch`].
    /// The first publication claims the owner cell and returns `true`. Later
    /// publications are ignored and return `false`, as is one after a function was
    /// published alone or the module was cleared.
    /// The module retains that owner for at least as long as the module lives.
    ///
    /// # Safety
    /// The owner must keep the host-executable code and its backing data alive.
    /// The dispatcher must match this module generation and the JIT module ABI.
    /// Each nonzero fast entry must use the fast ABI for its function in this module.
    // The implementation only stores Rust values. The unsafe pointer transfers
    // responsibility for the executable-code contract to the native publisher.
    pub const PUBLISH_JIT_RX_WITH_FAST: unsafe fn(&Self, u32, u64, &[u64], NativeOwner) -> bool =
        Self::publish_jit_rx_with_fast;

    fn publish_jit_rx_with_fast(
        &self,
        epoch: u32,
        rx_ptr: u64,
        fast_ptrs: &[u64],
        keepalive: NativeOwner,
    ) -> bool {
        let state = self.lock_jit_state();
        if state.epoch != epoch
            || self.whole_module_claim.load(Ordering::Acquire) == WHOLE_MODULE_SPLIT
            || self.jit_keepalive.set(keepalive).is_err()
        {
            return false;
        }
        for (i, slot) in self.func_fast_rx_ptrs.iter().enumerate() {
            let fptr = fast_ptrs.get(i).copied().unwrap_or(0);
            slot.store(fptr, Ordering::Release);
        }
        self.module_rx_entry_ptr.store(rx_ptr, Ordering::Release);
        for slot in &*self.func_jit_slots {
            slot.rx_entry_ptr.store(rx_ptr, Ordering::Release);
            slot.state.store(JIT_STATE_READY, Ordering::Release);
        }
        self.whole_module_claim
            .store(WHOLE_MODULE_READY, Ordering::Release);
        true
    }

    /// Publishes a function dispatcher and its optional fast entry, compiled at the
    /// given [`Self::jit_epoch`], and returns whether it did.
    /// An out-of-range index, an occupied function owner cell, an existing
    /// whole-module owner, or a module cleared since causes the publication to be
    /// ignored.
    /// An installed owner is retained for at least as long as the module lives.
    ///
    /// # Safety
    /// The owner must keep the host-executable code and its backing data alive.
    /// Both entries must belong to the given function in this module generation.
    /// The dispatcher uses the JIT module ABI and a nonzero fast entry uses the fast ABI.
    pub const PUBLISH_FUNC_JIT_RX_WITH_FAST: unsafe fn(
        &Self,
        u32,
        usize,
        u64,
        u64,
        NativeOwner,
    ) -> bool = Self::publish_func_jit_rx_with_fast;

    fn publish_func_jit_rx_with_fast(
        &self,
        epoch: u32,
        func_idx: usize,
        rx_ptr: u64,
        fast_rx_ptr: u64,
        keepalive: NativeOwner,
    ) -> bool {
        let state = self.lock_jit_state();
        if state.epoch != epoch || self.jit_keepalive.get().is_some() {
            return false;
        }
        let Some(ka) = self.func_jit_keepalives.get(func_idx) else {
            return false;
        };
        if ka.set(keepalive).is_err() {
            return false;
        }
        self.whole_module_claim
            .store(WHOLE_MODULE_SPLIT, Ordering::Release);
        if let Some(fslot) = self.func_fast_rx_ptrs.get(func_idx) {
            fslot.store(fast_rx_ptr, Ordering::Release);
        }
        if let Some(slot) = self.func_jit_slots.get(func_idx) {
            slot.rx_entry_ptr.store(rx_ptr, Ordering::Release);
            slot.state.store(JIT_STATE_READY, Ordering::Release);
        }
        true
    }

    /// Whether native code for the whole module, or for function `func_idx` alone, can
    /// still be published. Retired code keeps its place, and a module is published either
    /// as a whole or by function.
    #[must_use]
    pub fn accepts_jit_code(&self, func_idx: Option<usize>) -> bool {
        self.jit_keepalive.get().is_none()
            && match func_idx {
                None => self.whole_module_claim.load(Ordering::Acquire) != WHOLE_MODULE_SPLIT,
                Some(idx) => self
                    .func_jit_keepalives
                    .get(idx)
                    .is_some_and(|owner| owner.get().is_none()),
            }
    }

    /// Marks `func_idx` as refused so it is never re-queued, unless the module was cleared
    /// since the given [`Self::jit_epoch`]. A published function keeps its entry.
    pub fn mark_func_jit_refused(&self, expected_epoch: u32, func_idx: usize) {
        let state = self.lock_jit_state();
        if state.epoch != expected_epoch {
            return;
        }
        if let Some(slot) = self.func_jit_slots.get(func_idx)
            && slot.state.load(Ordering::Acquire) != JIT_STATE_READY
        {
            slot.state.store(JIT_STATE_REFUSED, Ordering::Release);
        }
    }

    /// Lock-free borrowed access to the published native JIT artifact keepalive (`OnceLock::get`).
    #[inline(always)]
    pub fn jit_keepalive_ref(&self) -> Option<&NativeOwner> {
        self.jit_keepalive.get()
    }

    #[inline(always)]
    pub fn is_on_load_pending(&self) -> bool {
        (self.flags.load(Ordering::Acquire) & MODULE_FLAG_ON_LOAD_PENDING) != 0
    }

    #[inline(always)]
    pub fn is_old_generation(&self) -> bool {
        (self.flags.load(Ordering::Acquire) & MODULE_FLAG_OLD_GEN) != 0
    }

    /// Whether `erlang:load_nif/2` committed a NIF library to this instance.
    #[inline(always)]
    pub fn has_nif_loaded(&self) -> bool {
        (self.flags.load(Ordering::Acquire) & MODULE_FLAG_NIF_LOADED) != 0
    }

    /// Records that `erlang:load_nif/2` committed a NIF library to this instance.
    pub fn mark_nif_loaded(&self) {
        self.flags
            .fetch_or(MODULE_FLAG_NIF_LOADED, Ordering::AcqRel);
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

    /// Finds the function with exactly this entry PC.
    #[inline]
    pub fn find_function_by_entry_pc(&self, entry_pc: u32) -> Option<&FunctionDesc> {
        if self.functions_are_sorted() {
            let idx = self
                .functions
                .binary_search_by_key(&entry_pc, |f| f.entry_pc)
                .ok()?;
            return Some(&self.functions[idx]);
        }
        self.functions.iter().find(|f| f.entry_pc == entry_pc)
    }

    #[inline]
    pub fn find_record_def(&self, rec_name_atom: u32) -> Option<&RecordDefDesc> {
        self.record_defs
            .iter()
            .find(|r| r.name_atom == rec_name_atom)
    }

    #[inline]
    fn functions_are_sorted(&self) -> bool {
        let Some(first) = self.func_jit_slots.first() else {
            return false;
        };
        match first.sorted_cache.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let sorted = self.functions.is_sorted_by_key(|f| f.func_info_pc)
                    && self.functions.is_sorted_by_key(|f| f.entry_pc);
                first
                    .sorted_cache
                    .store(if sorted { 1 } else { 2 }, Ordering::Relaxed);
                sorted
            }
        }
    }

    /// The `{Module, Function, Arity}` a process executing at `pc` is in, as
    /// `process_info(Pid, current_function)` reports it. A spawn of a native function
    /// runs from a one-call trampoline, and is in that function, as an OTP process is.
    pub fn current_mfa(&self, pc: u32) -> Option<(u32, u32, u8)> {
        if let Some(f) = self.function_containing_pc(pc) {
            return Some((self.name_atom, f.fun_atom, f.arity));
        }
        match (&self.functions[..], &self.ext_calls[..]) {
            ([], [call]) => Some((call.mod_atom, call.fun_atom, call.arity)),
            _ => None,
        }
    }

    /// Looks up a trusted in-stream PC by its nearest preceding function-info PC.
    /// Use [`Self::function_pc_range`] for bounds clipped to the instruction stream.
    pub fn function_containing_pc(&self, pc: u32) -> Option<&FunctionDesc> {
        if self.functions_are_sorted() {
            let idx = self.functions.partition_point(|f| f.func_info_pc <= pc);
            return (idx > 0).then(|| &self.functions[idx - 1]);
        }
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

    /// The source line of an instrumented `debug_line` at exactly `pc`.
    pub fn debug_line_at(&self, pc: u32) -> Option<u32> {
        let i = self
            .debug_line_sites
            .binary_search_by_key(&pc, |site| site.pc)
            .ok()?;
        Some(self.debug_line_sites[i].line)
    }

    /// Whether `line` has an instrumented `debug_line`, where a line breakpoint
    /// can be set.
    pub fn has_debug_line(&self, line: u32) -> bool {
        self.debug_line_sites.iter().any(|site| site.line == line)
    }

    /// Whether any code of the module carries `line` in its line table.
    pub fn has_line(&self, line: u32) -> bool {
        self.line_spans.iter().any(|span| span.line == line)
    }

    /// Sorted deduplicated executable line numbers carried by this module's line/debug tables.
    #[must_use]
    pub fn executable_lines(&self) -> Vec<u32> {
        let mut lines: Vec<u32> = self
            .line_spans
            .iter()
            .filter_map(|s| (s.line > 0).then_some(s.line))
            .chain(
                self.debug_line_sites
                    .iter()
                    .filter_map(|s| (s.line > 0).then_some(s.line)),
            )
            .collect();
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    /// Binary-searches `self.cow_line_sites` for a CoW line-breakpoint entry at `pc`.
    #[inline]
    #[must_use]
    pub fn cow_debug_line_at(&self, pc: u32) -> Option<u32> {
        let i = self
            .cow_line_sites
            .binary_search_by_key(&pc, |site| site.pc)
            .ok()?;
        Some(self.cow_line_sites[i].line)
    }

    /// Clones this `CodeModule` into a per-actor CoW `instrumented` variant (`cow_line_debug = true`)
    /// with 1-to-1 identical PC offsets and precomputed `cow_line_sites` derived from `line_spans`
    /// (working on standard optimized `.beam` bytecode without `+beam_debug_info`), while refusing
    /// JIT tier-up on the instrumented variant so uninstrumented actors keep running `curr` in JIT.
    /// Function descriptors and line spans must be in bytecode order.
    #[must_use]
    pub fn weave_cow_instrumented(&self) -> Arc<Self> {
        let mut sites: Vec<DebugLineSite> = Vec::new();
        if self.functions.is_empty() {
            let mut prev_line = 0u32;
            for span in &*self.line_spans {
                if span.line > 0 && span.line != prev_line {
                    sites.push(DebugLineSite {
                        pc: span.pc,
                        line: span.line,
                    });
                    prev_line = span.line;
                }
            }
        } else {
            for idx in 0..self.functions.len() {
                let f = self.functions[idx];
                let end_pc = self
                    .functions
                    .get(idx + 1)
                    .map_or(self.insns.len() as u32, |next| next.func_info_pc);
                let mut prev_line = 0u32;
                let start = self.line_spans.partition_point(|span| span.pc < f.entry_pc);
                for span in &self.line_spans[start..] {
                    if span.pc >= end_pc {
                        break;
                    }
                    if span.line > 0 && span.line != prev_line {
                        sites.push(DebugLineSite {
                            pc: span.pc,
                            line: span.line,
                        });
                        prev_line = span.line;
                    }
                }
            }
        }
        // The stable sort keeps source spans ahead of debug markers at the same PC.
        sites.extend(
            self.debug_line_sites
                .iter()
                .copied()
                .filter(|site| site.line > 0),
        );
        sites.sort_by_key(|s| s.pc);
        sites.dedup_by_key(|s| s.pc);

        let slot_len = self.func_jit_slots.len().max(1);
        let func_jit_slots = alloc_code_vec_with(slot_len, |_| {
            let s = FuncJitSlot::new();
            s.state.store(JIT_STATE_REFUSED, Ordering::Relaxed);
            s
        });
        let func_fast_rx_ptrs = alloc_code_vec_with(slot_len, |_| AtomicU64::new(0));
        let func_jit_keepalives = alloc_code_vec_with(slot_len, |_| std::sync::OnceLock::new());

        Arc::new(Self {
            instance_id: next_code_module_instance_id(),
            name_atom: self.name_atom,
            flags: AtomicU8::new(self.flags.load(Ordering::Relaxed)),
            on_load_entry_pc: self.on_load_entry_pc,
            insns: self.insns.clone(),
            literal_pool: self.literal_pool.clone(),
            literal_block: self.literal_block,
            root_literals: self.root_literals.clone(),
            jump_tables: self.jump_tables.clone(),
            recv_markers: self.recv_markers.clone(),
            export_ics: alloc_code_vec_with(self.export_ics.len(), |_| ExportIC::new()),
            map_key_ics: alloc_code_vec_with(self.map_key_ics.len(), |i| {
                MapKeyIC::new(self.map_key_ics[i].atom_idx as u32)
            }),
            bif_ics: alloc_code_vec_with(self.bif_ics.len(), |i| {
                BifIC::new(self.bif_ics[i].arity_and_name)
            }),
            functions: self.functions.clone(),
            exports: self.exports.clone(),
            ext_calls: self.ext_calls.clone(),
            ext_call_inline_kinds: self.ext_call_inline_kinds.clone(),
            insn_type_hints: self.insn_type_hints.clone(),
            bif_sites: self.bif_sites.clone(),
            bif_inline_kinds: self.bif_inline_kinds.clone(),
            tagged_tuples: self.tagged_tuples.clone(),
            tuple_builds: self.tuple_builds.clone(),
            update_records: self.update_records.clone(),
            lambdas: self.lambdas.clone(),
            make_funs: self.make_funs.clone(),
            map_ops: self.map_ops.clone(),
            bs_binaries: self.bs_binaries.clone(),
            bs_tails: self.bs_tails.clone(),
            bs_generals: self.bs_generals.clone(),
            bs_creates: self.bs_creates.clone(),
            record_defs: self.record_defs.clone(),
            native_record_ops: self.native_record_ops.clone(),
            nif_stub_entries: self.nif_stub_entries.clone(),
            md5: self.md5,
            fun_entry_id: self.fun_entry_id,
            raw_sha256: self.raw_sha256,
            attributes_lit: self.attributes_lit,
            compile_info_lit: self.compile_info_lit,
            has_debug_table: self.has_debug_table,
            line_breakpoints_instrumented: true,
            debug_line_sites: self.debug_line_sites.clone(),
            cow_line_debug: true,
            cow_line_sites: alloc_code_slice(&sites),
            debug_info_lit: self.debug_info_lit,
            coverage: self.coverage.clone(),
            lit_table_roots: self.lit_table_roots.clone(),
            imports_table: self.imports_table.clone(),
            exports_table: self.exports_table.clone(),
            locals_table: self.locals_table.clone(),
            disasm_functions: self.disasm_functions.clone(),
            line_files: self.line_files.clone(),
            line_spans: self.line_spans.clone(),
            type_table: self.type_table.clone(),
            func_jit_slots,
            func_fast_rx_ptrs,
            func_jit_keepalives,
            pending_func_tierup: AtomicU32::new(u32::MAX),
            module_rx_entry_ptr: AtomicU64::new(0),
            jit_keepalive: std::sync::OnceLock::new(),
            whole_module_claim: AtomicU8::new(WHOLE_MODULE_REFUSED),
            jit_state: std::sync::Mutex::default(),
            ic_count: self.ic_count,
            x_regs_needed: self.x_regs_needed,
        })
    }

    /// Returns the latest span within `min_pc..=pc`, including a recorded line zero.
    /// The span must name a file present in the line table with a valid UTF-8 path.
    pub fn location_at_pc(&self, pc: u32, min_pc: u32) -> Option<(&str, u32)> {
        if self.line_spans.is_empty() {
            return None;
        }
        let idx = self.line_spans.partition_point(|e| e.pc <= pc);
        if idx == 0 {
            return None;
        }
        let span = self.line_spans[idx - 1];
        if span.pc < min_pc {
            return None;
        }
        let file = self.line_files.get(span.file_idx as usize)?;
        let file_str = core::str::from_utf8(file).ok()?;
        Some((file_str, span.line))
    }

    /// Attaches a host-supplied Gleam `.cache` module interface to the type table.
    /// The caller must supply the sidecar produced by the build of this module.
    #[cfg(feature = "loader")]
    pub fn attach_gleam_cache(
        &mut self,
        cache_bytes: &[u8],
        atoms: &dreamvm_core_word::AtomTable,
    ) -> Result<(), erly_syntax::gleam_cache::GleamCacheError> {
        self.attach_gleam_cache_with_deps(cache_bytes, &[], atoms)
    }

    /// Attaches a Gleam `.cache` sidecar with dependency sidecars for static import contracts.
    /// The caller must supply sidecars from the module's build and its matching dependencies.
    #[cfg(feature = "loader")]
    pub fn attach_gleam_cache_with_deps(
        &mut self,
        cache_bytes: &[u8],
        dep_cache_bytes: &[&[u8]],
        atoms: &dreamvm_core_word::AtomTable,
    ) -> Result<(), erly_syntax::gleam_cache::GleamCacheError> {
        let iface = erly_syntax::gleam_cache::parse(cache_bytes)?;
        let mut parsed_deps = Vec::with_capacity(dep_cache_bytes.len());
        for &raw in dep_cache_bytes {
            parsed_deps.push(erly_syntax::gleam_cache::parse(raw)?);
        }
        let dep_refs: Vec<&erly_syntax::gleam_cache::ModuleInterface> =
            parsed_deps.iter().collect();
        self.type_table
            .attach_gleam_interface(&iface, &dep_refs, &self.exports, atoms);
        Ok(())
    }

    /// Returns `true` when this module carries `-dreamvm_spec_verified(true)` in
    /// its `"Attr"` chunk (`{dreamvm_spec_verified, [true]}`) or has been stamped
    /// with [`type_table::TypeSourceFlags::SPEC_VERIFIED`] in `type_table`.
    #[must_use]
    pub fn is_spec_verified(&self, atoms: Option<&dreamvm_core_word::AtomTable>) -> bool {
        self.is_spec_verified_with_literals(&self.literal_pool, atoms)
    }

    /// Like [`Self::is_spec_verified`], reading `"Attr"` literals from `literal_words`
    /// when `type_table` has not yet cached the `"Attr"` result.
    #[must_use]
    pub fn is_spec_verified_with_literals(
        &self,
        literal_words: &[RawWord],
        atoms: Option<&dreamvm_core_word::AtomTable>,
    ) -> bool {
        let attr_verified = self.type_table.module_spec_verified.unwrap_or_else(|| {
            atoms.is_some_and(|atoms| {
                atoms.lookup("dreamvm_spec_verified").is_some_and(|key| {
                    attr_proplist_has_true(literal_words, self.attributes_lit, key, atoms)
                })
            })
        });
        if attr_verified {
            return true;
        }
        // Check only `eager_table()` (`"Attr"`, `"DrmT"`, Elixir `defstruct`, or already-distilled
        // `OnceLock`) so non-loop Tier-2 entry probes never decompress `"Dbgi"` eagerly.
        let tbl = self.type_table.eager_table();
        tbl.functions.iter().any(|f| {
            f.source
                .contains(type_table::TypeSourceFlags::SPEC_VERIFIED)
                || tbl.params_of(f).iter().any(|p| {
                    p.source
                        .contains(type_table::TypeSourceFlags::SPEC_VERIFIED)
                })
        })
    }
}

fn attr_proplist_has_true(
    lits: &[RawWord],
    list_word: RawWord,
    target_key_atom: u32,
    atoms: &dreamvm_core_word::AtomTable,
) -> bool {
    let mut cur = list_word;
    let mut steps = 0usize;
    while cur.tag() == dreamvm_core_word::TAG_CONS
        && cur.ptr_space() == SPACE_LITERAL
        && steps < 4096
    {
        steps += 1;
        let idx = cur.ptr_index();
        let Some(&head) = lits.get(idx) else {
            break;
        };
        let Some(&tail) = lits.get(idx + 1) else {
            break;
        };
        if head.tag() == dreamvm_core_word::TAG_TUPLE && head.ptr_space() == SPACE_LITERAL {
            let tidx = head.ptr_index();
            if let Some(&hdr) = lits.get(tidx)
                && (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
                && RawWord::header_payload(hdr.0) == 2
                && lits.get(tidx + 1).copied() == Some(RawWord::atom(target_key_atom))
                && let Some(&val) = lits.get(tidx + 2)
                && attr_val_is_true(lits, val, atoms)
            {
                return true;
            }
        }
        cur = tail;
    }
    false
}

fn attr_val_is_true(lits: &[RawWord], val: RawWord, atoms: &dreamvm_core_word::AtomTable) -> bool {
    let is_true_atom = |w: RawWord| -> bool {
        w == RawWord::atom(dreamvm_core_word::ATOM_TRUE)
            || w.as_atom().and_then(|id| atoms.resolve(id)).as_deref() == Some("true")
    };
    if is_true_atom(val) {
        return true;
    }
    let mut cur = val;
    let mut steps = 0usize;
    while cur.tag() == dreamvm_core_word::TAG_CONS && cur.ptr_space() == SPACE_LITERAL && steps < 64
    {
        steps += 1;
        let idx = cur.ptr_index();
        let Some(&head) = lits.get(idx) else {
            break;
        };
        let Some(&tail) = lits.get(idx + 1) else {
            break;
        };
        if is_true_atom(head) {
            return true;
        }
        cur = tail;
    }
    false
}

/// 2-generation `(curr, old, pending)` slot for a single module atom, plus optional
/// per-actor CoW `instrumented` variant routed exclusively to `DEBUG_BREAK` actors.
#[derive(Clone)]
pub struct ModuleGenerationSlot {
    pub epoch: Arc<ModuleEpoch>,
    pub curr: Option<(u32, Arc<CodeModule>)>,
    pub old: Option<(u32, Arc<CodeModule>)>,
    pub pending: Option<(u32, Arc<CodeModule>)>,
    pub instrumented: Option<Arc<CodeModule>>,
    pub on_load_owner_pid: Option<RawWord>,
    /// Where the module's code came from, when a load said so. It is published with the
    /// generation it names: [`CodeServer::commit_on_load`] makes the `pending` generation's
    /// origin this one inside the view it publishes, so a reader of an older view still
    /// sees the origin of the generation that view holds. Not part of a boot snapshot.
    origin: Option<Arc<LoadOrigin>>,
    /// The origin of the `pending` generation, claimed when it was staged.
    pending_origin: Option<Arc<LoadOrigin>>,
}

impl ModuleGenerationSlot {
    fn new() -> Self {
        Self {
            epoch: Arc::new(ModuleEpoch::new(1)),
            curr: None,
            old: None,
            pending: None,
            instrumented: None,
            on_load_owner_pid: None,
            origin: None,
            pending_origin: None,
        }
    }
}

/// Optional NIF `on_load` callback invoked during `erlang:load_nif/2`:
/// `(module_name, caller_pid, caller_heap, load_info_word, predecessor_has_nif)
/// -> Option<Result<(), RawWord>>`. `predecessor_has_nif` is true when the
/// generation being replaced already has a NIF library, which makes this an upgrade.
pub type NifOnLoadFn = Arc<
    dyn Fn(
            &str,
            RawWord,
            &mut dreamvm_core_heap::region::RegionOwner,
            RawWord,
            bool,
        ) -> Option<Result<(), RawWord>>
        + Send
        + Sync,
>;

/// Optional dev-mode `:erlang.load_nif/2` dynamic builder/loader callback:
/// `(module_name, nif_path_str, caller_pid, caller_heap, load_info_word, predecessor_has_nif)
/// -> Option<Result<(), RawWord>>`. `None` falls through to the ordinary NIF
/// route; `Some(Ok(()))` or `Some(Err(reason))` is the outcome `load_nif/2`
/// reports.
pub type DevNifLoadFn = Arc<
    dyn Fn(
            &str,
            &str,
            RawWord,
            &mut dreamvm_core_heap::region::RegionOwner,
            RawWord,
            bool,
        ) -> Option<Result<(), RawWord>>
        + Send
        + Sync,
>;

/// Maximum number of generation entries in the native epoch mirror.
/// Code server generation IDs can outgrow the mirror and use uncached lookup.
///
/// A newly constructed [`CodeServer`] reserves the full mirror up front;
/// `CodeServer::from_boot_snapshot` instead sizes it from the image's module
/// count plus capped headroom.
pub const MAX_MODULE_GENERATIONS: usize = 65_536;

/// Exports of `module` answered by the same exports of `target_module`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportRedirect {
    /// The module whose exports are redirected.
    pub module: u32,
    /// The redirected `(function, arity)` exports.
    pub functions: Vec<(u32, u8)>,
    /// The module that answers them.
    pub target_module: u32,
}

/// Callback invoked before admitting any runtime `.beam` binary (`code:load_binary/3`,
/// `erlang:load_module/2`, `erlang:prepare_loading/2`, or `CoreVm::load_bytes`).
/// Receives `(module_name, raw_beam_bytes, shadows_existing_module)` and returns
/// `Ok(())` to allow or `Err(reason_atom_name)` (e.g. `"sticky_directory"` or `"bad_signature"`).
///
/// `shadows_existing_module` is `true` when the module atom occupies a slot in
/// this VM's code view, including a slot retained by `delete_module`; it does
/// not promise currently callable code.
pub type CodeLoadPolicyHook =
    Arc<dyn Fn(&str, &[u8], bool) -> Result<(), &'static str> + Send + Sync>;

/// Audit callback invoked when dynamic NIF loading is rejected under `SandboxedIsolate`.
pub type NifRejectAuditHook = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Who put a directory on a [`CodeServer`]'s extra code path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodePathOrigin {
    /// The embedding host configured it.
    Host,
    /// Running code added it.
    Runtime,
}

const REENTRANT_FLAG_ALLOW: u8 = 1;
const REENTRANT_FLAG_ALLOW_THREAD: u8 = 2;

#[inline]
const fn pack_reentrant_flags(policy: &dreamvm_core_bif::SandboxPolicy) -> u8 {
    let mut flags = 0u8;
    if policy.allow_reentrant_bifs {
        flags |= REENTRANT_FLAG_ALLOW;
    }
    if policy.allow_reentrant_thread_bifs {
        flags |= REENTRANT_FLAG_ALLOW_THREAD;
    }
    flags
}

/// Shared VM-wide tables and atomic module-generation epochs retained across copy-on-write
/// [`CodeServer`] snapshots (`+S 1..32` zero-lock hot turns).
pub struct CodeServerShared {
    pub mod_gen_epochs: Box<[AtomicU64]>,
    pub ets: dreamvm_core_heap::ets::EtsRegistry,
    pub resources: dreamvm_core_heap::cold_resources::SharedColdResourceTable,
    /// Per-VM lazily initialized compiled regex program cache slot (opaque so
    /// `dreamvm-core-code` does not depend on `dreamvm-bif-stdlib`).
    pub regex_cache: std::sync::OnceLock<Arc<dyn core::any::Any + Send + Sync>>,
    /// The VM's typed Rust values, which its host closes once the VM has stopped.
    pub extensions: Arc<dreamvm_core_bif::VmExtensions>,
    /// The VM's global literal pool: every module's literals and every persistent term.
    pub literals: Arc<dreamvm_core_heap::literal_pool::LiteralPool>,
    pub persistent_terms: dreamvm_core_heap::persistent_term::CorePersistentTermTable,
    pub app_env: dreamvm_core_heap::app_env::AppEnvTable,
    pub nodes: Arc<dreamvm_core_word::NodeIdentityTable>,
    /// Each published generation's fun identities, which term order reads
    /// through the VM's `AtomTable`.
    pub fun_identities: Arc<dreamvm_core_word::FunIdentityTable>,
    pub local_vm_id: std::sync::RwLock<dreamvm_core_heap::etf_wire::VmIdentity>,
    pub real_application_controller: core::sync::atomic::AtomicBool,
    /// Exports of one module answered by another, set once per VM (see
    /// [`CodeServer::set_export_redirect`]).
    export_redirect: std::sync::OnceLock<ExportRedirect>,
    nif_on_load: std::sync::RwLock<Option<NifOnLoadFn>>,
    dev_reload_enabled: core::sync::atomic::AtomicBool,
    dev_epoch: AtomicU64,
    dev_nif_loader: std::sync::RwLock<Option<DevNifLoadFn>>,
    /// Packages whose NIF surface DREAM served for a successful `load_nif/2`.
    observed_nif_interceptions: std::sync::Mutex<std::collections::BTreeSet<&'static str>>,
    breakpoints: breakpoints::BreakpointTable,
    on_load_requests: breakpoints::OnLoadRequests,
    line_breakpoints: line_breakpoints::LineBreakpoints,
    cow_line_breakpoints: line_breakpoints::LineBreakpoints,
    cow_instrumented_by_mod: std::sync::RwLock<HashMap<u32, (u32, Arc<CodeModule>)>>,
    cow_by_gen: std::sync::OnceLock<Box<[std::sync::OnceLock<Arc<CodeModule>>]>>,
    /// `erl_debugger` support flags and the registered debugger.
    pub debugger: debugger::DebuggerSupport,
    autoloader: std::sync::RwLock<Option<BeamAutoloadFn>>,
    /// The last successful byte lookup path for each module, for `init:fetch_loaded/0`.
    /// A module whose current generation has its own origin reports that instead.
    autoload_paths: std::sync::RwLock<HashMap<u32, String>>,
    /// Where each queued `code:load_binary/3` says its module came from, until the
    /// coordinator pops the load.
    pending_origins: std::sync::Mutex<HashMap<CodeOpReceiptKey, (u32, LoadOrigin)>>,
    /// The origin of the load the coordinator is installing for a module, which staging claims
    /// for the generation it stages. The receipt names the load it belongs to; a path an
    /// autoload read has none.
    installing_origins: std::sync::Mutex<HashMap<u32, (Option<CodeOpReceiptKey>, LoadOrigin)>>,
    /// Set once OTP's `code_server` has fetched init's loaded modules: from then on it,
    /// reached through `error_handler`, loads code, as in ERTS.
    autoload_handed_off: core::sync::atomic::AtomicBool,
    /// Set by [`CodeServer::keep_autoload`].
    autoload_kept: core::sync::atomic::AtomicBool,
    /// Set once OTP's `code_server` has fetched init's loaded modules.
    code_server_started: core::sync::atomic::AtomicBool,
    /// Lambda tables of purged generations, by module id. They grow with each purge of a
    /// module that defines funs; see the crate scope doc.
    retired_lambdas: std::sync::RwLock<HashMap<u32, Arc<RetiredLambdas>>>,
    /// The first generation published for each `(module, md5)`: the fun entry its funs,
    /// and every later load of the same code's funs, name (see `CodeModule::fun_entry_id`).
    fun_entries: std::sync::RwLock<HashMap<(u32, [u8; 16]), u32>>,
    failed_autoloads: std::sync::RwLock<std::collections::HashSet<u32>>,
    /// Changes under the `autoload_source_lock` and `failed_autoloads` locks.
    autoload_source_version: AtomicU64,
    /// See [`CodeServer::autoload_source_lock`]. Taken before the locks of the autoloader,
    /// the extra code path and the failed autoloads.
    autoload_source_lock: Arc<std::sync::Mutex<()>>,
    /// Modules whose autoloaded image's `on_load` did not return `ok`.
    failed_on_loads: std::sync::RwLock<std::collections::HashSet<u32>>,
    /// Export stubs created by `make_fun/3`, distribution, or trusted `binary_to_term`
    /// while no code change is in progress. See [`CodeServer::make_export_stub`]
    /// for the operations that merge them into the code view.
    staged_export_stubs: std::sync::Mutex<std::collections::HashSet<(u32, u32, u8)>>,
    /// Extra code path directories in lookup order, each with who added it.
    dynamic_code_paths: std::sync::RwLock<Vec<(String, CodePathOrigin)>>,
    staged_binary_loads: std::sync::Mutex<std::collections::VecDeque<StagedBinaryLoad>>,
    has_staged_loads: core::sync::atomic::AtomicBool,
    staged_code_ops: std::sync::Mutex<std::collections::VecDeque<StagedCodeOp>>,
    has_staged_code_ops: core::sync::atomic::AtomicBool,
    next_code_op_id: AtomicU64,
    code_op_receipts: CodeOpReceipts,
    purge_prepared: std::sync::Mutex<Option<u32>>,
    started_apps: std::sync::RwLock<std::collections::HashSet<u32>>,
    init_args: std::sync::RwLock<Vec<(String, Vec<Vec<String>>)>>,
    plain_args: std::sync::RwLock<Vec<String>>,
    halt_slogan: std::sync::Mutex<Option<String>>,
    /// Set while OTP's `init:boot/1` script is executing so one-shot boot functions do not
    /// flood the background JIT compiler before application code starts.
    boot_in_progress: core::sync::atomic::AtomicBool,
    /// Set when OTP's `init` reports `started` (see [`CodeServer::set_boot_started`]).
    boot_started: core::sync::atomic::AtomicBool,
    host_writer: std::sync::RwLock<Option<HostWriteFn>>,
    virtual_reader: std::sync::RwLock<Option<VirtualReadFn>>,
    virtual_stat: std::sync::RwLock<Option<VirtualStatFn>>,
    pub backtrace_depth: AtomicU32,
    pub min_heap_size: core::sync::atomic::AtomicUsize,
    pub min_bin_vheap_size: core::sync::atomic::AtomicUsize,
    pub fullsweep_after: core::sync::atomic::AtomicUsize,
    /// The VM's scheduler count (OTP `erts_no_schedulers`), which sizes a
    /// `write_concurrency` counters array. Its schedulers record it as they start.
    pub schedulers: core::sync::atomic::AtomicUsize,
    /// Process collections this VM has run, and the words they reclaimed
    /// (`statistics(garbage_collection)`).
    gc_collections: AtomicU64,
    gc_words_reclaimed: AtomicU64,
    /// `erlang:system_flag(max_heap_size, _)`: the [`MaxHeapSize::pack`] default
    /// for new processes and the base flags of an integer `max_heap_size`.
    pub max_heap_size: AtomicU64,
    /// `erlang:system_flag(scheduler_bind_type, _)`: a
    /// [`cpu_topology::SCHEDULER_BIND_TYPES`] index. Schedulers do not bind to CPUs.
    pub scheduler_bind_type: core::sync::atomic::AtomicU8,
    /// `erlang:system_flag(outstanding_system_requests_limit, _)`; `0` is OTP's
    /// default of two per scheduler.
    pub outstanding_system_requests_limit: core::sync::atomic::AtomicUsize,
    /// `erts_debug:set_internal_state(available_internal_state, _)`.
    pub available_internal_state: core::sync::atomic::AtomicBool,
    pub system_logger: AtomicU64,
    /// This VM's `init` process, OTP's `erts_init_process_id`: the first process
    /// registered as `init` (`init:boot/1` registers itself before running any
    /// other code). Unregistering, re-registering, or its exit never replace it.
    /// Every local fun reports it from `erlang:fun_info(F, pid)` and carries it as
    /// its creator on the wire.
    pub boot_init: std::sync::OnceLock<dreamvm_core_word::RawWord>,
    /// This VM's `erts_literal_area_collector` process, the first one started as a
    /// system process (`erl_init.c` starts it at boot). Only it may call the
    /// collector's BIFs, and it receives one `copy_literals` message per retired
    /// literal area.
    pub literal_area_collector: std::sync::OnceLock<dreamvm_core_word::RawWord>,
    pub defined_cpu_topology: std::sync::RwLock<Option<cpu_topology::CpuTopology>>,
    code_load_policy: std::sync::RwLock<Option<CodeLoadPolicyHook>>,
    deny_dynamic_nifs: core::sync::atomic::AtomicBool,
    nif_reject_audit: std::sync::RwLock<Option<NifRejectAuditHook>>,
    strict_reload_types: core::sync::atomic::AtomicBool,
    reverse_import_contracts:
        std::sync::RwLock<HashMap<(u32, u32, u8), Vec<type_table::BoundReverseImport>>>,
    reload_signature_warnings: std::sync::Mutex<Vec<type_table::IncompatibleSignatureError>>,
    behaviour_warnings: std::sync::Mutex<Vec<type_table::BehaviourCheckWarning>>,
    #[cfg(feature = "loader")]
    prelowered_modules: std::sync::Mutex<PreloweredModuleMap>,
    #[cfg(feature = "loader")]
    has_prelowered_modules: core::sync::atomic::AtomicBool,
    from_boot_snapshot: core::sync::atomic::AtomicBool,
    coverage_mode: core::sync::atomic::AtomicU8,
    default_off_heap_message_queue: core::sync::atomic::AtomicBool,
    sandbox_is_trusted: core::sync::atomic::AtomicBool,
    sandbox_surface: core::sync::atomic::AtomicU8,
    reentrant_flags: core::sync::atomic::AtomicU8,
    bif_visibility: [AtomicU64; 16],
    has_allowed_modules: core::sync::atomic::AtomicBool,
    sandbox_policy: std::sync::RwLock<dreamvm_core_bif::SandboxPolicy>,
}

#[cfg(feature = "loader")]
type PreloweredModuleMap = HashMap<[u8; 32], (beam_loader::LoadOptions, Box<CodeModule>)>;

const NUM_OTP_HEAP_SIZES: usize = 137;
const OTP_HEAP_SIZE_MAX_WORDS: usize = (1u64 << 53) as usize / 8;

const fn build_otp_heap_sizes() -> [usize; NUM_OTP_HEAP_SIZES] {
    let mut sizes = [0usize; NUM_OTP_HEAP_SIZES];
    sizes[0] = 12;
    sizes[1] = 38;
    let mut i = 2;
    while i < 23 {
        sizes[i] = sizes[i - 1] + sizes[i - 2] + 1;
        i += 1;
    }
    while i < NUM_OTP_HEAP_SIZES {
        let next = sizes[i - 1] + sizes[i - 1] / 5;
        assert!(
            next <= OTP_HEAP_SIZE_MAX_WORDS,
            "heap_sizes entry exceeds OTP max"
        );
        sizes[i] = next;
        i += 1;
    }
    sizes
}

const OTP_HEAP_SIZES: [usize; NUM_OTP_HEAP_SIZES] = build_otp_heap_sizes();

/// OTP 29 64-bit `heap_sizes[]` growth table (`137` entries).
#[inline]
pub fn otp_heap_sizes() -> &'static [usize] {
    &OTP_HEAP_SIZES
}

/// Rounds up to a size in OTP's heap-growth table. Requests above the table's
/// maximum saturate at its final entry.
#[inline]
pub fn otp_next_heap_size(requested: usize) -> usize {
    let idx = OTP_HEAP_SIZES.partition_point(|&s| s < requested);
    OTP_HEAP_SIZES
        .get(idx)
        .copied()
        .unwrap_or(OTP_HEAP_SIZES[NUM_OTP_HEAP_SIZES - 1])
}

static NEXT_CS_VIEW_STAMP: AtomicU64 = AtomicU64::new(1);

/// A view of the VM's current and old module generations. Pending `on_load`
/// code is visible to its owner until it commits. External callers see the
/// current generation or wait for an initial load.
///
/// Cloning copies the view's generation indexes and retains the module owners
/// and [`CodeServerShared`]. The shared owner holds the VM's registries, hooks,
/// and generation epoch mirrors. Boot restore creates a new shared owner.
#[derive(Clone)]
pub struct CodeServer {
    epoch: u64,
    view_stamp: u64,
    view_version: u64,
    slots: HashMap<u32, ModuleGenerationSlot>,
    modules_by_id: Vec<Option<Arc<CodeModule>>>,
    /// The module each id was allocated for; it survives the id's purge.
    module_atoms_by_id: Vec<u32>,
    pending_on_load_count: usize,
    /// Old generations a purge is checking, closed to new callers (see
    /// [`Self::begin_purge`]).
    purging: Vec<u32>,
    /// The literal pool version that resolves every module this version holds. Loading
    /// a module does not publish its literals; the first reader that needs them does
    /// ([`Self::global_literals`]), so loads between two turns share one publication.
    global_lit_version: u64,
    /// Permanent identities from prior exports, staged imports and literal
    /// external funs, `make_fun/3`, distribution, and trusted `binary_to_term`.
    active_export_stubs: Arc<std::collections::HashSet<(u32, u32, u8)>>,
    pub shared: Arc<CodeServerShared>,
}

impl core::ops::Deref for CodeServer {
    type Target = CodeServerShared;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}

impl Default for CodeServer {
    fn default() -> Self {
        Self::new()
    }
}

/// Drops generation `mod_id`'s code, retaining its lambda table for the funs that name it.
fn retire_generation(
    modules_by_id: &mut [Option<Arc<CodeModule>>],
    shared: &CodeServerShared,
    mod_id: u32,
) {
    let Some(module) = modules_by_id
        .get_mut(mod_id as usize)
        .and_then(Option::take)
    else {
        return;
    };
    // OTP queues the retired code's literal area for the collector (`purge_module`); a
    // failed `on_load` module is purged the same way (`prepare_on_load`).
    if let Some(base) = module.literal_block {
        shared.literals.retire(base);
    }
    if !module.lambdas.is_empty() {
        let retired = RetiredLambdas {
            module: module.name_atom,
            md5: module.md5,
            lambdas: module.lambdas.iter().copied().collect(),
        };
        shared
            .retired_lambdas
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(mod_id, Arc::new(retired));
    }
}

impl CodeServerShared {
    /// Takes the origin the load now being staged for `module` brought, if it brought one.
    fn claim_installing_origin(&self, module: u32) -> Option<Arc<LoadOrigin>> {
        let (_, origin) = self
            .installing_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&module)?;
        Some(Arc::new(origin))
    }

    /// Forgets an operation whose caller stopped waiting, with any answer it already has.
    ///
    /// A load still queued keeps its origin: it installs whether or not its caller waits.
    pub fn discard_code_op_outcome(&self, key: CodeOpReceiptKey) {
        self.code_op_receipts.discard(key);
    }
}

impl CodeServer {
    /// Counts one process collection that reclaimed `words`.
    pub fn record_garbage_collection(&self, words: u64) {
        self.gc_collections
            .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        self.gc_words_reclaimed
            .fetch_add(words, core::sync::atomic::Ordering::Relaxed);
    }

    /// `(collections, words_reclaimed)` across every process of this VM, as
    /// `statistics(garbage_collection)` reports them (`erts_gc_info`, erl_gc.c).
    /// The two totals are sampled independently, so under parallel collection
    /// a reader can observe them at different progress points; each is a
    /// truthful cumulative total.
    #[must_use]
    pub fn garbage_collection_stats(&self) -> (u64, u64) {
        (
            self.gc_collections
                .load(core::sync::atomic::Ordering::Relaxed),
            self.gc_words_reclaimed
                .load(core::sync::atomic::Ordering::Relaxed),
        )
    }

    /// The system `max_heap_size` default (`erlang:system_flag(max_heap_size, _)`).
    #[must_use]
    pub fn system_max_heap_size(&self) -> MaxHeapSize {
        MaxHeapSize::unpack(
            self.max_heap_size
                .load(core::sync::atomic::Ordering::Acquire),
        )
    }

    pub fn new() -> Self {
        Self::with_node_table(Arc::new(dreamvm_core_word::NodeIdentityTable::new()))
    }

    /// A code server whose BEAM code names remote nodes through `nodes`, so a
    /// VM's distribution layer can share the same table. Construction
    /// initializes the table for a new VM: its local identity becomes
    /// `nonode@nohost` with creation 0, replacing any previous setting. A host
    /// that shares the table with other VM support applies its configured
    /// identity after construction.
    pub fn with_node_table(nodes: Arc<dreamvm_core_word::NodeIdentityTable>) -> Self {
        nodes.set_local("nonode@nohost", 0);
        let literals = Arc::new(dreamvm_core_heap::literal_pool::LiteralPool::new());
        let global_lit_version = literals.version();
        let mod_gen_epochs: Box<[AtomicU64]> = (0..MAX_MODULE_GENERATIONS)
            .map(|_| AtomicU64::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            epoch: 1,
            view_stamp: NEXT_CS_VIEW_STAMP.fetch_add(1, Ordering::Relaxed),
            view_version: 1,
            slots: HashMap::new(),
            modules_by_id: Vec::new(),
            module_atoms_by_id: Vec::new(),
            pending_on_load_count: 0,
            purging: Vec::new(),
            global_lit_version,
            active_export_stubs: Arc::new(std::collections::HashSet::new()),
            shared: Arc::new(CodeServerShared {
                mod_gen_epochs,
                ets: dreamvm_core_heap::ets::EtsRegistry::new(),
                resources: dreamvm_core_heap::cold_resources::SharedColdResourceTable::new(),
                regex_cache: std::sync::OnceLock::new(),
                extensions: Arc::default(),
                persistent_terms:
                    dreamvm_core_heap::persistent_term::CorePersistentTermTable::with_literals(
                        Arc::clone(&literals),
                    ),
                literals,
                app_env: dreamvm_core_heap::app_env::AppEnvTable::new(),
                nodes,
                fun_identities: Arc::default(),
                local_vm_id: std::sync::RwLock::new(dreamvm_core_heap::etf_wire::VmIdentity {
                    node_atom_id: 0,
                    node_name: "nonode@nohost".to_owned(),
                    creation: 0,
                }),
                real_application_controller: core::sync::atomic::AtomicBool::new(false),
                export_redirect: std::sync::OnceLock::new(),
                nif_on_load: std::sync::RwLock::new(None),
                dev_reload_enabled: core::sync::atomic::AtomicBool::new(false),
                dev_epoch: AtomicU64::new(1),
                dev_nif_loader: std::sync::RwLock::new(None),
                observed_nif_interceptions: std::sync::Mutex::new(std::collections::BTreeSet::new()),
                breakpoints: breakpoints::BreakpointTable::default(),
                on_load_requests: breakpoints::OnLoadRequests::default(),
                line_breakpoints: line_breakpoints::LineBreakpoints::default(),
                cow_line_breakpoints: line_breakpoints::LineBreakpoints::default(),
                cow_instrumented_by_mod: std::sync::RwLock::new(HashMap::new()),
                cow_by_gen: std::sync::OnceLock::new(),
                debugger: debugger::DebuggerSupport::default(),
                autoloader: std::sync::RwLock::new(None),
                autoload_paths: std::sync::RwLock::new(HashMap::new()),
                pending_origins: std::sync::Mutex::new(HashMap::new()),
                installing_origins: std::sync::Mutex::new(HashMap::new()),
                autoload_handed_off: core::sync::atomic::AtomicBool::new(false),
                autoload_kept: core::sync::atomic::AtomicBool::new(false),
                code_server_started: core::sync::atomic::AtomicBool::new(false),
                retired_lambdas: std::sync::RwLock::new(HashMap::new()),
                fun_entries: std::sync::RwLock::new(HashMap::new()),
                failed_autoloads: std::sync::RwLock::new(std::collections::HashSet::new()),
                autoload_source_version: AtomicU64::new(0),
                autoload_source_lock: Arc::default(),
                failed_on_loads: std::sync::RwLock::new(std::collections::HashSet::new()),
                staged_export_stubs: std::sync::Mutex::new(std::collections::HashSet::new()),
                dynamic_code_paths: std::sync::RwLock::new(Vec::new()),
                staged_binary_loads: std::sync::Mutex::new(std::collections::VecDeque::new()),
                has_staged_loads: core::sync::atomic::AtomicBool::new(false),
                staged_code_ops: std::sync::Mutex::new(std::collections::VecDeque::new()),
                has_staged_code_ops: core::sync::atomic::AtomicBool::new(false),
                next_code_op_id: AtomicU64::new(1),
                code_op_receipts: CodeOpReceipts::default(),
                purge_prepared: std::sync::Mutex::new(None),
                started_apps: std::sync::RwLock::new(std::collections::HashSet::new()),
                init_args: std::sync::RwLock::new(Vec::new()),
                plain_args: std::sync::RwLock::new(Vec::new()),
                halt_slogan: std::sync::Mutex::new(None),
                boot_in_progress: core::sync::atomic::AtomicBool::new(false),
                boot_started: core::sync::atomic::AtomicBool::new(false),
                host_writer: std::sync::RwLock::new(None),
                virtual_reader: std::sync::RwLock::new(None),
                virtual_stat: std::sync::RwLock::new(None),
                backtrace_depth: AtomicU32::new(8),
                min_heap_size: core::sync::atomic::AtomicUsize::new(233),
                min_bin_vheap_size: core::sync::atomic::AtomicUsize::new(46_422),
                fullsweep_after: core::sync::atomic::AtomicUsize::new(65_535),
                schedulers: core::sync::atomic::AtomicUsize::new(1),
                gc_collections: AtomicU64::new(0),
                gc_words_reclaimed: AtomicU64::new(0),
                max_heap_size: AtomicU64::new(MaxHeapSize::DEFAULT.pack()),
                scheduler_bind_type: core::sync::atomic::AtomicU8::new(0),
                outstanding_system_requests_limit: core::sync::atomic::AtomicUsize::new(0),
                available_internal_state: core::sync::atomic::AtomicBool::new(false),
                system_logger: AtomicU64::new(0),
                boot_init: std::sync::OnceLock::new(),
                literal_area_collector: std::sync::OnceLock::new(),
                defined_cpu_topology: std::sync::RwLock::new(None),
                code_load_policy: std::sync::RwLock::new(None),
                deny_dynamic_nifs: core::sync::atomic::AtomicBool::new(false),
                nif_reject_audit: std::sync::RwLock::new(None),
                strict_reload_types: core::sync::atomic::AtomicBool::new(false),
                reverse_import_contracts: std::sync::RwLock::new(HashMap::new()),
                reload_signature_warnings: std::sync::Mutex::new(Vec::new()),
                behaviour_warnings: std::sync::Mutex::new(Vec::new()),
                #[cfg(feature = "loader")]
                prelowered_modules: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "loader")]
                has_prelowered_modules: core::sync::atomic::AtomicBool::new(false),
                from_boot_snapshot: core::sync::atomic::AtomicBool::new(false),
                coverage_mode: core::sync::atomic::AtomicU8::new(CoverageMode::None as u8),
                default_off_heap_message_queue: core::sync::atomic::AtomicBool::new(false),
                sandbox_is_trusted: core::sync::atomic::AtomicBool::new(true),
                sandbox_surface: core::sync::atomic::AtomicU8::new(
                    dreamvm_core_bif::SandboxSurface::TrustedNode as u8,
                ),
                reentrant_flags: core::sync::atomic::AtomicU8::new(pack_reentrant_flags(
                    &dreamvm_core_bif::SandboxPolicy::trusted_node(),
                )),
                bif_visibility: [const { AtomicU64::new(u64::MAX) }; 16],
                has_allowed_modules: core::sync::atomic::AtomicBool::new(false),
                sandbox_policy: std::sync::RwLock::new(
                    dreamvm_core_bif::SandboxPolicy::trusted_node(),
                ),
            }),
        }
    }

    /// Installs a runtime code-load policy hook (`FrozenBootOnly` or `Ed25519Signed`).
    pub fn set_code_load_policy(&self, hook: Option<CodeLoadPolicyHook>) {
        let previous = core::mem::replace(
            &mut *self
                .shared
                .code_load_policy
                .write()
                .unwrap_or_else(|e| e.into_inner()),
            hook,
        );
        drop(previous);
    }

    /// Evaluates the configured code-load policy for `mod_name` (`mod_atom`).
    pub fn check_code_load_policy(
        &self,
        mod_atom: u32,
        mod_name: &str,
        bytes: &[u8],
    ) -> Result<(), &'static str> {
        let hook = self
            .shared
            .code_load_policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(policy) = hook else {
            return Ok(());
        };
        let shadows = self.slots.contains_key(&mod_atom);
        policy(mod_name, bytes, shadows)
    }

    /// Configures unconditional denial of dynamic `erlang:load_nif/2` calls (`SandboxedIsolate`).
    /// Configure the flag and its observer during setup if calls must see them as a pair.
    pub fn set_deny_dynamic_nifs(&self, deny: bool, audit: Option<NifRejectAuditHook>) {
        self.shared
            .deny_dynamic_nifs
            .store(deny, core::sync::atomic::Ordering::Release);
        let previous = {
            let mut hook = self
                .shared
                .nif_reject_audit
                .write()
                .unwrap_or_else(|e| e.into_inner());
            core::mem::replace(&mut *hook, audit)
        };
        drop(previous);
    }

    /// Returns `true` when dynamic `erlang:load_nif/2` is denied by isolate capability policy.
    #[inline]
    pub fn is_dynamic_nif_denied(&self) -> bool {
        self.shared
            .deny_dynamic_nifs
            .load(core::sync::atomic::Ordering::Acquire)
    }

    /// Emits a `CodeLoadRejected` audit record when a sandboxed isolate rejects `load_nif/2`.
    pub fn note_nif_load_rejected(&self, mod_name: &str, path: &str) {
        let audit = self
            .shared
            .nif_reject_audit
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(cb) = audit {
            cb(mod_name, path);
        }
    }

    /// Captures the code tables used by a boot image. Take the snapshot between
    /// turns with no pending loads, retained purged fun owners, or in-flight
    /// code operations. Portable images omit debugger state, coverage tables,
    /// and native entries.
    #[must_use]
    pub fn export_boot_snapshot(&self) -> snapshot_codec::CodeServerBootSnapshot {
        let (lit_snap, literal_blocks) = self.shared.literals.export_boot_snapshot();
        let persistent_terms = self.shared.persistent_terms.export_boot_snapshot();
        let app_env = self.shared.app_env.export_boot_snapshot();
        let mut slots: Vec<snapshot_codec::BootSlotEntry> = self
            .slots
            .iter()
            .map(|(&mod_atom, slot)| snapshot_codec::BootSlotEntry {
                mod_atom,
                epoch: slot.epoch.get(),
                curr_mod_id: slot.curr.as_ref().map(|&(id, _)| id),
                old_mod_id: slot.old.as_ref().map(|&(id, _)| id),
            })
            .collect();
        slots.sort_unstable_by_key(|s| s.mod_atom);

        let mut fun_entries: Vec<((u32, [u8; 16]), u32)> = self
            .shared
            .fun_entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(&k, &v)| (k, v))
            .collect();
        fun_entries.sort_unstable_by_key(|&(k, _)| k);

        let mut retired_lambdas: Vec<(u32, Arc<RetiredLambdas>)> = self
            .shared
            .retired_lambdas
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(&k, v)| (k, Arc::clone(v)))
            .collect();
        retired_lambdas.sort_unstable_by_key(|&(k, _)| k);

        let referenced_fun_ids: std::collections::HashSet<u32> = fun_entries
            .iter()
            .map(|&(_, id)| id)
            .chain(retired_lambdas.iter().map(|&(id, _)| id))
            .collect();

        let mut fun_identities = Vec::new();
        for (mod_id, opt) in self.modules_by_id.iter().enumerate() {
            let id = mod_id as u32;
            if (opt.is_some() || referenced_fun_ids.contains(&id))
                && let Some(fi) = self.shared.fun_identities.get(id)
            {
                fun_identities.push((id, fi.clone()));
            }
        }

        let mut started_apps: Vec<u32> = self
            .shared
            .started_apps
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect();
        started_apps.sort_unstable();

        let mut autoload_paths: Vec<(u32, String)> = self
            .shared
            .autoload_paths
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(&k, v)| (k, v.clone()))
            .collect();
        autoload_paths.sort_unstable_by_key(|(k, _)| *k);

        snapshot_codec::CodeServerBootSnapshot {
            epoch: self.epoch,
            modules_by_id: self.modules_by_id.clone(),
            module_atoms_by_id: self.module_atoms_by_id.clone(),
            slots,
            active_export_stubs: (*self.active_export_stubs).clone(),
            fun_entries,
            fun_identities,
            retired_lambdas,
            literal_words: lit_snap.to_vec(),
            literal_blocks,
            persistent_terms,
            app_env,
            started_apps,
            autoload_paths,
            autoload_handed_off: self.autoload_handed_off(),
            autoload_kept: self
                .shared
                .autoload_kept
                .load(core::sync::atomic::Ordering::Acquire),
            code_server_started: self.code_server_started(),
            boot_started: self.boot_started(),
            export_redirect: self.shared.export_redirect.get().cloned(),
            boot_init: self.shared.boot_init.get().copied(),
            literal_area_collector: self.shared.literal_area_collector.get().copied(),
            system_logger: self
                .shared
                .system_logger
                .load(core::sync::atomic::Ordering::Acquire),
            init_args: self.all_init_args(),
            plain_args: self.plain_init_args(),
        }
    }

    /// Restores the boot code tables with private slot epochs. Isolates also
    /// receive private inline caches.
    #[must_use]
    pub fn from_boot_snapshot(
        mut input: snapshot_codec::CodeServerRestoreInput<'_>,
        resources: dreamvm_core_heap::cold_resources::SharedColdResourceTable,
        resolve_cold: impl Fn(
            dreamvm_core_heap::cold_resources::ColdHandleId,
        ) -> Option<dreamvm_core_heap::cold_resources::ColdRef>,
    ) -> Self {
        let nodes = Arc::new(dreamvm_core_word::NodeIdentityTable::new());
        nodes.set_local("nonode@nohost", 0);
        let literals = input.build_literal_pool();
        let lit_snap = literals.snapshot();
        let global_lit_version = lit_snap.version();
        let persistent_terms =
            dreamvm_core_heap::persistent_term::CorePersistentTermTable::with_literals(Arc::clone(
                &literals,
            ));
        persistent_terms.restore_boot_snapshot(
            input.persistent_terms,
            global_lit_version,
            &resolve_cold,
        );
        let app_env = dreamvm_core_heap::app_env::AppEnvTable::new();
        app_env.restore_boot_snapshot(core::mem::take(&mut input.app_env));

        let fun_identities = Arc::new(dreamvm_core_word::FunIdentityTable::default());
        for (mod_id, fi) in input.fun_identities {
            fun_identities.record(*mod_id, fi.clone());
        }
        for (idx, opt) in input.modules_by_id.iter().enumerate() {
            let Some(m) = opt else {
                continue;
            };
            let mod_id = idx as u32;
            for (pass, target_id) in [mod_id, m.fun_entry_id].into_iter().enumerate() {
                if (pass == 1 && target_id == mod_id) || target_id == u32::MAX {
                    continue;
                }
                if fun_identities.get(target_id).is_none() {
                    fun_identities.record(
                        target_id,
                        dreamvm_core_word::FunIdentity {
                            module_atom: m.name_atom,
                            uniq: m.md5,
                            lambdas: m
                                .lambdas
                                .iter()
                                .map(|lambda| dreamvm_core_word::FunLambda {
                                    index: lambda.index as i32,
                                    old_uniq: lambda.old_uniq as i32,
                                    arity: lambda.arity,
                                })
                                .collect(),
                        },
                    );
                }
            }
        }
        for (mod_id, rl) in input.retired_lambdas {
            if fun_identities.get(*mod_id).is_none() {
                fun_identities.record(
                    *mod_id,
                    dreamvm_core_word::FunIdentity {
                        module_atom: rl.module,
                        uniq: rl.md5,
                        lambdas: rl
                            .lambdas
                            .iter()
                            .map(|lambda| dreamvm_core_word::FunLambda {
                                index: lambda.index as i32,
                                old_uniq: lambda.old_uniq as i32,
                                arity: lambda.arity,
                            })
                            .collect(),
                    },
                );
            }
        }

        let gen_epoch_cap = (input.modules_by_id.len() + 512).min(MAX_MODULE_GENERATIONS);
        let mod_gen_epochs: Box<[AtomicU64]> = (0..gen_epoch_cap)
            .map(|_| AtomicU64::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();

        let modules_by_id: Vec<_> = input
            .modules_by_id
            .iter()
            .map(|module| {
                let module = module.as_ref()?;
                if input.isolate_fresh_ics {
                    let mut cloned = module.clone_with_fresh_ics();
                    cloned.literal_pool = LiteralSnapshot::empty();
                    Some(Arc::new(cloned))
                } else {
                    Some(Arc::clone(module))
                }
            })
            .collect();
        let mut slots = HashMap::with_capacity(input.slots.len());
        for s in input.slots {
            let find_module = |id| {
                let m = modules_by_id.get(id as usize)?.as_ref()?;
                Some((id, Arc::clone(m)))
            };
            let slot = ModuleGenerationSlot {
                epoch: Arc::new(ModuleEpoch::new(s.epoch.max(1))),
                curr: s.curr_mod_id.and_then(find_module),
                old: s.old_mod_id.and_then(find_module),
                pending: None,
                on_load_owner_pid: None,
                instrumented: None,
                origin: None,
                pending_origin: None,
            };
            Self::sync_slot_gen_epochs(&slot, &mod_gen_epochs);
            slots.insert(s.mod_atom, slot);
        }

        let mut retired_lambdas: HashMap<u32, Arc<RetiredLambdas>> = input
            .retired_lambdas
            .iter()
            .map(|(id, rl)| (*id, Arc::clone(rl)))
            .collect();
        for (idx, opt) in modules_by_id.iter().enumerate() {
            let Some(m) = opt else {
                continue;
            };
            let mod_id = idx as u32;
            if m.fun_entry_id != mod_id
                && modules_by_id
                    .get(m.fun_entry_id as usize)
                    .and_then(|o| o.as_ref())
                    .is_none()
                && !m.lambdas.is_empty()
            {
                retired_lambdas.entry(m.fun_entry_id).or_insert_with(|| {
                    Arc::new(RetiredLambdas {
                        module: m.name_atom,
                        md5: m.md5,
                        lambdas: m.lambdas.iter().copied().collect(),
                    })
                });
            }
        }
        let fun_entries: HashMap<(u32, [u8; 16]), u32> = input
            .fun_entries
            .iter()
            .copied()
            .filter(|&(_, entry_id)| {
                modules_by_id
                    .get(entry_id as usize)
                    .and_then(|o| o.as_ref())
                    .is_some()
                    || fun_identities.get(entry_id).is_some()
            })
            .collect();

        let export_redirect = std::sync::OnceLock::new();
        if let Some(er) = input.export_redirect {
            let _ = export_redirect.set(er);
        }
        let boot_init = std::sync::OnceLock::new();
        if let Some(bi) = input.boot_init {
            let _ = boot_init.set(bi);
        }
        let literal_area_collector = std::sync::OnceLock::new();
        if let Some(lac) = input.literal_area_collector {
            let _ = literal_area_collector.set(lac);
        }

        Self {
            epoch: input.epoch.max(1),
            view_stamp: NEXT_CS_VIEW_STAMP.fetch_add(1, Ordering::Relaxed),
            view_version: 1,
            slots,
            modules_by_id,
            module_atoms_by_id: input.module_atoms_by_id.to_vec(),
            pending_on_load_count: 0,
            purging: Vec::new(),
            global_lit_version,
            active_export_stubs: Arc::new(input.active_export_stubs.clone()),
            shared: Arc::new(CodeServerShared {
                mod_gen_epochs,
                ets: dreamvm_core_heap::ets::EtsRegistry::new(),
                resources,
                regex_cache: std::sync::OnceLock::new(),
                extensions: Arc::default(),
                persistent_terms,
                literals,
                app_env,
                nodes,
                fun_identities,
                local_vm_id: std::sync::RwLock::new(dreamvm_core_heap::etf_wire::VmIdentity {
                    node_atom_id: 0,
                    node_name: "nonode@nohost".to_owned(),
                    creation: 0,
                }),
                real_application_controller: core::sync::atomic::AtomicBool::new(false),
                export_redirect,
                nif_on_load: std::sync::RwLock::new(None),
                dev_reload_enabled: core::sync::atomic::AtomicBool::new(false),
                dev_epoch: AtomicU64::new(1),
                dev_nif_loader: std::sync::RwLock::new(None),
                observed_nif_interceptions: std::sync::Mutex::new(std::collections::BTreeSet::new()),
                breakpoints: breakpoints::BreakpointTable::default(),
                on_load_requests: breakpoints::OnLoadRequests::default(),
                line_breakpoints: line_breakpoints::LineBreakpoints::default(),
                cow_line_breakpoints: line_breakpoints::LineBreakpoints::default(),
                cow_instrumented_by_mod: std::sync::RwLock::new(HashMap::new()),
                cow_by_gen: std::sync::OnceLock::new(),
                debugger: debugger::DebuggerSupport::default(),
                autoloader: std::sync::RwLock::new(None),
                autoload_paths: std::sync::RwLock::new(
                    input.autoload_paths.iter().cloned().collect(),
                ),
                pending_origins: std::sync::Mutex::new(HashMap::new()),
                installing_origins: std::sync::Mutex::new(HashMap::new()),
                autoload_handed_off: core::sync::atomic::AtomicBool::new(input.autoload_handed_off),
                autoload_kept: core::sync::atomic::AtomicBool::new(input.autoload_kept),
                code_server_started: core::sync::atomic::AtomicBool::new(input.code_server_started),
                retired_lambdas: std::sync::RwLock::new(retired_lambdas),
                fun_entries: std::sync::RwLock::new(fun_entries),
                failed_autoloads: std::sync::RwLock::new(std::collections::HashSet::new()),
                autoload_source_version: AtomicU64::new(0),
                autoload_source_lock: Arc::default(),
                failed_on_loads: std::sync::RwLock::new(std::collections::HashSet::new()),
                staged_export_stubs: std::sync::Mutex::new(std::collections::HashSet::new()),
                dynamic_code_paths: std::sync::RwLock::new(Vec::new()),
                staged_binary_loads: std::sync::Mutex::new(std::collections::VecDeque::new()),
                has_staged_loads: core::sync::atomic::AtomicBool::new(false),
                staged_code_ops: std::sync::Mutex::new(std::collections::VecDeque::new()),
                has_staged_code_ops: core::sync::atomic::AtomicBool::new(false),
                next_code_op_id: AtomicU64::new(1),
                code_op_receipts: CodeOpReceipts::default(),
                purge_prepared: std::sync::Mutex::new(None),
                started_apps: std::sync::RwLock::new(input.started_apps.iter().copied().collect()),
                init_args: std::sync::RwLock::new(input.init_args),
                plain_args: std::sync::RwLock::new(input.plain_args),
                halt_slogan: std::sync::Mutex::new(None),
                boot_in_progress: core::sync::atomic::AtomicBool::new(false),
                boot_started: core::sync::atomic::AtomicBool::new(input.boot_started),
                host_writer: std::sync::RwLock::new(None),
                virtual_reader: std::sync::RwLock::new(None),
                virtual_stat: std::sync::RwLock::new(None),
                backtrace_depth: AtomicU32::new(8),
                min_heap_size: core::sync::atomic::AtomicUsize::new(233),
                min_bin_vheap_size: core::sync::atomic::AtomicUsize::new(46_422),
                fullsweep_after: core::sync::atomic::AtomicUsize::new(65_535),
                schedulers: core::sync::atomic::AtomicUsize::new(1),
                gc_collections: AtomicU64::new(0),
                gc_words_reclaimed: AtomicU64::new(0),
                max_heap_size: AtomicU64::new(MaxHeapSize::DEFAULT.pack()),
                scheduler_bind_type: core::sync::atomic::AtomicU8::new(0),
                outstanding_system_requests_limit: core::sync::atomic::AtomicUsize::new(0),
                available_internal_state: core::sync::atomic::AtomicBool::new(false),
                system_logger: AtomicU64::new(input.system_logger),
                boot_init,
                literal_area_collector,
                defined_cpu_topology: std::sync::RwLock::new(None),
                code_load_policy: std::sync::RwLock::new(None),
                deny_dynamic_nifs: core::sync::atomic::AtomicBool::new(false),
                nif_reject_audit: std::sync::RwLock::new(None),
                strict_reload_types: core::sync::atomic::AtomicBool::new(false),
                reverse_import_contracts: std::sync::RwLock::new(HashMap::new()),
                reload_signature_warnings: std::sync::Mutex::new(Vec::new()),
                behaviour_warnings: std::sync::Mutex::new(Vec::new()),
                #[cfg(feature = "loader")]
                prelowered_modules: std::sync::Mutex::new(HashMap::new()),
                #[cfg(feature = "loader")]
                has_prelowered_modules: core::sync::atomic::AtomicBool::new(false),
                from_boot_snapshot: core::sync::atomic::AtomicBool::new(true),
                coverage_mode: core::sync::atomic::AtomicU8::new(CoverageMode::None as u8),
                default_off_heap_message_queue: core::sync::atomic::AtomicBool::new(false),
                sandbox_is_trusted: core::sync::atomic::AtomicBool::new(true),
                sandbox_surface: core::sync::atomic::AtomicU8::new(
                    dreamvm_core_bif::SandboxSurface::TrustedNode as u8,
                ),
                reentrant_flags: core::sync::atomic::AtomicU8::new(pack_reentrant_flags(
                    &dreamvm_core_bif::SandboxPolicy::trusted_node(),
                )),
                bif_visibility: [const { AtomicU64::new(u64::MAX) }; 16],
                has_allowed_modules: core::sync::atomic::AtomicBool::new(false),
                sandbox_policy: std::sync::RwLock::new(
                    dreamvm_core_bif::SandboxPolicy::trusted_node(),
                ),
            }),
        }
    }

    /// Replaces the autoload source and retries prior misses against the new source.
    ///
    /// A module read from the previous source either is current (or has started its
    /// `on_load` function) when this returns, or is read again from the new one.
    pub fn set_autoloader(&self, loader: BeamAutoloadFn) {
        let changing = self.lock_autoload_source();
        let previous = self
            .shared
            .autoloader
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .replace(loader);
        self.autoload_source_changed();
        drop(changing);
        drop(previous);
    }

    /// Held while the autoloader or the extra code path changes. A code coordinator holds it
    /// from its check of [`Self::autoload_source_version`] until it has published the
    /// module, so the source cannot change in between.
    #[must_use]
    pub fn autoload_source_lock(&self) -> Arc<std::sync::Mutex<()>> {
        Arc::clone(&self.shared.autoload_source_lock)
    }

    fn lock_autoload_source(&self) -> std::sync::MutexGuard<'_, ()> {
        self.shared
            .autoload_source_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Retries prior misses against the source just stored, and makes fetches from the one
    /// before it out of date. The caller holds [`Self::autoload_source_lock`].
    fn autoload_source_changed(&self) {
        let mut failed = self
            .failed_autoloads
            .write()
            .unwrap_or_else(|e| e.into_inner());
        self.autoload_source_version.fetch_add(1, Ordering::AcqRel);
        failed.clear();
    }

    /// Changes whenever the autoloader or the extra code path does.
    #[must_use]
    pub fn autoload_source_version(&self) -> u64 {
        self.autoload_source_version.load(Ordering::Acquire)
    }

    /// Whether this VM loads `mod_atom` itself on a call: before OTP's `code_server` takes
    /// over loading, for a module that may have code (see [`Self::may_have_code`]).
    #[inline]
    pub fn has_autoload_candidate(&self, mod_atom: u32) -> bool {
        !self.autoload_handed_off() && self.may_have_code(mod_atom)
    }

    /// Whether `mod_atom` has no current code but may find some on the code path: no load
    /// of it has failed. As OTP's `error_handler` loads on any call to a module without
    /// current code, a module whose entry survives `delete_module/1` qualifies again.
    pub fn may_have_code(&self, mod_atom: u32) -> bool {
        let has_loader = self
            .shared
            .autoloader
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        has_loader
            && self
                .slots
                .get(&mod_atom)
                .is_none_or(|slot| slot.curr.is_none() && slot.pending.is_none())
            && !self
                .failed_autoloads
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&mod_atom)
    }

    /// Reads `mod_name`'s image and its path from the autoload source.
    pub fn read_autoload(&self, mod_name: &str) -> Option<(Vec<u8>, String)> {
        let loader = self
            .autoloader
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        loader(mod_name, &self.dynamic_code_paths())
    }

    /// Reads a module's image from the autoload source, and records its path or the miss.
    pub fn fetch_autoload_bytes(&self, mod_atom: u32, mod_name: &str) -> Option<Vec<u8>> {
        let source = self.autoload_source_version();
        let Some((bytes, path)) = self.read_autoload(mod_name) else {
            self.mark_autoload_failed_from(mod_atom, source);
            return None;
        };
        self.set_autoload_path(mod_atom, path);
        Some(bytes)
    }

    /// Records where the autoload source found this module. The generation the coordinator
    /// installs for those bytes takes the path as its origin, replacing any other.
    pub fn set_autoload_path(&self, mod_atom: u32, path: String) {
        self.shared
            .autoload_paths
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(mod_atom, path.clone());
        self.shared
            .installing_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(mod_atom, (None, LoadOrigin::File(path)));
    }

    /// Where a module's code came from, as this view has it: the origin its latest load
    /// gave, such as the file `code:load_binary/3` was told or an atom it was given instead
    /// of one, else the last path the autoload source read it from.
    pub fn load_origin(&self, mod_atom: u32) -> Option<LoadOrigin> {
        if let Some(origin) = self
            .slots
            .get(&mod_atom)
            .and_then(|slot| slot.origin.as_ref())
        {
            return Some(LoadOrigin::clone(origin));
        }
        self.shared
            .autoload_paths
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&mod_atom)
            .cloned()
            .map(LoadOrigin::File)
    }

    /// Says where the load queued under `receipt` got its module from. The origin becomes the
    /// module's with the generation the coordinator installs for that load, even when its
    /// caller has gone, so a caller that resumes late cannot replace the origin of a newer
    /// generation.
    pub fn expect_load_origin(&self, receipt: CodeOpReceiptKey, module: u32, origin: LoadOrigin) {
        self.shared
            .pending_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(receipt, (module, origin));
    }

    /// The file this module's code came from, when its origin is one.
    pub fn autoload_path(&self, mod_atom: u32) -> Option<String> {
        match self.load_origin(mod_atom)? {
            LoadOrigin::File(path) => Some(path),
            LoadOrigin::Marker(_) | LoadOrigin::IntList(_) => None,
        }
    }

    /// Hands code loading to OTP's `code_server`, as `init:fetch_loaded/0` does in ERTS,
    /// unless [`Self::keep_autoload`] kept it with this VM.
    pub fn hand_off_autoload(&self) {
        self.shared
            .code_server_started
            .store(true, core::sync::atomic::Ordering::Release);
        if !self
            .shared
            .autoload_kept
            .load(core::sync::atomic::Ordering::Acquire)
        {
            self.shared
                .autoload_handed_off
                .store(true, core::sync::atomic::Ordering::Release);
        }
    }

    /// Keeps code loading with this VM after `code_server` starts: for an embedder whose
    /// `init` surrogate does not boot OTP's `init`, which is what loads code before then.
    /// Set this before [`Self::hand_off_autoload`]: the hand-off reads the
    /// preference once, and this does not undo a hand-off that already ran.
    pub fn keep_autoload(&self) {
        self.shared
            .autoload_kept
            .store(true, core::sync::atomic::Ordering::Release);
    }

    /// Whether OTP's `code_server` has started (fetched init's loaded modules).
    pub fn code_server_started(&self) -> bool {
        self.shared
            .code_server_started
            .load(core::sync::atomic::Ordering::Acquire)
    }

    /// Whether OTP's `code_server` loads code (see [`Self::hand_off_autoload`]).
    pub fn autoload_handed_off(&self) -> bool {
        self.shared
            .autoload_handed_off
            .load(core::sync::atomic::Ordering::Acquire)
    }

    /// Records that `mod_atom`'s autoloaded image failed its `on_load`, so callers
    /// waiting on it stop autoloading it and `code:ensure_loaded/1` answers
    /// `{error, on_load_failure}`. Staging another image of the module clears it.
    pub fn mark_on_load_failed(&self, mod_atom: u32) {
        self.mark_autoload_failed(mod_atom);
        self.failed_on_loads
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(mod_atom);
    }

    /// Whether [`Self::mark_on_load_failed`] recorded `mod_atom`.
    pub fn on_load_failed(&self, mod_atom: u32) -> bool {
        self.failed_on_loads
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&mod_atom)
    }

    pub fn mark_autoload_failed(&self, mod_atom: u32) {
        self.failed_autoloads
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(mod_atom);
    }

    /// Marks an autoload failed unless its source has changed since `source`, the
    /// [`Self::autoload_source_version`] before the attempt.
    pub fn mark_autoload_failed_from(&self, mod_atom: u32, source: u64) {
        let mut failed = self
            .failed_autoloads
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if self.autoload_source_version() == source {
            failed.insert(mod_atom);
        }
    }

    /// Replaces the host-configured directories with `new` in one step. Directories
    /// guest code added keep their place, even one equal to a host directory; the
    /// new host directories follow them.
    pub fn replace_host_code_paths(&self, new: Vec<String>) {
        let _changing = self.lock_autoload_source();
        let mut guard = self
            .dynamic_code_paths
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|(_, origin)| *origin == CodePathOrigin::Runtime);
        guard.extend(new.into_iter().map(|dir| (dir, CodePathOrigin::Host)));
        drop(guard);
        self.autoload_source_changed();
    }

    /// Adds a directory on behalf of running code, moving an earlier runtime
    /// addition of the same directory.
    pub fn add_dynamic_code_path(&self, dir: String, prepend: bool) {
        let _changing = self.lock_autoload_source();
        let mut guard = self
            .dynamic_code_paths
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|(p, origin)| *origin == CodePathOrigin::Host || p != &dir);
        let entry = (dir, CodePathOrigin::Runtime);
        if prepend {
            guard.insert(0, entry);
        } else {
            guard.push(entry);
        }
        drop(guard);
        self.autoload_source_changed();
    }

    /// The extra code path directories in lookup order, each listed once.
    pub fn dynamic_code_paths(&self) -> Vec<String> {
        let guard = self
            .dynamic_code_paths
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let mut dirs: Vec<String> = Vec::with_capacity(guard.len());
        for (dir, _) in guard.iter() {
            if !dirs.contains(dir) {
                dirs.push(dir.clone());
            }
        }
        dirs
    }

    pub fn enqueue_binary_load(&self, mod_atom: u32, bytes: Vec<u8>) {
        self.enqueue_binary_load_for(mod_atom, StagedImage::Bytes(bytes), None);
    }

    /// Queues an image whose installation the holder of `receipt` waits for: the coordinator
    /// records [`CodeOpOutcome::Loaded`] under it once the image is current.
    pub fn enqueue_binary_load_for(
        &self,
        mod_atom: u32,
        image: StagedImage,
        receipt: Option<CodeOpReceiptKey>,
    ) {
        self.enqueue_staged_load(StagedBinaryLoad::Image {
            module: mod_atom,
            image,
            receipt,
        });
    }

    /// Queues an image and has `watch` told the outcome. A stopped VM queues nothing and
    /// runs `watch` before this returns.
    ///
    /// [`CodeServerShared::discard_code_op_outcome`] ends the watch without running it. The
    /// image still loads.
    pub fn enqueue_watched_load(
        &self,
        mod_atom: u32,
        image: StagedImage,
        receipt: CodeOpReceiptKey,
        watch: CodeOpWatch,
    ) {
        if self.code_op_receipts.watch(receipt, watch) {
            self.enqueue_binary_load_for(mod_atom, image, Some(receipt));
        }
    }

    /// Queues `erlang:finish_loading/1` of `code` (see [`Self::finish_loading`]).
    pub fn enqueue_finish_loading(&self, code: Vec<Arc<PreparedCode>>, receipt: CodeOpReceiptKey) {
        self.enqueue_staged_load(StagedBinaryLoad::Prepared { code, receipt });
    }

    fn enqueue_staged_load(&self, load: StagedBinaryLoad) {
        let mut failed = self
            .failed_autoloads
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let receipt = match &load {
            StagedBinaryLoad::Image {
                module, receipt, ..
            } => {
                failed.remove(module);
                *receipt
            }
            StagedBinaryLoad::Prepared { code, receipt } => {
                for prepared in code {
                    failed.remove(&prepared.name_atom);
                }
                Some(*receipt)
            }
        };
        drop(failed);
        if let Some(receipt) = receipt {
            self.code_op_receipts.expect(receipt);
        }
        self.staged_binary_loads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(load);
        self.has_staged_loads.store(true, Ordering::Release);
    }

    /// Puts back a load [`Self::pop_staged_binary_load`] took, ahead of the others.
    pub fn restage_binary_load(&self, load: StagedBinaryLoad) {
        self.staged_binary_loads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_front(load);
        self.has_staged_loads.store(true, Ordering::Release);
    }

    /// Whether the staged-binary queue has signalled work. This flag is a
    /// scheduler wake hint: set on enqueue and cleared when a pop drains the
    /// queue under its own mutex, which owns the reliable contents.
    #[inline(always)]
    pub fn has_staged_binary_loads(&self) -> bool {
        self.has_staged_loads.load(Ordering::Acquire)
    }

    /// Queues a generation change for the code coordinator.
    pub fn enqueue_code_op(&self, op: StagedCodeOp) {
        let (StagedCodeOp::Delete { receipt, .. }
        | StagedCodeOp::Purge { receipt, .. }
        | StagedCodeOp::FinishOnLoad { receipt, .. }) = op;
        self.code_op_receipts.expect(receipt);
        self.staged_code_ops
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(op);
        self.has_staged_code_ops.store(true, Ordering::Release);
    }

    /// Whether the staged code-op queue has signalled work. Like
    /// [`Self::has_staged_binary_loads`], this is a wake hint; the queue's own
    /// mutex owns the reliable contents.
    #[inline(always)]
    pub fn has_staged_code_ops(&self) -> bool {
        self.has_staged_code_ops.load(Ordering::Acquire)
    }

    pub fn pop_staged_code_op(&self) -> Option<StagedCodeOp> {
        let mut guard = self
            .staged_code_ops
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let op = guard.pop_front();
        if guard.is_empty() {
            self.has_staged_code_ops.store(false, Ordering::Release);
        }
        op
    }

    /// A new [`CodeOpReceiptKey::op_id`]. Ids increase and are never reused in this VM.
    pub fn alloc_code_op_id(&self) -> u64 {
        self.next_code_op_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Records the coordinator's answer to one operation, after publishing the code view
    /// that holds its result. It stays until [`Self::take_code_op_outcome`] consumes it, or
    /// returns the settled watch for the caller to invoke. An answer nobody waits for any
    /// more is dropped.
    pub fn record_code_op_outcome(
        &self,
        key: CodeOpReceiptKey,
        result: CodeOpResult,
    ) -> Option<SettledCodeOpWatch> {
        // A load that did not install leaves its module's origin as it was.
        self.shared
            .pending_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        self.shared
            .installing_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, (receipt, _)| *receipt != Some(key));
        self.code_op_receipts.record(key, result)
    }

    /// Reads an operation's answer, once the coordinator decided it, without consuming it.
    pub fn peek_code_op_outcome(&self, key: CodeOpReceiptKey) -> Option<CodeOpResult> {
        self.code_op_receipts.peek(key)
    }

    /// Consumes an operation's answer, once the coordinator decided it.
    pub fn take_code_op_outcome(&self, key: CodeOpReceiptKey) -> Option<CodeOpResult> {
        self.code_op_receipts.take(key)
    }

    /// Ends every wait of a [`CodeOpWatch`] with [`CodeOpOutcome::VmStopped`], until
    /// [`Self::resume_code_op_watches`]. Returns the settled watches for the caller to
    /// invoke after publishing.
    pub fn stop_code_op_watches(&self) -> Vec<SettledCodeOpWatch> {
        self.code_op_receipts.stop()
    }

    /// Accepts watches again in a VM whose halt was cleared.
    pub fn resume_code_op_watches(&self) {
        self.code_op_receipts.resume();
    }

    /// The module a `purge_module(_, prepare)` reserved, as ERTS's single `purge_state`.
    pub fn purge_prepared(&self) -> Option<u32> {
        *self
            .purge_prepared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Reserves (`Some`) or releases (`None`) the module being purged.
    pub fn set_purge_prepared(&self, module: Option<u32>) {
        *self
            .purge_prepared
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = module;
    }

    pub fn pop_staged_binary_load(&self) -> Option<StagedBinaryLoad> {
        let mut guard = self
            .staged_binary_loads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let item = guard.pop_front();
        if guard.is_empty() {
            self.has_staged_loads.store(false, Ordering::Release);
        }
        drop(guard);
        if let Some(StagedBinaryLoad::Image {
            receipt: Some(receipt),
            ..
        }) = &item
            && let Some((module, origin)) = self
                .shared
                .pending_origins
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(receipt)
        {
            self.shared
                .installing_origins
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(module, (Some(*receipt), origin));
        }
        item
    }

    pub fn mark_app_started(&self, app_atom: u32) -> bool {
        self.started_apps
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(app_atom)
    }

    pub fn is_app_started(&self, app_atom: u32) -> bool {
        self.started_apps
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&app_atom)
    }

    /// Stores the `init` argument groups and plain arguments for
    /// `init:get_arguments/0` and `init:get_plain_arguments/0`. Configure
    /// before boot; the two groups are stored under separate locks and
    /// observed independently.
    pub fn set_init_args(&self, args: Vec<(String, Vec<Vec<String>>)>, plain: Vec<String>) {
        *self.init_args.write().unwrap_or_else(|e| e.into_inner()) = args;
        *self.plain_args.write().unwrap_or_else(|e| e.into_inner()) = plain;
    }

    pub fn get_init_arg(&self, key: &str) -> Option<Vec<Vec<String>>> {
        let guard = self.init_args.read().unwrap_or_else(|e| e.into_inner());
        let mut combined = Vec::new();
        for (k, vals) in guard.iter() {
            if k == key {
                combined.extend(vals.iter().cloned());
            }
        }
        (!combined.is_empty()).then_some(combined)
    }

    pub fn all_init_args(&self) -> Vec<(String, Vec<Vec<String>>)> {
        self.init_args
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn plain_init_args(&self) -> Vec<String> {
        self.plain_args
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Marks that an OTP `init:boot/1` sequence with `-s dreamvm_boot start|daemon` is running
    /// until [`Self::clear_boot_in_progress`] or [`Self::set_boot_started`] clears it.
    pub fn set_boot_in_progress(&self) {
        self.boot_in_progress
            .store(true, core::sync::atomic::Ordering::Release);
    }

    /// Clears the `init:boot/1` JIT suppression window once `dreamvm_boot:boot/2` finishes.
    pub fn clear_boot_in_progress(&self) {
        self.boot_in_progress
            .store(false, core::sync::atomic::Ordering::Release);
    }

    /// Whether an OTP `init:boot/1` sequence is still running before `dreamvm_boot:boot/2`
    /// completes.
    #[inline(always)]
    pub fn boot_in_progress(&self) -> bool {
        self.boot_in_progress
            .load(core::sync::atomic::Ordering::Relaxed)
    }

    /// Records that OTP's `init` has finished booting: the boot script and the start
    /// instructions ran and `init:get_status/0` reports `started`. The launcher publishes
    /// readiness from it.
    pub fn set_boot_started(&self) {
        self.boot_in_progress
            .store(false, core::sync::atomic::Ordering::Release);
        self.boot_started
            .store(true, core::sync::atomic::Ordering::Release);
    }

    /// Whether [`Self::set_boot_started`] has run.
    pub fn boot_started(&self) -> bool {
        self.boot_started
            .load(core::sync::atomic::Ordering::Acquire)
    }

    /// Records the crash-dump slogan of an `erlang:halt(Slogan)` call.
    pub fn set_halt_slogan(&self, slogan: String) {
        *self.halt_slogan.lock().unwrap_or_else(|e| e.into_inner()) = Some(slogan);
    }

    /// Takes the slogan recorded by [`Self::set_halt_slogan`], if the halt carried one.
    pub fn take_halt_slogan(&self) -> Option<String> {
        self.halt_slogan
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn set_host_writer(&self, writer: HostWriteFn) {
        let previous = self
            .host_writer
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .replace(writer);
        drop(previous);
    }

    #[inline(always)]
    pub fn has_real_application_controller(&self) -> bool {
        self.real_application_controller.load(Ordering::Acquire)
    }

    /// Publishes this VM's local distribution identity: the node-identity
    /// table first, then the wire-identity view. The two owners publish
    /// independently, so during a live distribution transition (peer naming,
    /// or a shutdown that adopts the final identity) observers can read them
    /// at different points; configure before distribution starts.
    pub fn set_local_vm_identity(&self, vm_id: dreamvm_core_heap::etf_wire::VmIdentity) {
        self.nodes.set_local(&vm_id.node_name, vm_id.creation);
        *self.local_vm_id.write().unwrap_or_else(|e| e.into_inner()) = vm_id;
    }

    pub fn local_vm_identity(&self) -> dreamvm_core_heap::etf_wire::VmIdentity {
        self.local_vm_id
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_nif_on_load(&self, hook: NifOnLoadFn) {
        let previous = self
            .nif_on_load
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .replace(hook);
        drop(previous);
    }

    pub fn run_nif_on_load(
        &self,
        module_name: &str,
        caller_pid: RawWord,
        heap: &mut dreamvm_core_heap::region::RegionOwner,
        load_info: RawWord,
        predecessor_has_nif: bool,
    ) -> Option<Result<(), RawWord>> {
        let hook = self
            .nif_on_load
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        hook(
            module_name,
            caller_pid,
            heap,
            load_info,
            predecessor_has_nif,
        )
    }

    /// Enables or disables `dreamvm dev` hot-reload behavior (`ADR 0066`) for this VM.
    pub fn set_dev_reload_enabled(&self, enabled: bool) {
        self.dev_reload_enabled.store(enabled, Ordering::Release);
    }

    /// Installs a host-enforced [`dreamvm_core_bif::SandboxPolicy`] on this `CodeServer`,
    /// updating the `128 B` `BifVisibilityMask` and invalidating cached inline caches and JIT
    /// entries on loaded modules, including those that copies of this `CodeServer` share.
    /// Call between turns.
    pub fn set_sandbox_policy(&self, policy: dreamvm_core_bif::SandboxPolicy) {
        self.store_sandbox_policy(policy);
        for m in self.modules_by_id.iter().flatten() {
            m.clear_jit_entries_and_ics();
        }
    }

    /// Stores the policy, which every copy of this `CodeServer` shares.
    fn store_sandbox_policy(&self, policy: dreamvm_core_bif::SandboxPolicy) {
        let trusted = policy.is_unrestricted_trusted();
        let reentrant_flags = pack_reentrant_flags(&policy);
        let has_allowed = !matches!(
            policy.allowed_modules,
            dreamvm_core_bif::AllowedModules::All
        );
        for (dst, &src) in self
            .shared
            .bif_visibility
            .iter()
            .zip(policy.bif_mask.words())
        {
            dst.store(src, Ordering::Release);
        }
        self.shared
            .sandbox_surface
            .store(policy.surface as u8, Ordering::Release);
        self.shared
            .reentrant_flags
            .store(reentrant_flags, Ordering::Release);
        self.shared
            .has_allowed_modules
            .store(has_allowed, Ordering::Release);
        *self
            .shared
            .sandbox_policy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = policy;
        self.shared
            .sandbox_is_trusted
            .store(trusted, Ordering::Release);
    }

    /// Mutable variant of [`CodeServer::set_sandbox_policy`] for a `CodeServer` whose copies
    /// may be running. The copies share the policy, but keep their native entries and inline
    /// caches: this `CodeServer` continues with fresh instances of the modules that anyone
    /// else holds or that have native code, which compile for the new policy. No copy starts
    /// a turn in native code compiled for a higher surface.
    pub fn set_sandbox_policy_mut(&mut self, policy: dreamvm_core_bif::SandboxPolicy) {
        // First, so that code compiled for the old policy misses its epoch.
        self.store_sandbox_policy(policy);
        let mut replaced = false;
        for idx in 0..self.modules_by_id.len() {
            let Some(m) = self.modules_by_id[idx].as_ref() else {
                continue;
            };
            let mut indexed: Vec<_> = self
                .slots
                .get_mut(&m.name_atom)
                .into_iter()
                .flat_map(|slot| [&mut slot.curr, &mut slot.old, &mut slot.pending])
                .flatten()
                .filter(|(id, _)| *id as usize == idx)
                .map(|(_, module)| module)
                .collect();
            // This code server holds one reference by id and one per generation index.
            let shared = Arc::strong_count(m) > 1 + indexed.len();
            let Some(fresh) = m.cleared_or_detached(shared).map(Arc::new) else {
                continue;
            };
            for module in &mut indexed {
                **module = Arc::clone(&fresh);
            }
            self.modules_by_id[idx] = Some(fresh);
            replaced = true;
        }
        if replaced {
            self.view_stamp = NEXT_CS_VIEW_STAMP.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Convenience setter configuring a monotonic [`dreamvm_core_bif::SandboxSurface`] with its
    /// default [`dreamvm_core_bif::BifVisibilityMask`].
    pub fn set_sandbox_surface(&self, surface: dreamvm_core_bif::SandboxSurface) {
        self.set_sandbox_policy(dreamvm_core_bif::SandboxPolicy::for_surface(surface));
    }

    /// Mutable convenience setter configuring a monotonic [`dreamvm_core_bif::SandboxSurface`].
    pub fn set_sandbox_surface_mut(&mut self, surface: dreamvm_core_bif::SandboxSurface) {
        self.set_sandbox_policy_mut(dreamvm_core_bif::SandboxPolicy::for_surface(surface));
    }

    /// Returns a clone of the active [`dreamvm_core_bif::SandboxPolicy`].
    #[must_use]
    pub fn sandbox_policy(&self) -> dreamvm_core_bif::SandboxPolicy {
        self.shared
            .sandbox_policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Returns the active [`dreamvm_core_bif::SandboxSurface`].
    #[inline(always)]
    #[must_use]
    pub fn sandbox_surface(&self) -> dreamvm_core_bif::SandboxSurface {
        dreamvm_core_bif::SandboxSurface::from_u8(
            self.shared.sandbox_surface.load(Ordering::Acquire),
        )
        .unwrap_or(dreamvm_core_bif::SandboxSurface::TrustedNode)
    }

    /// Fast `O(1)` check returning `true` when unrestricted [`SandboxSurface::TrustedNode`]
    /// semantics are active (`0` sandbox checks on hot turns).
    #[inline(always)]
    #[must_use]
    pub fn is_sandbox_trusted(&self) -> bool {
        self.shared.sandbox_is_trusted.load(Ordering::Acquire)
    }

    /// Fast `O(1)` check returning `true` when same-pid reentrant `#[bif(typed)]` calls
    /// (`Async` / `Fiber`) and reentrant native callables are permitted by the active
    /// [`dreamvm_core_bif::SandboxPolicy`].
    #[inline]
    #[must_use]
    pub fn allows_reentrant_bifs(&self) -> bool {
        (self.shared.reentrant_flags.load(Ordering::Acquire) & REENTRANT_FLAG_ALLOW) != 0
    }

    /// Fast `O(1)` check returning `true` when `schedule` is permitted by the active
    /// [`dreamvm_core_bif::SandboxPolicy`].
    #[inline]
    #[must_use]
    pub fn allows_reentrant_schedule(
        &self,
        schedule: dreamvm_core_bif::ReentrantBifSchedule,
    ) -> bool {
        let flags = self.shared.reentrant_flags.load(Ordering::Acquire);
        match schedule {
            dreamvm_core_bif::ReentrantBifSchedule::Async
            | dreamvm_core_bif::ReentrantBifSchedule::Fiber => (flags & REENTRANT_FLAG_ALLOW) != 0,
            dreamvm_core_bif::ReentrantBifSchedule::Thread => {
                (flags & (REENTRANT_FLAG_ALLOW | REENTRANT_FLAG_ALLOW_THREAD))
                    == (REENTRANT_FLAG_ALLOW | REENTRANT_FLAG_ALLOW_THREAD)
            }
        }
    }

    /// Loads a copy of the active `128 B` [`dreamvm_core_bif::BifVisibilityMask`].
    #[inline]
    #[must_use]
    pub fn bif_visibility_mask(&self) -> dreamvm_core_bif::BifVisibilityMask {
        if self.is_sandbox_trusted() {
            return dreamvm_core_bif::TRUSTED_BIF_VISIBILITY_MASK;
        }
        let mut words = [0u64; 16];
        for (dst, src) in words.iter_mut().zip(self.shared.bif_visibility.iter()) {
            *dst = src.load(Ordering::Acquire);
        }
        dreamvm_core_bif::BifVisibilityMask::from_words(words)
    }

    /// Returns `true` iff `CoreBifRegistry` slot `slot` is permitted by the active `128 B` mask.
    #[inline(always)]
    #[must_use]
    pub fn is_bif_slot_allowed(&self, slot: usize) -> bool {
        if self.is_sandbox_trusted() {
            return true;
        }
        if slot < dreamvm_core_bif::BIF_VISIBILITY_MAX_STATIC_SLOTS {
            let w = self.shared.bif_visibility[slot >> 6].load(Ordering::Acquire);
            (w & (1u64 << (slot & 63))) != 0
        } else {
            let w = self.shared.bif_visibility[15].load(Ordering::Acquire);
            (w & (1u64 << 63)) != 0
        }
    }

    /// Returns `true` if `mod_atom` is allowed for external call dispatch.
    #[inline]
    #[must_use]
    pub fn is_module_allowed_for_call(
        &self,
        atoms: &dreamvm_core_word::AtomTable,
        mod_atom: u32,
    ) -> bool {
        if self.is_sandbox_trusted() {
            return true;
        }
        let policy = self
            .shared
            .sandbox_policy
            .read()
            .unwrap_or_else(|e| e.into_inner());
        atoms
            .with_str(mod_atom, |mname| {
                policy
                    .allowed_modules
                    .allows_module_call(policy.surface, mname)
            })
            .unwrap_or(false)
    }

    /// Returns `true` if `mod_atom:fun_atom/arity` is allowed under the active `SandboxSurface`
    /// and `AllowedModules` (not checking static `CoreBifRegistry` slot mask, which
    /// [`CodeServer::is_bif_slot_allowed`] checks separately).
    #[inline]
    #[must_use]
    pub fn is_mfa_surface_allowed(
        &self,
        atoms: &dreamvm_core_word::AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> bool {
        if self.is_sandbox_trusted() {
            return true;
        }
        let policy = self
            .shared
            .sandbox_policy
            .read()
            .unwrap_or_else(|e| e.into_inner());
        atoms
            .with_pair_str(mod_atom, fun_atom, |mname, fname| {
                policy
                    .allowed_modules
                    .allows_module_call(policy.surface, mname)
                    && (dreamvm_core_bif::required_surface_for_mfa(mname, fname, arity) as u8)
                        <= (policy.surface as u8)
            })
            .unwrap_or(false)
    }

    /// Returns `true` if `mod_atom` should be visible in module introspection BIFs
    /// (`module_loaded/1`, `function_exported/3`, `erlang:loaded/0`, `code:all_loaded/0`).
    #[inline]
    #[must_use]
    pub fn is_module_allowed_for_introspection(
        &self,
        atoms: &dreamvm_core_word::AtomTable,
        mod_atom: u32,
    ) -> bool {
        if self.is_sandbox_trusted() {
            return true;
        }
        let policy = self
            .shared
            .sandbox_policy
            .read()
            .unwrap_or_else(|e| e.into_inner());
        atoms
            .with_str(mod_atom, |mname| {
                policy
                    .allowed_modules
                    .allows_module_introspection(policy.surface, mname)
            })
            .unwrap_or(false)
    }

    /// Returns `true` if `erlang:get_module_info/1,2` from `caller_mod_atom` may inspect
    /// `target_mod_atom`.
    #[inline]
    #[must_use]
    pub fn is_module_allowed_for_info(
        &self,
        atoms: &dreamvm_core_word::AtomTable,
        caller_mod_atom: u32,
        target_mod_atom: u32,
    ) -> bool {
        if self.is_sandbox_trusted() {
            return true;
        }
        let policy = self
            .shared
            .sandbox_policy
            .read()
            .unwrap_or_else(|e| e.into_inner());
        atoms
            .with_pair_str(caller_mod_atom, target_mod_atom, |caller, target| {
                policy
                    .allowed_modules
                    .allows_module_info(policy.surface, caller, target)
            })
            .unwrap_or(false)
    }

    /// Returns `true` when JIT `fast_ext_bif` (`erlang:'++'/2`, `lists:reverse/2`) may bypass
    /// slow external call dispatch. The two BIFs are admitted as one pair:
    /// both modules must be allowed and both registry slots permitted, so a
    /// policy that excludes only one disables the paired shortcut and its
    /// calls take the ordinary dispatch route.
    #[must_use]
    pub fn allows_fast_list_bifs(&self) -> bool {
        if self.is_sandbox_trusted() {
            return true;
        }
        let policy = self
            .shared
            .sandbox_policy
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if !policy
            .allowed_modules
            .allows_module_call(policy.surface, "erlang")
            || !policy
                .allowed_modules
                .allows_module_call(policy.surface, "lists")
        {
            return false;
        }
        let append_ok = dreamvm_core_bif::CoreBifRegistry::resolve_by_names("erlang", "++", 2)
            .is_some_and(|s| policy.bif_mask.is_slot_allowed(s));
        let rev_ok = dreamvm_core_bif::CoreBifRegistry::resolve_by_names("lists", "reverse", 2)
            .is_some_and(|s| policy.bif_mask.is_slot_allowed(s));
        append_ok && rev_ok
    }

    /// Whether `dreamvm dev` hot-reload behavior is enabled on this VM.
    #[inline(always)]
    #[must_use]
    pub fn is_dev_reload_enabled(&self) -> bool {
        self.dev_reload_enabled.load(Ordering::Acquire)
    }

    /// Monotonic dev-reload epoch incremented on every leaf `cdylib` swap.
    #[inline(always)]
    #[must_use]
    pub fn dev_epoch(&self) -> u64 {
        self.dev_epoch.load(Ordering::Acquire)
    }

    /// Installs the dynamic `erlang:load_nif/2` dev builder/loader callback.
    /// While one is installed and dev reload is enabled
    /// ([`Self::set_dev_reload_enabled`]), `load_nif/2` calls route through
    /// [`Self::run_dev_nif_loader`], which passes the caller's heap and
    /// reports the hook's `Some` outcome as the call's result.
    pub fn set_dev_nif_loader(&self, loader: Option<DevNifLoadFn>) {
        let previous = core::mem::replace(
            &mut *self
                .dev_nif_loader
                .write()
                .unwrap_or_else(|e| e.into_inner()),
            loader,
        );
        drop(previous);
    }

    /// Runs the installed dynamic dev NIF loader if present.
    pub fn run_dev_nif_loader(
        &self,
        module_name: &str,
        nif_path: &str,
        caller_pid: RawWord,
        heap: &mut dreamvm_core_heap::region::RegionOwner,
        load_info: RawWord,
        predecessor_has_nif: bool,
    ) -> Option<Result<(), RawWord>> {
        let hook = self
            .dev_nif_loader
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        hook(
            module_name,
            nif_path,
            caller_pid,
            heap,
            load_info,
            predecessor_has_nif,
        )
    }

    /// Bumps the global `dev_epoch` and invalidates cached `ExportIC`, `ModuleEpoch`, and
    /// negative `BifIC` counters for `module_name` so subsequent turns re-resolve updated native entrypoints.
    pub fn bump_dev_epoch_and_module(
        &self,
        module_name: &str,
        atoms: &dreamvm_core_word::AtomTable,
    ) -> u64 {
        let next = self.dev_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(mod_atom) = atoms.lookup(module_name)
            && let Some(slot) = self.slots.get(&mod_atom)
        {
            let new_ep = slot.epoch.bump();
            if let Some((mod_id, _)) = slot.curr
                && let Some(cell) = self.mod_gen_epochs.get(mod_id as usize)
            {
                cell.store(new_ep, Ordering::Release);
            }
        }
        // Negative `BifIC` entries live on caller modules' `ext_calls` tables as well as the
        // target module's own `bif_ics`; clear negative entries across all active modules.
        for slot in self.slots.values() {
            if let Some((_, ref code_mod)) = slot.curr {
                for ic in &code_mod.bif_ics {
                    ic.clear_negative_cache();
                }
            }
        }
        next
    }

    /// Records that `load_nif/2` succeeded through `interception`, whose native
    /// kernels serve the package instead of its shared library.
    pub fn observe_nif_interception(
        &self,
        interception: &'static nif_interception::NifInterception,
    ) {
        self.observed_nif_interceptions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(interception.package);
    }

    /// The packages [`Self::observe_nif_interception`] recorded, sorted by name.
    pub fn observed_nif_interceptions(&self) -> Vec<&'static str> {
        self.observed_nif_interceptions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect()
    }

    /// Installs the host's virtual-filesystem `reader` and `stat` hooks.
    /// Configure before boot: guest code and the autoloader read through them.
    /// Calls run outside this type's internal locks.
    pub fn set_virtual_fs(&self, reader: VirtualReadFn, stat: VirtualStatFn) {
        let (previous_reader, previous_stat) = {
            let mut readers = self
                .virtual_reader
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let mut stats = self.virtual_stat.write().unwrap_or_else(|e| e.into_inner());
            (readers.replace(reader), stats.replace(stat))
        };
        drop(previous_reader);
        drop(previous_stat);
    }

    pub fn read_virtual_file(&self, path: &str) -> Option<Vec<u8>> {
        let reader = self
            .virtual_reader
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        reader(path)
    }

    pub fn stat_virtual_file(&self, path: &str) -> Option<(u64, bool, u32)> {
        let stat = self
            .virtual_stat
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        stat(path)
    }

    /// Writes guest output through the host writer when one is installed, or
    /// to this process's stdout or stderr. Write and flush failures propagate.
    pub fn write_host_output(&self, is_stderr: bool, bytes: &[u8]) -> std::io::Result<()> {
        let writer = self
            .host_writer
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(w) = writer {
            w(is_stderr, bytes)
        } else {
            use std::io::Write as _;
            if is_stderr {
                let mut err = std::io::stderr().lock();
                err.write_all(bytes).and_then(|()| err.flush())
            } else {
                let mut out = std::io::stdout().lock();
                out.write_all(bytes).and_then(|()| out.flush())
            }
        }
    }

    /// The indexed prefix of the native epoch mirror. A generation beyond
    /// this slice remains available through the code server's normal lookup.
    #[inline(always)]
    pub fn mod_gen_epochs_slice(&self) -> &[AtomicU64] {
        let len = self
            .modules_by_id
            .len()
            .min(self.shared.mod_gen_epochs.len());
        &self.shared.mod_gen_epochs[..len]
    }

    #[inline(always)]
    pub fn module_count_by_id(&self) -> usize {
        self.modules_by_id.len()
    }

    #[inline(always)]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    #[inline(always)]
    pub fn view_stamp(&self) -> u64 {
        self.view_stamp
    }

    /// Orders the code views one VM publishes: a view holds every change published at or
    /// before its version. Compare [`CodeOpResult::published_cs_ver`] with it.
    #[inline(always)]
    pub fn view_version(&self) -> u64 {
        self.view_version
    }

    /// Moves to the next [`Self::view_version`]. The publisher calls this for each view it
    /// publishes, while it holds the right to change code.
    pub fn advance_view_version(&mut self) {
        self.view_version += 1;
    }

    /// Global trace-pattern barrier (`TraceCodeBarrier`): increments the VM-global callable epoch
    /// and every allocated per-module `ModuleEpoch` + `mod_gen_epochs` slot, invalidating all warm
    /// `ExportIC`s across both Interpreter and Cranelift JIT without disturbing `curr`/`old` slots.
    pub fn bump_trace_code_barrier(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
        }
        self.bump_trace_barrier_shared();
    }

    /// Shared-reference `TraceCodeBarrier` invoked directly from `erlang:trace_pattern/2,3`
    /// while worker shards hold `&CodeServer`.
    pub fn bump_trace_barrier_shared(&self) {
        for slot in self.slots.values() {
            slot.epoch.bump();
            Self::sync_slot_gen_epochs(slot, &self.mod_gen_epochs);
        }
    }

    /// Whether any function has a breakpoint of any session.
    #[inline(always)]
    pub fn has_any_breakpoints(&self) -> bool {
        self.breakpoints.has_any()
    }

    /// Whether any function has a breakpoint that acts on every process's calls,
    /// call traced or not: a `meta` trace or a `call_count` profile. Code runs
    /// only in the interpreter, whose call seams hit breakpoints, while this holds.
    #[inline(always)]
    pub fn has_every_process_breakpoints(&self) -> bool {
        self.breakpoints.has_every_process()
    }

    /// Applies `change` to every function of a loaded `curr` module matching
    /// `(mod_pat, fun_pat, arity_pat)`, returning the number of matched functions
    /// (`erts_set_trace_pattern`): all of them for a breakpoint class, the
    /// exported ones for a `global` call trace.
    pub fn set_breakpoints(
        &self,
        change: &breakpoints::BreakpointChange,
        mod_pat: Option<u32>,
        fun_pat: Option<u32>,
        arity_pat: Option<u8>,
    ) -> usize {
        let functions = self.matching_functions(mod_pat, fun_pat, arity_pat);
        let matched = self.breakpoints.apply(change, functions);
        self.bump_trace_barrier_shared();
        matched
    }

    /// Sets or clears `erts_debug:breakpoint/2`'s mark on every function of a
    /// loaded `curr` module matching the pattern except a BIF's (`is_bif`),
    /// returning how many it marked (`erts_bp_match_functions` ignoring BIFs).
    pub fn set_debug_breakpoints(
        &self,
        mod_pat: Option<u32>,
        fun_pat: Option<u32>,
        arity_pat: Option<u8>,
        on: bool,
        is_bif: impl Fn(breakpoints::Mfa) -> bool,
    ) -> usize {
        let functions = self
            .matching_functions(mod_pat, fun_pat, arity_pat)
            .filter(|&(mfa, _)| !is_bif(mfa));
        let matched = self.breakpoints.set_debug(functions, on);
        self.bump_trace_barrier_shared();
        matched
    }

    /// `(mfa, exported)` of each function of a loaded `curr` module matching
    /// `(mod_pat, fun_pat, arity_pat)`.
    fn matching_functions(
        &self,
        mod_pat: Option<u32>,
        fun_pat: Option<u32>,
        arity_pat: Option<u8>,
    ) -> impl Iterator<Item = (breakpoints::Mfa, bool)> + '_ {
        self.slots
            .iter()
            .filter(move |&(&m_atom, _)| mod_pat.is_none_or(|mp| mp == m_atom))
            .filter_map(|(&m_atom, slot)| Some((m_atom, slot.curr.as_ref()?)))
            .flat_map(move |(m_atom, (_, curr_mod))| {
                curr_mod
                    .functions
                    .iter()
                    .filter(move |f| {
                        fun_pat.is_none_or(|fp| fp == f.fun_atom)
                            && arity_pat.is_none_or(|ap| ap == f.arity)
                    })
                    .map(move |f| ((m_atom, f.fun_atom, f.arity), f.is_exported))
            })
    }

    /// Drops a destroyed session's breakpoints and on-load request.
    pub fn clear_session_breakpoints(&self, session: i64) {
        self.breakpoints.retain(|_, b| b.session != Some(session));
        self.on_load_requests.forget(session);
        self.bump_trace_barrier_shared();
    }

    /// Merges `trace_pattern(on_load, ...)` into `session`'s on-load request,
    /// which arms each module that becomes current from now on.
    pub fn change_on_load_request(
        &self,
        session: Option<i64>,
        op: breakpoints::BreakOp,
        classes: breakpoints::BreakClasses,
        spec: Option<breakpoints::TraceMatch>,
        meta_tracer: RawWord,
    ) {
        self.on_load_requests
            .change(session, op, classes, spec, meta_tracer);
    }

    /// `session`'s on-load request, off when it never made one.
    pub fn on_load_request(&self, session: Option<i64>) -> breakpoints::OnLoadRequest {
        self.on_load_requests.of(session)
    }

    /// Drops every breakpoint on `module`.
    fn forget_breakpoints(&self, module: u32) {
        self.breakpoints.retain(|&(m, _, _), _| m != module);
        self.line_breakpoints.forget(module);
    }

    /// Arms or disarms the line breakpoint on `line` of `module`
    /// (`erl_debugger:breakpoint/3`).
    pub fn set_line_breakpoint(&self, module: u32, line: u32, on: bool) {
        self.line_breakpoints.set(module, line, on);
    }

    /// Whether `line` of `module` has an armed line breakpoint.
    #[inline]
    pub fn line_breakpoint_armed(&self, module: u32, line: u32) -> bool {
        self.line_breakpoints.is_armed(module, line)
    }

    /// Arms or disarms a per-actor CoW line breakpoint on `module` (`dreamvm_debug` / DAP),
    /// weaving `ModuleGenerationSlot.instrumented` on demand from standard `.beam` `line_spans`
    /// without disturbing `curr` or Cranelift JIT execution for uninstrumented actors (`DEBUG_BREAK == 0`),
    /// and dropping the instrumented variant when the last breakpoint in `module` is cleared.
    pub fn set_cow_line_breakpoint(
        &self,
        module: u32,
        line: u32,
        on: bool,
    ) -> Result<u32, &'static str> {
        let Some(slot) = self.slots.get(&module) else {
            return Err("not_loaded");
        };
        let Some(&(curr_id, ref curr_mod)) = slot.curr.as_ref() else {
            return Err("not_loaded");
        };
        let exec_lines = curr_mod.executable_lines();
        if exec_lines.is_empty() {
            return Err("no_line_table");
        }
        let verified_line = if on {
            exec_lines
                .iter()
                .copied()
                .find(|&l| l >= line)
                .ok_or("badline")?
        } else {
            exec_lines
                .iter()
                .copied()
                .find(|&l| l >= line)
                .unwrap_or(line)
        };
        self.cow_line_breakpoints.set(module, verified_line, on);
        let remaining = self.cow_line_breakpoints.lines_of(module);
        let mut guard = self
            .cow_instrumented_by_mod
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if remaining.is_empty() {
            guard.remove(&module);
        } else if guard.get(&module).is_none_or(|&(id, _)| id != curr_id) {
            guard.insert(module, (curr_id, curr_mod.weave_cow_instrumented()));
        }
        Ok(verified_line)
    }

    /// Clears all CoW line breakpoints on `module` and drops its instrumented `CodeModule` variant.
    pub fn clear_cow_module_breakpoints(&self, module: u32) {
        self.cow_line_breakpoints.forget(module);
        self.cow_instrumented_by_mod
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&module);
    }

    /// Whether `line` of `module` has an armed per-actor CoW line breakpoint.
    #[inline]
    #[must_use]
    pub fn cow_line_breakpoint_armed(&self, module: u32, line: u32) -> bool {
        self.cow_line_breakpoints.is_armed(module, line)
    }

    /// Sorted armed CoW breakpoint lines for `module`.
    #[must_use]
    pub fn cow_breakpoints_of_module(&self, module: u32) -> Vec<u32> {
        self.cow_line_breakpoints.lines_of(module)
    }

    /// Whether `module` currently retains a live CoW `instrumented` `CodeModule` variant.
    #[must_use]
    pub fn has_cow_instrumented(&self, module: u32) -> bool {
        self.slots
            .get(&module)
            .is_some_and(|s| s.instrumented.is_some())
            || self
                .cow_instrumented_by_mod
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&module)
    }

    /// Returns the CoW `instrumented` `CodeModule` matching `mod_id` (`curr` generation)
    /// for actors carrying `gate_bits::DEBUG_BREAK`.
    #[inline]
    #[must_use]
    pub fn instrumented_for_mod_id(&self, mod_id: u32) -> Option<Arc<CodeModule>> {
        if !self.cow_line_breakpoints.has_any() {
            return None;
        }
        let mod_atom = self.module_atom_of_id(mod_id)?;
        if let Some(slot) = self.slots.get(&mod_atom)
            && slot.curr.as_ref().is_some_and(|&(id, _)| id == mod_id)
            && let Some(ref inst) = slot.instrumented
        {
            return Some(Arc::clone(inst));
        }
        let guard = self
            .cow_instrumented_by_mod
            .read()
            .unwrap_or_else(|e| e.into_inner());
        guard
            .get(&mod_atom)
            .and_then(|(id, arc)| (*id == mod_id).then(|| Arc::clone(arc)))
    }

    /// Borrowed `&CodeModule` variant for `DEBUG_BREAK` actors entering `mod_id` (`0 B` in
    /// non-debugged VMs; the armed-line membership check still scans the armed set). Returns
    /// `None` immediately when no CoW line breakpoints remain armed on `mod_id`'s module.
    #[inline]
    #[must_use]
    pub fn instrumented_ref_for_mod_id(&self, mod_id: u32) -> Option<&CodeModule> {
        if !self.cow_line_breakpoints.has_any() {
            return None;
        }
        let mod_atom = self.module_atom_of_id(mod_id)?;
        if !self.cow_line_breakpoints.any_for_module(mod_atom) {
            return None;
        }
        if let Some(slot) = self.slots.get(&mod_atom)
            && slot.curr.as_ref().is_some_and(|&(id, _)| id == mod_id)
            && let Some(ref inst) = slot.instrumented
        {
            return Some(inst.as_ref());
        }
        let table = self.cow_by_gen.get_or_init(|| {
            (0..MAX_MODULE_GENERATIONS)
                .map(|_| std::sync::OnceLock::new())
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        let cell = table.get(mod_id as usize)?;
        if let Some(arc) = cell.get() {
            return Some(arc.as_ref());
        }
        let inst = self.instrumented_for_mod_id(mod_id)?;
        let _ = cell.set(inst);
        cell.get().map(Arc::as_ref)
    }

    /// Current global runtime code coverage mode (`code:get_coverage_mode/0`).
    #[inline]
    #[must_use]
    pub fn coverage_mode(&self) -> CoverageMode {
        CoverageMode::from_u8(self.coverage_mode.load(Ordering::Acquire))
            .unwrap_or(CoverageMode::None)
    }

    /// Updates the global runtime code coverage mode for subsequently loaded modules
    /// (`code:set_coverage_mode/1`), returning the previous mode.
    #[inline]
    pub fn set_coverage_mode(&self, mode: CoverageMode) -> CoverageMode {
        let prev = self.coverage_mode.swap(mode as u8, Ordering::AcqRel);
        CoverageMode::from_u8(prev).unwrap_or(CoverageMode::None)
    }

    /// VM-wide default `message_queue_data` (`erlang:system_info(message_queue_data)`, `+hmqd`).
    #[inline]
    #[must_use]
    pub fn default_off_heap_message_queue(&self) -> bool {
        self.default_off_heap_message_queue.load(Ordering::Acquire)
    }

    /// Updates the VM-wide default `message_queue_data` (`true` = `off_heap`, `false` = `on_heap`).
    #[inline]
    pub fn set_default_off_heap_message_queue(&self, off_heap: bool) -> bool {
        self.default_off_heap_message_queue
            .swap(off_heap, Ordering::AcqRel)
    }

    /// How a module loaded now is lowered: with line-breakpoint instrumentation
    /// while debugger support and its line breakpoints are on, and with the
    /// active runtime coverage mode.
    #[cfg(feature = "loader")]
    pub fn load_options(&self) -> beam_loader::LoadOptions {
        beam_loader::LoadOptions {
            line_breakpoints: self.debugger.enabled() && self.debugger.line_breakpoints(),
            coverage_mode: self.coverage_mode(),
            include_dev_bifs: self.is_dev_reload_enabled(),
        }
    }

    /// Whether this `CodeServer` was restored from a build-time `.rodata` boot snapshot.
    #[inline(always)]
    #[must_use]
    pub fn is_from_boot_snapshot(&self) -> bool {
        self.from_boot_snapshot.load(Ordering::Relaxed)
    }

    /// Inserts pre-lowered `CodeModule`s keyed by each module's recorded
    /// `raw_sha256` for `O(1)` activation on demand. Insertion itself does no
    /// hashing; lookup ([`Self::take_prelowered_for_bytes`]) hashes the full
    /// requested bytes to find the entry. The cache keeps a single variant per
    /// digest: inserting the same bytes under different `options` replaces the
    /// stored module, and an option mismatch at lookup falls back to the
    /// ordinary loader.
    #[cfg(feature = "loader")]
    pub fn insert_prelowered_modules(
        &self,
        options: beam_loader::LoadOptions,
        modules: impl IntoIterator<Item = CodeModule>,
    ) {
        // Consume the iterator before locking: a lazy producer may itself
        // query this cache.
        let modules: Vec<CodeModule> = modules.into_iter().collect();
        let mut guard = self
            .prelowered_modules
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for module in modules {
            guard.insert(module.raw_sha256, (options, Box::new(module)));
        }
        if !guard.is_empty() {
            self.has_prelowered_modules.store(true, Ordering::Release);
        }
    }

    /// Takes a pre-lowered `CodeModule` matching `bytes` and `options`, or
    /// returns `None`. Matching costs one SHA-256 over the full `bytes` plus
    /// the map operation; a miss is the ordinary loader's cue.
    #[cfg(feature = "loader")]
    #[inline]
    pub fn take_prelowered_for_bytes(
        &self,
        bytes: &[u8],
        options: beam_loader::LoadOptions,
    ) -> Option<CodeModule> {
        if !self.has_prelowered_modules.load(Ordering::Acquire) {
            return None;
        }
        use sha2::{Digest, Sha256};
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        let mut guard = self
            .prelowered_modules
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let matched = guard
            .get(&digest)
            .is_some_and(|(stored_opts, _)| *stored_opts == options);
        if !matched {
            return None;
        }
        let (_, module) = guard.remove(&digest)?;
        if guard.is_empty() {
            self.has_prelowered_modules.store(false, Ordering::Release);
        }
        Some(*module)
    }

    /// Reclaims all unused pre-lowered `CodeModule`s and shrinks the backing table.
    #[cfg(feature = "loader")]
    pub fn clear_prelowered_modules(&self) -> usize {
        if !self.has_prelowered_modules.load(Ordering::Acquire) {
            return 0;
        }
        let mut guard = self
            .prelowered_modules
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dropped = guard.len();
        *guard = HashMap::new();
        self.has_prelowered_modules.store(false, Ordering::Release);
        dropped
    }

    /// Number of unused pre-lowered `CodeModule`s currently buffered.
    #[cfg(feature = "loader")]
    pub fn prelowered_module_count(&self) -> usize {
        if !self.has_prelowered_modules.load(Ordering::Acquire) {
            return 0;
        }
        self.prelowered_modules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// Lowers `.beam` byte slices in parallel across scoped worker threads into
    /// the `prelowered` cache. Prewarm is best effort: a slice that fails to
    /// decode is skipped and loads through the ordinary path with its own
    /// error.
    #[cfg(feature = "loader")]
    pub fn prewarm_beam_slices_parallel(
        &self,
        atoms: &dreamvm_core_word::AtomTable,
        slices: &[&[u8]],
    ) {
        if slices.is_empty() {
            return;
        }
        let options = self.load_options();
        let max_workers = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8));
        let workers = (slices.len() / 12).clamp(1, max_workers);
        if workers <= 1 {
            let decoded: Vec<CodeModule> = slices
                .iter()
                .filter_map(|b| beam_loader::load_beam_module_with(b, atoms, options).ok())
                .collect();
            self.insert_prelowered_modules(options, decoded);
            return;
        }
        let cursor = core::sync::atomic::AtomicUsize::new(0);
        let batches: Vec<Vec<CodeModule>> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers - 1);
            for _ in 1..workers {
                let cursor_ref = &cursor;
                handles.push(scope.spawn(move || {
                    let mut local = Vec::with_capacity(slices.len() / workers + 2);
                    loop {
                        let idx = cursor_ref.fetch_add(1, Ordering::Relaxed);
                        let Some(&slice) = slices.get(idx) else {
                            break;
                        };
                        if let Ok(m) = beam_loader::load_beam_module_with(slice, atoms, options) {
                            local.push(m);
                        }
                    }
                    local
                }));
            }
            let mut main_batch = Vec::with_capacity(slices.len() / workers + 2);
            loop {
                let idx = cursor.fetch_add(1, Ordering::Relaxed);
                let Some(&slice) = slices.get(idx) else {
                    break;
                };
                if let Ok(m) = beam_loader::load_beam_module_with(slice, atoms, options) {
                    main_batch.push(m);
                }
            }
            let mut all = Vec::with_capacity(workers);
            all.push(main_batch);
            for h in handles {
                if let Ok(v) = h.join() {
                    all.push(v);
                }
            }
            all
        });
        self.insert_prelowered_modules(options, batches.into_iter().flatten());
    }

    /// Every session's breakpoint on `(mod_atom, fun_atom, arity)`.
    #[inline]
    pub fn breakpoints_of(
        &self,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Vec<Arc<breakpoints::SessionBreakpoint>> {
        self.breakpoints.of((mod_atom, fun_atom, arity))
    }

    /// `session`'s breakpoint on `(mod_atom, fun_atom, arity)` for
    /// `trace_info/2`: `None` if no loaded `curr` module has the function, else
    /// `Some(None)` for a function without one.
    pub fn session_breakpoint(
        &self,
        session: Option<i64>,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<Option<Arc<breakpoints::SessionBreakpoint>>> {
        let slot = self.slots.get(&mod_atom)?;
        let (_, curr_mod) = slot.curr.as_ref()?;
        curr_mod.find_function(fun_atom, arity)?;
        Some(
            self.breakpoints
                .of_session(session, (mod_atom, fun_atom, arity)),
        )
    }

    /// Every session's breakpoint on a current function, newest first, or
    /// `None` when no such function is loaded.
    pub fn function_breakpoints(
        &self,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<Vec<Arc<breakpoints::SessionBreakpoint>>> {
        let slot = self.slots.get(&mod_atom)?;
        let (_, curr_mod) = slot.curr.as_ref()?;
        curr_mod.find_function(fun_atom, arity)?;
        Some(self.breakpoints.of_function((mod_atom, fun_atom, arity)))
    }

    /// Per-module `ModuleEpoch` value for warm caches: `0` when the module has
    /// no cache-visible current code, either because `curr` is absent
    /// (uninstalled, or retained by `delete_module`) or because a pending
    /// generation waits beside current code in an on-load transaction. `0`
    /// makes caches re-resolve instead of trusting a warm epoch.
    #[inline]
    pub fn module_epoch_of(&self, name_atom: u32) -> u64 {
        let Some(slot) = self.slots.get(&name_atom) else {
            return 0;
        };
        if slot.curr.is_none() || slot.pending.is_some() {
            0
        } else {
            slot.epoch.get()
        }
    }

    #[inline(always)]
    pub fn has_any_pending_on_load(&self) -> bool {
        self.pending_on_load_count != 0
    }

    #[inline]
    pub fn has_pending_on_load(&self, name_atom: u32) -> bool {
        self.pending_on_load_count != 0
            && self
                .slots
                .get(&name_atom)
                .is_some_and(|s| s.pending.is_some())
    }

    /// A literal snapshot that resolves every module this version holds, publishing the
    /// pool if a module loaded since the last publication.
    #[must_use]
    pub fn global_literals(&self) -> LiteralSnapshot {
        self.shared.literals.covering(self.global_lit_version)
    }

    /// The literal pool version [`Self::global_literals`] resolves: a heap at least this
    /// new can run every module this version holds.
    #[inline(always)]
    #[must_use]
    pub fn literal_version(&self) -> u64 {
        self.global_lit_version
    }

    /// The VM's literal pool, which module literals and `persistent_term` bindings share.
    #[inline(always)]
    pub fn literal_pool(&self) -> &LiteralPool {
        &self.shared.literals
    }

    pub fn get_active(&self, name_atom: u32) -> Option<&Arc<CodeModule>> {
        self.slots
            .get(&name_atom)
            .and_then(|s| s.curr.as_ref().map(|(_, m)| m))
    }

    /// Returns all currently active (`curr`) module atoms in deterministic sorted order.
    pub fn loaded_module_atoms(&self) -> Vec<u32> {
        let mut out: Vec<u32> = self
            .slots
            .iter()
            .filter_map(|(&atom, slot)| slot.curr.as_ref().map(|_| atom))
            .collect();
        out.sort_unstable();
        out
    }

    /// Modules with current or old code, as `erlang:loaded/0` lists them (`beam_bif_load.c`).
    pub fn modules_with_code(&self) -> Vec<u32> {
        let mut out: Vec<u32> = self
            .slots
            .iter()
            .filter(|(_, slot)| slot.curr.is_some() || slot.old.is_some())
            .map(|(&atom, _)| atom)
            .collect();
        out.sort_unstable();
        out
    }

    /// The module a generation id belongs to, also after that generation was purged.
    pub fn module_atom_of_id(&self, mod_id: u32) -> Option<u32> {
        self.module_atoms_by_id.get(mod_id as usize).copied()
    }

    pub fn get_old(&self, name_atom: u32) -> Option<&Arc<CodeModule>> {
        self.slots
            .get(&name_atom)
            .and_then(|s| s.old.as_ref().map(|(_, m)| m))
    }

    /// The generation id and `on_load` entry of `name_atom`'s pending image.
    pub fn pending_on_load_entry(&self, name_atom: u32) -> Option<(u32, u32)> {
        let (id, module) = self.slots.get(&name_atom)?.pending.as_ref()?;
        Some((*id, module.on_load_entry_pc?))
    }

    pub fn get_pending(&self, name_atom: u32) -> Option<&Arc<CodeModule>> {
        self.slots
            .get(&name_atom)
            .and_then(|s| s.pending.as_ref().map(|(_, m)| m))
    }

    #[inline(always)]
    pub fn get_by_id(&self, mod_id: u32) -> Option<&CodeModule> {
        self.modules_by_id
            .get(mod_id as usize)
            .and_then(|o| o.as_deref())
    }

    /// The closure `(flags, packed)` of the local fun that `module`'s code with MD5 `uniq`
    /// makes at lambda `index`, as ERTS finds a decoded fun's entry. The entry outlives a
    /// purge of the code that made it.
    pub fn local_fun_closure(
        &self,
        module: u32,
        index: u32,
        arity: u8,
        uniq: &[u8; 16],
        num_free: usize,
    ) -> Option<(u8, u64)> {
        let entry = *self
            .shared
            .fun_entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(module, *uniq))?;
        let code = self.fun_code(entry)?;
        let at = code.lambdas().iter().position(|l| {
            l.index == index && l.arity == arity && usize::from(l.num_free) == num_free
        })?;
        Some((
            CLOSURE_FLAG_HAS_MOD_ID,
            ((at as u64) << 32) | u64::from(entry),
        ))
    }

    /// The generation a call of a fun of entry `mod_id` runs: the newest loaded generation
    /// of its module with the entry's code, including one whose `on_load` is running, as
    /// ERTS re-binds a fun entry when the same code loads again. `None` once no loaded
    /// generation has that code, and while a purge checks the only one that has
    /// ([`Self::purging_fun_module`]).
    pub fn fun_generation(&self, mod_id: u32) -> Option<(u32, &CodeModule)> {
        self.newest_fun_generation(mod_id, |id| !self.purging.contains(&id))
    }

    /// The module a call of a fun of entry `mod_id` must wait for: a purge is checking the
    /// only generation that can run the fun, as ERTS suspends such a caller on its pending
    /// purge marker (`erts_fun_purge_prepare`, erl_fun.c).
    pub fn purging_fun_module(&self, mod_id: u32) -> Option<u32> {
        if self.purging.is_empty() || self.fun_generation(mod_id).is_some() {
            return None;
        }
        self.loaded_fun_code(mod_id).map(|code| code.name_atom)
    }

    /// The code that names and describes a fun of entry `mod_id`: the newest loaded
    /// generation with the entry's code, also while a purge checks it.
    pub fn loaded_fun_code(&self, mod_id: u32) -> Option<&CodeModule> {
        self.newest_fun_generation(mod_id, |_| true)
            .map(|(_, code)| code)
    }

    /// The generation a call of a fun decoded from the wire runs: the newest loaded generation
    /// of `module` with the fun's defining code `md5`, found as [`Self::fun_generation`]
    /// finds one for a fun of the same code made here.
    pub fn wire_fun_generation(&self, module: u32, md5: &[u8; 16]) -> Option<(u32, &CodeModule)> {
        self.newest_generation_with_md5(module, md5, |id| !self.purging.contains(&id))
    }

    /// The code that names and describes a fun decoded from the wire, as
    /// [`Self::loaded_fun_code`] does for a fun of the same code made here.
    pub fn loaded_wire_fun_code(&self, module: u32, md5: &[u8; 16]) -> Option<&CodeModule> {
        self.newest_generation_with_md5(module, md5, |_| true)
            .map(|(_, code)| code)
    }

    fn newest_fun_generation(
        &self,
        mod_id: u32,
        admits: impl Fn(u32) -> bool,
    ) -> Option<(u32, &CodeModule)> {
        let code = self.fun_code(mod_id)?;
        self.newest_generation_with_md5(code.module(), &code.md5(), admits)
    }

    fn newest_generation_with_md5(
        &self,
        module: u32,
        md5: &[u8; 16],
        admits: impl Fn(u32) -> bool,
    ) -> Option<(u32, &CodeModule)> {
        let slot = self.slots.get(&module)?;
        [
            slot.pending.as_ref().map(|&(id, _)| id),
            slot.curr.as_ref().map(|&(id, _)| id),
            slot.old.as_ref().map(|&(id, _)| id),
        ]
        .into_iter()
        .flatten()
        .filter(|&id| admits(id))
        .filter_map(|id| {
            self.get_by_id(id)
                .filter(|code| code.md5 == *md5)
                .map(|code| (id, code))
        })
        .max_by_key(|&(id, _)| id)
    }

    /// The code a fun of generation `mod_id` was made by, loaded or purged.
    pub fn fun_code(&self, mod_id: u32) -> Option<FunCode<'_>> {
        if let Some(module) = self.get_by_id(mod_id) {
            return Some(FunCode::Loaded(module));
        }
        self.shared
            .retired_lambdas
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&mod_id)
            .cloned()
            .map(FunCode::Retired)
    }

    #[inline(always)]
    pub fn get_arc_by_id(&self, mod_id: u32) -> Option<&Arc<CodeModule>> {
        self.modules_by_id
            .get(mod_id as usize)
            .and_then(|o| o.as_ref())
    }

    #[inline]
    pub fn active_id_of(&self, name_atom: u32) -> Option<u32> {
        self.slots
            .get(&name_atom)
            .and_then(|s| s.curr.as_ref().map(|&(id, _)| id))
    }

    #[inline]
    pub fn old_id_of(&self, name_atom: u32) -> Option<u32> {
        self.slots
            .get(&name_atom)
            .and_then(|s| s.old.as_ref().map(|&(id, _)| id))
    }

    /// The id of the generation staged for `name_atom` and not yet committed.
    #[inline]
    pub fn pending_id_of(&self, name_atom: u32) -> Option<u32> {
        self.slots
            .get(&name_atom)
            .and_then(|s| s.pending.as_ref().map(|&(id, _)| id))
    }

    /// Returns `(mod_atom, old_mod_id)` for every module currently holding an unpurged `old` generation.
    #[must_use]
    pub fn modules_with_old_code(&self) -> Vec<(u32, u32)> {
        let mut out: Vec<(u32, u32)> = self
            .slots
            .iter()
            .filter_map(|(&mod_atom, slot)| {
                slot.old.as_ref().map(|&(old_id, _)| (mod_atom, old_id))
            })
            .collect();
        out.sort_unstable_by_key(|&(mod_atom, _)| mod_atom);
        out
    }

    /// Returns `(curr_mod_id, old_mod_id)` if `name_atom` has a current or old loaded generation.
    #[must_use]
    pub fn module_versions_info(&self, name_atom: u32) -> Option<(Option<u32>, Option<u32>)> {
        let slot = self.slots.get(&name_atom)?;
        let curr = slot.curr.as_ref().map(|&(id, _)| id);
        let old = slot.old.as_ref().map(|&(id, _)| id);
        if curr.is_none() && old.is_none() {
            return None;
        }
        Some((curr, old))
    }

    /// Makes each `redirect.module:function/arity` in `redirect.functions` resolve to
    /// the same export of `redirect.target_module`. The VM uses this for the one OTP
    /// module whose callbacks it answers natively; the first registration wins.
    ///
    /// Call sites cache under the answering module's epoch, and two modules can share an
    /// epoch value, so a site warmed before the redirect would keep entering the requested
    /// module's own export. Installing the redirect therefore clears every loaded module's
    /// cached export targets.
    pub fn set_export_redirect(&self, redirect: ExportRedirect) {
        if self.shared.export_redirect.set(redirect).is_err() {
            return;
        }
        for slot in self.slots.values() {
            for (_, module) in [&slot.curr, &slot.old, &slot.pending].into_iter().flatten() {
                module.clear_export_ics();
            }
            if let Some(module) = &slot.instrumented {
                module.clear_export_ics();
            }
        }
    }

    /// The module that answers `M:F/A`: the export redirect's target for a redirected
    /// function, otherwise `mod_atom` itself. A call site keys its export cache epoch and
    /// its on-load pending check to this module, since its code is what the call enters.
    #[inline]
    pub fn effective_module(&self, mod_atom: u32, fun_atom: u32, arity: u8) -> u32 {
        match self.shared.export_redirect.get() {
            Some(r) if r.module == mod_atom && r.functions.contains(&(fun_atom, arity)) => {
                r.target_module
            }
            _ => mod_atom,
        }
    }

    /// Whether `M:F/A` has an active export entry (currently exported by a loaded module or
    /// committed into `active_export_stubs` from a previously loaded module, import, literal,
    /// or committed [`Self::make_export_stub`]). Built-in functions are checked separately by
    /// the caller.
    #[must_use]
    pub fn export_entry_active(&self, mod_atom: u32, fun_atom: u32, arity: u8) -> bool {
        self.resolve_export(mod_atom, fun_atom, arity).is_some()
            || self
                .active_export_stubs
                .contains(&(mod_atom, fun_atom, arity))
    }

    /// Stages an export identity for `M:F/A` (`make_fun/3`, distribution, trusted
    /// `binary_to_term`). It becomes active for safe `binary_to_term([safe])`
    /// when a load passes staging admission or when commit, delete, or purge
    /// is attempted. These identities do not supply a callable target.
    pub fn make_export_stub(&self, mod_atom: u32, fun_atom: u32, arity: u8) {
        if self.resolve_export(mod_atom, fun_atom, arity).is_none()
            && !self
                .active_export_stubs
                .contains(&(mod_atom, fun_atom, arity))
        {
            self.shared
                .staged_export_stubs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert((mod_atom, fun_atom, arity));
        }
    }

    fn commit_export_stubs(&mut self) {
        let staged = core::mem::take(
            &mut *self
                .shared
                .staged_export_stubs
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        if !staged.is_empty() {
            Arc::make_mut(&mut self.active_export_stubs).extend(staged);
        }
    }

    fn retain_export_entries(
        entries: &mut Arc<std::collections::HashSet<(u32, u32, u8)>>,
        name_atom: u32,
        module: &CodeModule,
    ) {
        if !module.exports.is_empty() {
            Arc::make_mut(entries).extend(
                module
                    .exports
                    .keys()
                    .map(|&(fun_atom, arity)| (name_atom, fun_atom, arity)),
            );
        }
    }

    /// Resolves `(mod_atom, fun_atom, arity)` to `(mod_id, entry_pc)` for public `curr` callers.
    pub fn resolve_export(&self, mod_atom: u32, fun_atom: u32, arity: u8) -> Option<(u32, u32)> {
        let mod_atom = self.effective_module(mod_atom, fun_atom, arity);
        let slot = self.slots.get(&mod_atom)?;
        let (mod_id, module) = slot.curr.as_ref()?;
        let entry_pc = module.find_export(fun_atom, arity)?;
        Some((*mod_id, entry_pc))
    }

    /// Caller-aware export lookup enforcing OTP 29 `on_load` pre-public isolation:
    /// - Intra-module local calls (`BCall`/`BCallOnly`) and local closures on `on_load_owner_pid`
    ///   execute directly inside `pending`.
    /// - Qualified `M:F/A` calls while `pending` is staged resolve `curr` if a prior generation is
    ///   active; on initial load (`curr` is `None`), external callers receive `ParkOnLoadPending`,
    ///   whereas `on_load_owner_pid` receives `Undef` (matching OTP 29 and avoiding self-deadlock!).
    pub fn resolve_export_for_caller(
        &self,
        caller_pid: RawWord,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> ExportLookup {
        let mod_atom = self.effective_module(mod_atom, fun_atom, arity);
        let Some(slot) = self.slots.get(&mod_atom) else {
            return ExportLookup::Undef;
        };
        if slot.pending.is_some() {
            if let Some((curr_id, curr_mod)) = slot.curr.as_ref() {
                return match curr_mod.find_export(fun_atom, arity) {
                    Some(entry_pc) => ExportLookup::Resolved {
                        mod_id: *curr_id,
                        entry_pc,
                    },
                    None => ExportLookup::Undef,
                };
            }
            if slot.on_load_owner_pid == Some(caller_pid) {
                return ExportLookup::Undef;
            }
            return ExportLookup::ParkOnLoadPending;
        }
        if let Some((curr_id, curr_mod)) = slot.curr.as_ref()
            && let Some(entry_pc) = curr_mod.find_export(fun_atom, arity)
        {
            ExportLookup::Resolved {
                mod_id: *curr_id,
                entry_pc,
            }
        } else {
            ExportLookup::Undef
        }
    }

    /// Stages a freshly lowered module as `pending` with the given `owner_pid`.
    /// Its literal coordinates must refer to its local pool, with word zero
    /// reserved for nil. Boot-snapshot modules attach through
    /// [`Self::from_boot_snapshot`] with VM-relative literal coordinates.
    ///
    /// Admission can bind contracts for the existing current generation.
    /// After admission succeeds, staging can update reload and behaviour
    /// warnings and invalidate affected export caches. It clears function and
    /// line breakpoints and any previous on-load failure. The current code
    /// remains callable until commit.
    pub fn stage_on_load(
        &mut self,
        module: CodeModule,
        owner_pid: RawWord,
    ) -> Result<(u32, Arc<CodeModule>), CodeLoadError> {
        let mismatches = self.admit(&module, false)?;
        Ok(self.stage_admitted(module, owner_pid, mismatches))
    }

    /// Whether `module` can be staged now, before anything changes for it. Returns the
    /// signature conflicts that staging it reports.
    ///
    /// Ordinary first loads without explicit contracts skip lazy type distillation.
    fn admit(
        &self,
        module: &CodeModule,
        allow_purge: bool,
    ) -> Result<Vec<type_table::IncompatibleSignatureError>, CodeLoadError> {
        let name_atom = module.name_atom;
        if self.has_pending_on_load(name_atom) {
            return Err(CodeLoadError::OnLoadAlreadyPending);
        }
        if !allow_purge && self.needs_purge(name_atom) {
            return Err(CodeLoadError::NotPurged);
        }
        let prev_curr = self.get_active(name_atom);
        let strict = self.strict_reload_types();
        if let Some(prev_curr) = prev_curr {
            self.ensure_reverse_imports_bound_for_target(name_atom, prev_curr);
        }
        if prev_curr.is_none() && !strict && !module.type_table.has_explicit_import_specs_fast() {
            return Ok(Vec::new());
        }
        let mut mismatches = self.collect_reload_signature_mismatches(module);
        if strict && !mismatches.is_empty() {
            return Err(CodeLoadError::IncompatibleSignature(
                mismatches.swap_remove(0),
            ));
        }
        Ok(mismatches)
    }

    /// Stages a module that [`Self::admit`] accepted, with the conflicts it returned.
    /// Retires the old generation if it is in the way.
    fn stage_admitted(
        &mut self,
        mut module: CodeModule,
        owner_pid: RawWord,
        mismatches: Vec<type_table::IncompatibleSignatureError>,
    ) -> (u32, Arc<CodeModule>) {
        let name_atom = module.name_atom;
        let is_reload = self.get_active(name_atom).is_some();
        if !mismatches.is_empty() {
            for mismatch in &mismatches {
                tracing::warn!(
                    target: "dreamvm::reload",
                    caller_mfa = %mismatch.caller_mfa,
                    callee_mfa = %mismatch.callee_mfa,
                    expected = %mismatch.expected,
                    actual = %mismatch.actual,
                    "hot-reload export signature conflicts with active caller import contract; invalidating ExportIC targets"
                );
            }
            self.invalidate_caller_export_ics_for_target(name_atom);
            self.shared
                .reload_signature_warnings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend(mismatches);
        }
        if self.needs_purge(name_atom) {
            self.purge(name_atom, |_| 0);
        }

        // Check declared behaviour callbacks outside boot.
        #[cfg(feature = "loader")]
        if !self.boot_in_progress() {
            if module.type_table.has_declared_behaviours_fast() {
                let beh_warnings = type_table::validate_module_behaviours(
                    &module,
                    |beh_atom| self.get_active(beh_atom).map(Arc::as_ref),
                    None,
                );
                if !beh_warnings.is_empty() {
                    for w in &beh_warnings {
                        tracing::warn!(
                            target: "dreamvm::behaviour",
                            module = %w.module,
                            behaviour = %w.behaviour,
                            missing_required = ?w.missing_required,
                            incompatible_returns = ?w.incompatible_returns,
                            "module behaviour callback check reported missing or incompatible callbacks"
                        );
                    }
                    let mut guard = self
                        .shared
                        .behaviour_warnings
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    guard.retain(|old| old.module != beh_warnings[0].module);
                    guard.extend(beh_warnings);
                } else if let Some(mname) = module.type_table.module_name_fast() {
                    let mut guard = self
                        .shared
                        .behaviour_warnings
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if !guard.is_empty() {
                        guard.retain(|old| old.module != mname);
                    }
                }
            } else if is_reload && let Some(mname) = module.type_table.module_name_fast() {
                let mut guard = self
                    .shared
                    .behaviour_warnings
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if !guard.is_empty() {
                    guard.retain(|old| old.module != mname);
                }
            }
        }

        // Breakpoints belong to the code they were set on: new code starts with
        // none, before its `on_load` hook runs (`finish_loading` in
        // beam_bif_load.c clears the module's breakpoints).
        self.forget_breakpoints(name_atom);
        // A new image of the module gets its own `on_load` outcome.
        if self
            .failed_on_loads
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&name_atom)
        {
            self.failed_autoloads
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&name_atom);
        }
        let mod_id = self.modules_by_id.len() as u32;
        module.fun_entry_id = *self
            .shared
            .fun_entries
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .entry((name_atom, module.md5))
            .or_insert(mod_id);
        if module.fun_entry_id != mod_id
            && self.get_by_id(module.fun_entry_id).is_none()
            && !module.lambdas.is_empty()
        {
            self.shared
                .retired_lambdas
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .entry(module.fun_entry_id)
                .or_insert_with(|| {
                    Arc::new(RetiredLambdas {
                        module: name_atom,
                        md5: module.md5,
                        lambdas: module.lambdas.iter().copied().collect(),
                    })
                });
        }
        self.commit_export_stubs();
        if !module.imports_table.is_empty() {
            Arc::make_mut(&mut self.active_export_stubs).extend(
                module.imports_table.iter().filter_map(|imp| {
                    u8::try_from(imp.arity)
                        .ok()
                        .map(|a| (imp.mod_atom, imp.fun_atom, a))
                }),
            );
        }
        self.relocate_module_literals(&mut module);

        let slot = self
            .slots
            .entry(name_atom)
            .or_insert_with(ModuleGenerationSlot::new);
        module
            .flags
            .store(MODULE_FLAG_ON_LOAD_PENDING, Ordering::Release);

        self.shared.fun_identities.record(
            mod_id,
            dreamvm_core_word::FunIdentity {
                module_atom: name_atom,
                uniq: module.md5,
                lambdas: module
                    .lambdas
                    .iter()
                    .map(|lambda| dreamvm_core_word::FunLambda {
                        index: lambda.index as i32,
                        old_uniq: lambda.old_uniq as i32,
                        arity: lambda.arity,
                    })
                    .collect(),
            },
        );
        let arc_mod = Arc::new(module);
        self.modules_by_id.push(Some(Arc::clone(&arc_mod)));
        self.module_atoms_by_id.push(name_atom);
        self.view_stamp = NEXT_CS_VIEW_STAMP.fetch_add(1, Ordering::Relaxed);
        if let Some(ge) = self.shared.mod_gen_epochs.get(mod_id as usize) {
            ge.store(0, Ordering::Release);
        }
        slot.pending = Some((mod_id, Arc::clone(&arc_mod)));
        slot.on_load_owner_pid = Some(owner_pid);
        slot.pending_origin = self.shared.claim_installing_origin(name_atom);
        self.pending_on_load_count += 1;
        Self::sync_slot_gen_epochs(slot, &self.shared.mod_gen_epochs);
        (mod_id, arc_mod)
    }

    /// Commits a staged `pending` module (`curr -> old`, `pending -> curr`), clearing
    /// `MODULE_FLAG_ON_LOAD_PENDING` and bumping both `vm_epoch` and `ModuleEpoch`.
    pub fn commit_on_load(&mut self, name_atom: u32) -> Result<Arc<CodeModule>, CodeLoadError> {
        self.commit_export_stubs();
        let Some(slot) = self.slots.get_mut(&name_atom) else {
            return Err(CodeLoadError::NoPendingOnLoad);
        };
        let Some((pend_id, pend_arc)) = slot.pending.take() else {
            return Err(CodeLoadError::NoPendingOnLoad);
        };
        slot.on_load_owner_pid = None;
        self.pending_on_load_count = self.pending_on_load_count.saturating_sub(1);
        pend_arc
            .flags
            .fetch_and(!MODULE_FLAG_ON_LOAD_PENDING, Ordering::AcqRel);

        if let Some((prev_id, prev_arc)) = slot.curr.take() {
            Self::retain_export_entries(&mut self.active_export_stubs, name_atom, &prev_arc);
            prev_arc
                .flags
                .fetch_or(MODULE_FLAG_OLD_GEN, Ordering::AcqRel);
            if let Some(ge) = self.shared.mod_gen_epochs.get(prev_id as usize) {
                ge.store(0, Ordering::Release);
            }
            slot.old = Some((prev_id, prev_arc));
        }
        slot.curr = Some((pend_id, Arc::clone(&pend_arc)));
        // The origin goes current with the generation, in the view the coordinator publishes.
        if let Some(origin) = slot.pending_origin.take() {
            slot.origin = Some(origin);
        }
        // Remap per-actor CoW line marks, then update the shared instrumented image
        // before the coordinator publishes the new code view. The shared marks
        // and image are updated separately.
        let active_cow_lines = self.shared.cow_line_breakpoints.lines_of(name_atom);
        if active_cow_lines.is_empty() {
            slot.instrumented = None;
            self.shared
                .cow_instrumented_by_mod
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&name_atom);
        } else {
            let new_exec = pend_arc.executable_lines();
            self.shared.cow_line_breakpoints.forget(name_atom);
            let mut kept_any = false;
            for old_line in active_cow_lines {
                if let Some(&mapped) = new_exec.get(new_exec.partition_point(|&l| l < old_line)) {
                    self.shared
                        .cow_line_breakpoints
                        .set(name_atom, mapped, true);
                    kept_any = true;
                }
            }
            if kept_any {
                let inst = pend_arc.weave_cow_instrumented();
                slot.instrumented = Some(Arc::clone(&inst));
                self.shared
                    .cow_instrumented_by_mod
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(name_atom, (pend_id, inst));
            } else {
                slot.instrumented = None;
                self.shared
                    .cow_instrumented_by_mod
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&name_atom);
            }
        }
        slot.epoch.bump();
        Self::sync_slot_gen_epochs(slot, &self.shared.mod_gen_epochs);
        let was_hot_reload = slot.old.is_some();
        self.epoch = self.epoch.wrapping_add(1);
        if was_hot_reload
            || self.strict_reload_types()
            || pend_arc.type_table.has_explicit_import_specs_fast()
        {
            self.bind_reverse_import_contracts_for_module(&pend_arc);
        }
        // The module is current, so each session's on-load request arms it with
        // module scope; an `on_load` hook ran before this, unarmed
        // (`staging_epilogue` and `finish_after_on_load`, beam_bif_load.c).
        for change in self.on_load_requests.changes() {
            self.set_breakpoints(&change, Some(name_atom), None, None);
        }
        Ok(pend_arc)
    }

    /// Aborts the pending generation and retires its literals. The current and
    /// old generations keep their slots, and the current epoch mirror is
    /// restored. The export identities admitted by staging and its other
    /// shared side effects remain in place.
    pub fn abort_on_load(&mut self, name_atom: u32) -> bool {
        let Some(slot) = self.slots.get_mut(&name_atom) else {
            return false;
        };
        let Some((pend_id, _)) = slot.pending.take() else {
            return false;
        };
        slot.on_load_owner_pid = None;
        slot.pending_origin = None;
        self.pending_on_load_count = self.pending_on_load_count.saturating_sub(1);
        retire_generation(&mut self.modules_by_id, &self.shared, pend_id);
        self.view_stamp = NEXT_CS_VIEW_STAMP.fetch_add(1, Ordering::Relaxed);
        if let Some(ge) = self.shared.mod_gen_epochs.get(pend_id as usize) {
            ge.store(0, Ordering::Release);
        }
        Self::sync_slot_gen_epochs(slot, &self.shared.mod_gen_epochs);
        true
    }

    /// The pending generation of `name_atom` whose `on_load` function `owner` runs.
    pub fn pending_id_owned_by(&self, name_atom: u32, owner: RawWord) -> Option<u32> {
        let slot = self.slots.get(&name_atom)?;
        (slot.on_load_owner_pid == Some(owner)).then(|| self.pending_id_of(name_atom))?
    }

    /// Whether loading `name_atom` needs its old generation purged first: the module has
    /// both current and old code.
    pub fn needs_purge(&self, name_atom: u32) -> bool {
        self.slots
            .get(&name_atom)
            .is_some_and(|slot| slot.curr.is_some() && slot.old.is_some())
    }

    /// Whether the code coordinator purges `name_atom` before a load of it. A Rust caller's
    /// load also clears the old code of a deleted module, which OTP leaves in place.
    pub fn load_purges(&self, name_atom: u32, receipt: Option<CodeOpReceiptKey>) -> bool {
        let is_rust = receipt.is_some_and(|key| key.caller == CodeOpReceiptKey::RUST_CALLER);
        let has_old = is_rust && self.old_id_of(name_atom).is_some();
        (has_old || self.needs_purge(name_atom)) && self.purge_prepared() != Some(name_atom)
    }

    /// Makes every module of `modules` current, or none of them. Returns each module's name
    /// and new generation.
    ///
    /// # Errors
    ///
    /// The first module's refusal, with the code and breakpoints of all of them unchanged.
    pub fn load_together(
        &mut self,
        modules: Vec<CodeModule>,
    ) -> Result<Vec<(u32, u32)>, CodeLoadError> {
        let admitted = self.admit_together(&modules)?;
        self.load_admitted(modules, admitted)
    }

    fn admit_together(
        &self,
        modules: &[CodeModule],
    ) -> Result<Vec<Vec<type_table::IncompatibleSignatureError>>, CodeLoadError> {
        let mut names = std::collections::HashSet::new();
        modules
            .iter()
            .map(|module| {
                if !names.insert(module.name_atom) {
                    return Err(CodeLoadError::OnLoadAlreadyPending);
                }
                self.admit(module, false)
            })
            .collect()
    }

    fn load_admitted(
        &mut self,
        modules: Vec<CodeModule>,
        admitted: Vec<Vec<type_table::IncompatibleSignatureError>>,
    ) -> Result<Vec<(u32, u32)>, CodeLoadError> {
        let mut staged = Vec::with_capacity(modules.len());
        for (module, mismatches) in modules.into_iter().zip(admitted) {
            let name = module.name_atom;
            let (mod_id, _) = self.stage_admitted(module, RawWord::nil(), mismatches);
            staged.push((name, mod_id));
        }
        for &(name, _) in &staged {
            self.commit_on_load(name)?;
        }
        Ok(staged)
    }

    /// `erlang:finish_loading/1`: makes every module of `prepared` current, or none of them.
    /// Old code in the way is the caller's to purge, and a lone `on_load` module stays
    /// pending for the caller to run its `on_load` function
    /// (`erlang:call_on_load_function/1`). Returns each module's name and new generation.
    ///
    /// The code is used up here, with the load, as ERTS does while it holds its code-load
    /// permission (`finish_loading_1`, beam_bif_load.c), so no other caller can load it again.
    ///
    /// # Errors
    ///
    /// [`CodeLoadError::AlreadyLoaded`] for code a caller used before, or the first module's
    /// refusal. All of the code can still be loaded then.
    pub fn finish_loading(
        &mut self,
        prepared: &[Arc<PreparedCode>],
    ) -> Result<Vec<(u32, u32)>, CodeLoadError> {
        let modules: Vec<CodeModule> = prepared
            .iter()
            .map_while(|code| code.module().take())
            .map(|module| *module)
            .collect();
        let admitted = if modules.len() == prepared.len() {
            self.admit_together(&modules)
        } else {
            Err(CodeLoadError::AlreadyLoaded)
        };
        let admitted = match admitted {
            Ok(admitted) => admitted,
            Err(refused) => {
                for (code, module) in prepared.iter().zip(modules) {
                    *code.module() = Some(Box::new(module));
                }
                return Err(refused);
            }
        };
        for code in prepared {
            code.loaded.store(true, Ordering::Release);
        }
        if prepared.iter().any(|code| code.has_on_load) {
            return Ok(modules
                .into_iter()
                .zip(admitted)
                .map(|(module, mismatches)| {
                    let name = module.name_atom;
                    (
                        name,
                        self.stage_admitted(module, RawWord::nil(), mismatches).0,
                    )
                })
                .collect());
        }
        self.load_admitted(modules, admitted)
    }

    /// `erlang:finish_after_on_load/2`: makes pending generation `expected_gen` current
    /// (`keep`) or discards it. Any other pending generation is left alone and the request
    /// is [`CodeOpOutcome::Refused`].
    pub fn finish_on_load(
        &mut self,
        name_atom: u32,
        expected_gen: u32,
        keep: bool,
    ) -> CodeOpOutcome {
        if self.pending_id_of(name_atom) != Some(expected_gen) {
            CodeOpOutcome::Refused
        } else if keep && self.commit_on_load(name_atom).is_ok() {
            CodeOpOutcome::Loaded
        } else {
            self.abort_on_load(name_atom);
            CodeOpOutcome::OnLoadFailed
        }
    }

    /// Registers a freshly lowered module synchronously. See
    /// [`Self::try_register_module`] for the caller's liveness obligation.
    ///
    /// # Panics
    ///
    /// Panics if admission fails.
    pub fn register_module(&mut self, module: CodeModule) -> Arc<CodeModule> {
        self.try_register_module(module)
            .expect("register_module rejected by CodeLoadError")
    }

    /// Registers a freshly lowered module synchronously. If both slots are
    /// occupied, retires `old` after admission and moves `curr` to `old`.
    /// The caller must know the discarded generation has no live users.
    /// Runtime loaders coordinate liveness separately and use
    /// [`Self::stage_on_load`] and [`Self::commit_on_load`].
    pub fn try_register_module(
        &mut self,
        module: CodeModule,
    ) -> Result<Arc<CodeModule>, CodeLoadError> {
        let name_atom = module.name_atom;
        let mismatches = self.admit(&module, true)?;
        self.stage_admitted(module, RawWord::nil(), mismatches);
        self.commit_on_load(name_atom)
    }

    /// Enables or disables strict cross-module hot-reload type signature verification.
    pub fn set_strict_reload_types(&self, strict: bool) {
        self.shared
            .strict_reload_types
            .store(strict, core::sync::atomic::Ordering::Release);
    }

    /// Whether strict cross-module hot-reload type signature verification is enabled.
    #[inline(always)]
    #[must_use]
    pub fn strict_reload_types(&self) -> bool {
        self.shared
            .strict_reload_types
            .load(core::sync::atomic::Ordering::Acquire)
    }

    /// Returns all hot-reload signature mismatch warnings recorded while `strict_reload_types == false`.
    #[must_use]
    pub fn reload_signature_warnings(&self) -> Vec<type_table::IncompatibleSignatureError> {
        self.shared
            .reload_signature_warnings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Drains and returns recorded hot-reload signature mismatch warnings.
    #[must_use]
    pub fn take_reload_signature_warnings(&self) -> Vec<type_table::IncompatibleSignatureError> {
        core::mem::take(
            &mut *self
                .shared
                .reload_signature_warnings
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }

    /// Returns all load-time `-behaviour` / `@behaviour` callback warnings across loaded modules.
    #[must_use]
    pub fn behaviour_warnings(&self) -> Vec<type_table::BehaviourCheckWarning> {
        self.shared
            .behaviour_warnings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Returns load-time `-behaviour` / `@behaviour` callback warnings recorded for `module_name`.
    #[must_use]
    pub fn behaviour_warnings_for_module(
        &self,
        module_name: &str,
    ) -> Vec<type_table::BehaviourCheckWarning> {
        self.shared
            .behaviour_warnings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|w| w.module == module_name)
            .cloned()
            .collect()
    }

    /// Evaluates the candidate's contracts with current modules without
    /// updating the code server. An explicit typed import requires its
    /// export to exist when the callee is loaded. Untyped exports satisfy
    /// the presence check. Inferred bindings compare known signatures.
    #[must_use]
    pub fn collect_reload_signature_mismatches(
        &self,
        candidate: &CodeModule,
    ) -> Vec<type_table::IncompatibleSignatureError> {
        let mut out: Vec<type_table::IncompatibleSignatureError> = Vec::new();
        let target_atom = candidate.name_atom;
        let cand_mod_name = candidate.type_table.module_name_str().unwrap_or("<module>");

        // 1. Reverse checks: active callers (`curr` != `target_atom`) calling exports of `candidate`.
        // 1a. Explicit `TypedImportContract`s on active caller modules (only inspect callers that
        //     have explicit contracts or actually import `target_atom` so unrelated modules stay lazy!).
        for (&caller_mod_atom, slot) in &self.slots {
            if caller_mod_atom == target_atom {
                continue;
            }
            let Some((_, caller_mod)) = &slot.curr else {
                continue;
            };
            let calls_target = caller_mod.type_table.has_explicit_import_specs_fast()
                || caller_mod
                    .imports_table
                    .iter()
                    .any(|imp| imp.mod_atom == target_atom);
            if !calls_target {
                continue;
            }
            let caller_mod_str = caller_mod
                .type_table
                .module_name_str()
                .unwrap_or("<caller>");
            for imp in &caller_mod.type_table.typed_imports {
                if imp.mod_atom != target_atom
                    || imp.sig_fingerprint == type_table::UNTYPED_SIG_FINGERPRINT
                {
                    continue;
                }
                if let Some(err) =
                    Self::explicit_import_mismatch(imp, caller_mod_str, cand_mod_name, candidate)
                    && !out.contains(&err)
                {
                    out.push(err);
                }
            }
        }

        // 1b. Bound reverse-import contracts captured when live callers linked against `target_atom` v1.
        {
            let rev_guard = self
                .shared
                .reverse_import_contracts
                .read()
                .unwrap_or_else(|e| e.into_inner());
            for (&(callee_m, callee_f, callee_ar), contracts) in rev_guard.iter() {
                if callee_m != target_atom {
                    continue;
                }
                for bc in contracts {
                    if bc.caller_mod_atom == target_atom
                        || !self
                            .slots
                            .get(&bc.caller_mod_atom)
                            .is_some_and(|s| s.curr.is_some())
                    {
                        continue;
                    }
                    if let Some(cand_fn) = candidate.type_table.find_function(callee_f, callee_ar)
                        && cand_fn.is_exported
                        && cand_fn.sig_fingerprint != type_table::UNTYPED_SIG_FINGERPRINT
                        && cand_fn.sig_fingerprint != bc.sig_fingerprint
                    {
                        let actual_str = candidate
                            .type_table
                            .compact_sig_for(cand_fn)
                            .unwrap_or("<incompatible>")
                            .to_owned();
                        let err = type_table::IncompatibleSignatureError {
                            caller_mfa: bc.caller_mfa.clone(),
                            callee_mfa: bc.callee_mfa.clone(),
                            expected: bc.expected_sig.clone(),
                            actual: actual_str,
                        };
                        if !out.contains(&err) {
                            out.push(err);
                        }
                    }
                }
            }
        }

        // 2. Forward checks: explicit `TypedImportContract`s on `candidate` against already-loaded callees.
        for imp in &candidate.type_table.typed_imports {
            if imp.mod_atom == target_atom
                || imp.sig_fingerprint == type_table::UNTYPED_SIG_FINGERPRINT
            {
                continue;
            }
            let Some((_, callee_mod)) = self.slots.get(&imp.mod_atom).and_then(|s| s.curr.as_ref())
            else {
                continue;
            };
            let callee_name = core::str::from_utf8(&imp.mod_name).unwrap_or("<callee>");
            if let Some(err) =
                Self::explicit_import_mismatch(imp, cand_mod_name, callee_name, callee_mod)
                && !out.contains(&err)
            {
                out.push(err);
            }
        }

        out
    }

    fn explicit_import_mismatch(
        import: &TypedImportContract,
        caller_name: &str,
        callee_name: &str,
        callee: &CodeModule,
    ) -> Option<IncompatibleSignatureError> {
        let actual = if callee.find_export(import.fun_atom, import.arity).is_none() {
            "<missing export>"
        } else {
            let function = callee
                .type_table
                .find_function(import.fun_atom, import.arity)?;
            if !function.is_exported
                || function.sig_fingerprint == UNTYPED_SIG_FINGERPRINT
                || function.sig_fingerprint == import.sig_fingerprint
            {
                return None;
            }
            callee
                .type_table
                .compact_sig_for(function)
                .unwrap_or("<incompatible>")
        };
        let caller_fun = core::str::from_utf8(&import.caller_fun_name).unwrap_or("*");
        let caller_mfa = if caller_fun == "*" {
            caller_name.to_owned()
        } else {
            format!("{caller_name}:{caller_fun}/{}", import.caller_arity)
        };
        let callee_fun = core::str::from_utf8(&import.fun_name).unwrap_or("<fun>");
        Some(IncompatibleSignatureError {
            caller_mfa,
            callee_mfa: format!("{callee_name}:{callee_fun}/{}", import.arity),
            expected: core::str::from_utf8(&import.expected_sig)
                .unwrap_or("<typed>")
                .to_owned(),
            actual: actual.to_owned(),
        })
    }

    fn invalidate_caller_export_ics_for_target(&self, target_mod_atom: u32) {
        if let Some(slot) = self.slots.get(&target_mod_atom) {
            slot.epoch.bump();
            Self::sync_slot_gen_epochs(slot, &self.shared.mod_gen_epochs);
        }
        for (&mod_atom, slot) in &self.slots {
            if mod_atom == target_mod_atom {
                continue;
            }
            if let Some((_, caller_mod)) = &slot.curr {
                for ec in &caller_mod.ext_calls {
                    if ec.mod_atom == target_mod_atom
                        && let Some(ic) = caller_mod.export_ics.get(ec.export_ic_idx as usize)
                    {
                        ic.cached_epoch.store(0, Ordering::Release);
                        ic.target_rx_ptr.store(0, Ordering::Release);
                        ic.target_mod_and_pc.store(0, Ordering::Release);
                    }
                }
            }
        }
    }

    /// Records contracts that current callers inferred from the existing target
    /// generation, including when admission later rejects the candidate.
    fn ensure_reverse_imports_bound_for_target(&self, target_atom: u32, prev_curr: &CodeModule) {
        let prev_mod_name = prev_curr
            .type_table
            .module_name_fast()
            .unwrap_or("<callee>");
        let mut rev = self
            .shared
            .reverse_import_contracts
            .write()
            .unwrap_or_else(|e| e.into_inner());
        for (&caller_atom, slot) in &self.slots {
            if caller_atom == target_atom {
                continue;
            }
            let Some((_, caller_mod)) = &slot.curr else {
                continue;
            };
            if !caller_mod
                .ext_calls
                .iter()
                .any(|ec| ec.mod_atom == target_atom)
            {
                continue;
            }
            let first_callers = Self::first_ext_callers(caller_mod);
            for (ext_idx, ec) in caller_mod.ext_calls.iter().enumerate() {
                if ec.mod_atom != target_atom {
                    continue;
                }
                let key = (target_atom, ec.fun_atom, ec.arity);
                if rev
                    .get(&key)
                    .is_some_and(|v| v.iter().any(|b| b.caller_mod_atom == caller_atom))
                {
                    continue;
                }
                let Some(callee_fn) = prev_curr.type_table.find_function(ec.fun_atom, ec.arity)
                else {
                    continue;
                };
                if !callee_fn.is_exported
                    || callee_fn.sig_fingerprint == type_table::UNTYPED_SIG_FINGERPRINT
                {
                    continue;
                }
                let callee_fn_name = prev_curr
                    .type_table
                    .string_at(callee_fn.fun_name_idx)
                    .unwrap_or("<fun>");
                let callee_mfa = format!("{prev_mod_name}:{callee_fn_name}/{}", ec.arity);
                let expected_sig = prev_curr
                    .type_table
                    .compact_sig_for(callee_fn)
                    .unwrap_or("<typed>")
                    .to_owned();
                let caller_mfa = Self::bound_caller_mfa(
                    caller_mod,
                    first_callers.get(&(ext_idx as u32)).copied(),
                );
                rev.entry(key)
                    .or_default()
                    .push(type_table::BoundReverseImport {
                        caller_mod_atom: caller_atom,
                        caller_mfa,
                        callee_mfa,
                        sig_fingerprint: callee_fn.sig_fingerprint,
                        expected_sig,
                    });
            }
        }
    }

    // One descriptor can serve several call sites. Use the first enclosing
    // function as a representative label when its metadata is available.
    fn first_ext_callers(module: &CodeModule) -> HashMap<u32, &FunctionDesc> {
        let mut callers = HashMap::new();
        for (pc, &insn) in module.insns.iter().enumerate() {
            let op = insn.op_byte();
            if (op == Opcode::BCallExt as u8 || op == Opcode::BCallExtOnly as u8)
                && let std::collections::hash_map::Entry::Vacant(entry) =
                    callers.entry(insn.imm_u32())
                && let Some(function) = module.function_containing_pc(pc as u32)
            {
                entry.insert(function);
            }
        }
        callers
    }

    fn bound_caller_mfa(module: &CodeModule, caller: Option<&FunctionDesc>) -> String {
        let module_name = module.type_table.module_name_fast().unwrap_or("<caller>");
        let Some(caller) = caller else {
            return module_name.to_owned();
        };
        let function_name = module
            .type_table
            .find_function(caller.fun_atom, caller.arity)
            .and_then(|f| module.type_table.string_at(f.fun_name_idx))
            .unwrap_or("<fn>");
        format!("{module_name}:{function_name}/{}", caller.arity)
    }

    fn bind_reverse_import_contracts_for_module(&self, caller_mod: &CodeModule) {
        let caller_atom = caller_mod.name_atom;
        let mut rev = self
            .shared
            .reverse_import_contracts
            .write()
            .unwrap_or_else(|e| e.into_inner());
        rev.retain(|_, contracts| {
            contracts.retain(|c| c.caller_mod_atom != caller_atom);
            !contracts.is_empty()
        });

        let caller_mod_name = caller_mod
            .type_table
            .module_name_fast()
            .unwrap_or("<callee>");
        let first_callers = Self::first_ext_callers(caller_mod);

        for (ext_idx, ec) in caller_mod.ext_calls.iter().enumerate() {
            if ec.mod_atom == caller_atom {
                continue;
            }
            let Some((_, callee_mod)) = self.slots.get(&ec.mod_atom).and_then(|s| s.curr.as_ref())
            else {
                continue;
            };
            let Some(callee_fn) = callee_mod.type_table.find_function(ec.fun_atom, ec.arity) else {
                continue;
            };
            if !callee_fn.is_exported
                || callee_fn.sig_fingerprint == type_table::UNTYPED_SIG_FINGERPRINT
            {
                continue;
            }
            let callee_mod_name = callee_mod
                .type_table
                .module_name_str()
                .unwrap_or("<callee>");
            let callee_fn_name = callee_mod
                .type_table
                .string_at(callee_fn.fun_name_idx)
                .unwrap_or("<fun>");
            let callee_mfa = format!("{callee_mod_name}:{callee_fn_name}/{}", ec.arity);
            let expected_sig = callee_mod
                .type_table
                .compact_sig_for(callee_fn)
                .unwrap_or("<typed>")
                .to_owned();

            let caller_mfa =
                Self::bound_caller_mfa(caller_mod, first_callers.get(&(ext_idx as u32)).copied());

            rev.entry((ec.mod_atom, ec.fun_atom, ec.arity))
                .or_default()
                .push(type_table::BoundReverseImport {
                    caller_mod_atom: caller_atom,
                    caller_mfa,
                    callee_mfa,
                    sig_fingerprint: callee_fn.sig_fingerprint,
                    expected_sig,
                });
        }

        // Bind existing callers to newly available typed exports. This scan
        // reads descriptors and uses the caller's module name as its label.
        if !caller_mod.type_table.functions.is_empty() {
            for (&other_atom, slot) in &self.slots {
                if other_atom == caller_atom {
                    continue;
                }
                let Some((_, other_mod)) = &slot.curr else {
                    continue;
                };
                let other_mod_name = other_mod.type_table.module_name_str().unwrap_or("<caller>");
                for ec in &other_mod.ext_calls {
                    if ec.mod_atom != caller_atom {
                        continue;
                    }
                    let Some(my_fn) = caller_mod.type_table.find_function(ec.fun_atom, ec.arity)
                    else {
                        continue;
                    };
                    if !my_fn.is_exported
                        || my_fn.sig_fingerprint == type_table::UNTYPED_SIG_FINGERPRINT
                    {
                        continue;
                    }
                    let key = (caller_atom, ec.fun_atom, ec.arity);
                    let already = rev
                        .get(&key)
                        .is_some_and(|v| v.iter().any(|b| b.caller_mod_atom == other_atom));
                    if already {
                        continue;
                    }
                    let my_fn_name = caller_mod
                        .type_table
                        .string_at(my_fn.fun_name_idx)
                        .unwrap_or("<fun>");
                    let callee_mfa = format!("{caller_mod_name}:{my_fn_name}/{}", ec.arity);
                    let expected_sig = caller_mod
                        .type_table
                        .compact_sig_for(my_fn)
                        .unwrap_or("<typed>")
                        .to_owned();
                    rev.entry(key)
                        .or_default()
                        .push(type_table::BoundReverseImport {
                            caller_mod_atom: other_atom,
                            caller_mfa: other_mod_name.to_owned(),
                            callee_mfa,
                            sig_fingerprint: my_fn.sig_fingerprint,
                            expected_sig,
                        });
                }
            }
        }
    }

    /// Stages a freshly lowered module synchronously and makes it current when
    /// the hook returns `Ok(())`. A hook error or unwind aborts the pending
    /// generation. When both code slots are occupied, the old generation is
    /// retired after admission and before the hook. The caller must know
    /// that this generation has no live users.
    ///
    /// # Panics
    ///
    /// Admission errors panic before the hook runs. A panic in the hook
    /// propagates after pending code is aborted.
    pub fn load_with_on_load<E>(
        &mut self,
        module: CodeModule,
        on_load_hook: impl FnOnce(&CodeModule) -> Result<(), E>,
    ) -> Result<Arc<CodeModule>, E> {
        let name_atom = module.name_atom;
        let mismatches = self
            .admit(&module, true)
            .expect("load_with_on_load rejected by CodeLoadError");
        let (_, arc_mod) = self.stage_admitted(module, RawWord::nil(), mismatches);

        let guard = DropGuard::new(self, move |srv| {
            let _ = srv.abort_on_load(name_atom);
        });

        on_load_hook(&arc_mod)?;

        let srv = DropGuard::dismiss(guard);
        Ok(srv
            .commit_on_load(name_atom)
            .expect("commit staged on_load module"))
    }

    /// OTP `erlang:check_process_code/2` primitive: returns `true` iff a process holds a live
    /// direct pointer (`active_mod_id` IP, `call_frames` return continuation, or `catch_frames`
    /// landing pad) into the specified `(name_atom, code_gen)` module generation.
    pub fn check_process_code(
        &self,
        name_atom: u32,
        code_gen: CodeGen,
        active_mod_id: Option<u32>,
        call_frames: &[CallFrame],
        catch_frames: &[CatchFrame],
    ) -> bool {
        let Some(slot) = self.slots.get(&name_atom) else {
            return false;
        };
        let target_id = match code_gen {
            CodeGen::Current => slot.curr.as_ref().map(|&(id, _)| id),
            CodeGen::Old => slot.old.as_ref().map(|&(id, _)| id),
            CodeGen::PendingOnLoad => slot.pending.as_ref().map(|&(id, _)| id),
        };
        let Some(tid) = target_id else {
            return false;
        };
        Self::frames_hold_mod_id(tid, active_mod_id, call_frames, catch_frames)
    }

    #[inline]
    pub fn frames_hold_mod_id(
        target_mod_id: u32,
        active_mod_id: Option<u32>,
        call_frames: &[CallFrame],
        catch_frames: &[CatchFrame],
    ) -> bool {
        if active_mod_id == Some(target_mod_id) {
            return true;
        }
        if call_frames.iter().any(|f| f.caller_mod_id == target_mod_id) {
            return true;
        }
        catch_frames.iter().any(|cf| cf.mod_id == target_mod_id)
    }

    /// What [`Self::delete_module`] would answer for `name_atom`, without changing anything.
    pub fn delete_module_outcome(&self, name_atom: u32) -> CodeOpOutcome {
        match self.slots.get(&name_atom) {
            None => CodeOpOutcome::NotLoaded,
            Some(slot) if slot.old.is_some() => CodeOpOutcome::NotPurged,
            Some(_) => CodeOpOutcome::Deleted,
        }
    }

    /// OTP `erlang:delete_module/1` (`beam_bif_load.c`): moves `curr -> old` (`ExportIC`
    /// invalidated via `ModuleEpoch`). `Ok(false)` means the module was never loaded
    /// (`undefined`), and `Err(CodeLoadError::NotPurged)` that `old` is still occupied. A module
    /// that was loaded once keeps its entry, so deleting it again after a purge is `Ok(true)`.
    pub fn delete_module(&mut self, name_atom: u32) -> Result<bool, CodeLoadError> {
        self.commit_export_stubs();
        // A refused delete leaves the code, and so its breakpoints, in place.
        if self.slots.get(&name_atom).is_some_and(|s| s.old.is_none()) {
            self.forget_breakpoints(name_atom);
        }
        let Some(slot) = self.slots.get_mut(&name_atom) else {
            return Ok(false);
        };
        if slot.old.is_some() {
            return Err(CodeLoadError::NotPurged);
        }
        let Some((prev_id, prev_arc)) = slot.curr.take() else {
            slot.instrumented = None;
            return Ok(true);
        };
        slot.instrumented = None;
        self.shared.cow_line_breakpoints.forget(name_atom);
        self.shared
            .cow_instrumented_by_mod
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&name_atom);
        Self::retain_export_entries(&mut self.active_export_stubs, name_atom, &prev_arc);
        prev_arc
            .flags
            .fetch_or(MODULE_FLAG_OLD_GEN, Ordering::AcqRel);
        if let Some(ge) = self.shared.mod_gen_epochs.get(prev_id as usize) {
            ge.store(0, Ordering::Release);
        }
        slot.old = Some((prev_id, prev_arc));
        slot.epoch.bump();
        Self::sync_slot_gen_epochs(slot, &self.shared.mod_gen_epochs);
        self.epoch = self.epoch.wrapping_add(1);
        // Bound contracts follow current callers. A later first load of
        // this atom must not inherit the deleted caller's contracts.
        self.shared
            .reverse_import_contracts
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, contracts| {
                contracts.retain(|c| c.caller_mod_atom != name_atom);
                !contracts.is_empty()
            });
        Ok(true)
    }

    /// Closes `name_atom`'s old generation to new callers while a purge checks which
    /// processes still use it. Calls by name already reach only current code; a fun call
    /// that only this generation can run waits ([`Self::purging_fun_module`]). Returns the
    /// generation, or `None` without old code.
    pub fn begin_purge(&mut self, name_atom: u32) -> Option<u32> {
        let old_id = self.old_id_of(name_atom)?;
        if !self.purging.contains(&old_id) {
            self.purging.push(old_id);
            self.view_stamp = NEXT_CS_VIEW_STAMP.fetch_add(1, Ordering::Relaxed);
        }
        Some(old_id)
    }

    /// Reopens the generation [`Self::begin_purge`] closed.
    pub fn abort_purge(&mut self, old_id: u32) {
        self.purging.retain(|&id| id != old_id);
        self.view_stamp = NEXT_CS_VIEW_STAMP.fetch_add(1, Ordering::Relaxed);
    }

    /// Aborts the purge a `purge_module(_, prepare)` left waiting for its next step, when the
    /// VM stops. Returns its module and the generation that takes calls again, if any.
    pub fn abort_prepared_purge(&mut self) -> Option<(u32, Option<u32>)> {
        let module = self.purge_prepared()?;
        self.set_purge_prepared(None);
        let old_id = self.old_id_of(module);
        if let Some(old_id) = old_id {
            self.abort_purge(old_id);
        }
        Some((module, old_id))
    }

    /// Whether a purge is checking a generation ([`Self::begin_purge`]).
    #[inline]
    pub fn is_purging(&self) -> bool {
        !self.purging.is_empty()
    }

    /// OTP `code:soft_purge/1`: purges `old` iff `any_lingering(old_mod_id)` returns `false`.
    pub fn soft_purge(&mut self, name_atom: u32, any_lingering: impl FnOnce(u32) -> bool) -> bool {
        self.commit_export_stubs();
        let Some(slot) = self.slots.get_mut(&name_atom) else {
            return true;
        };
        let Some((old_id, _)) = slot.old.as_ref() else {
            return true;
        };
        let old_id = *old_id;
        if any_lingering(old_id) {
            return false;
        }
        slot.old = None;
        self.purging.retain(|&id| id != old_id);
        retire_generation(&mut self.modules_by_id, &self.shared, old_id);
        self.view_stamp = NEXT_CS_VIEW_STAMP.fetch_add(1, Ordering::Relaxed);
        if let Some(ge) = self.shared.mod_gen_epochs.get(old_id as usize) {
            ge.store(0, Ordering::Release);
        }
        slot.epoch.bump();
        Self::sync_slot_gen_epochs(slot, &self.shared.mod_gen_epochs);
        true
    }

    /// OTP `code:purge/1`: invokes `kill_lingering(old_mod_id)` to terminate every lingering
    /// process holding `old_mod_id` with reason `:killed`, drops `old`, and returns `true` iff
    /// at least one lingering process was killed. If the callback unwinds,
    /// the old generation remains installed.
    pub fn purge(&mut self, name_atom: u32, kill_lingering: impl FnOnce(u32) -> usize) -> bool {
        self.commit_export_stubs();
        let Some(slot) = self.slots.get_mut(&name_atom) else {
            return false;
        };
        let Some(&(old_id, _)) = slot.old.as_ref() else {
            return false;
        };
        let killed = kill_lingering(old_id);
        slot.old = None;
        self.purging.retain(|&id| id != old_id);
        retire_generation(&mut self.modules_by_id, &self.shared, old_id);
        self.view_stamp = NEXT_CS_VIEW_STAMP.fetch_add(1, Ordering::Relaxed);
        if let Some(ge) = self.shared.mod_gen_epochs.get(old_id as usize) {
            ge.store(0, Ordering::Release);
        }
        slot.epoch.bump();
        Self::sync_slot_gen_epochs(slot, &self.shared.mod_gen_epochs);
        killed > 0
    }

    #[inline]
    fn sync_slot_gen_epochs(slot: &ModuleGenerationSlot, gen_epochs: &[AtomicU64]) {
        if let Some((old_id, _)) = slot.old.as_ref()
            && let Some(ge) = gen_epochs.get(*old_id as usize)
        {
            ge.store(0, Ordering::Release);
        }
        if let Some((pend_id, _)) = slot.pending.as_ref()
            && let Some(ge) = gen_epochs.get(*pend_id as usize)
        {
            ge.store(0, Ordering::Release);
        }
        if let Some((curr_id, _)) = slot.curr.as_ref()
            && let Some(ge) = gen_epochs.get(*curr_id as usize)
        {
            let active_ep = if slot.pending.is_some() {
                0
            } else {
                slot.epoch.get()
            };
            ge.store(active_ep, Ordering::Release);
        }
    }

    /// Inserts `module`'s literals into the global pool as one block and rebases its
    /// `SPACE_LITERAL` pointers onto it. The block is published when a reader first
    /// needs it: a process adopts [`Self::global_literals`] before it runs code of this
    /// version, so it never sees an unpublished module's literal pointer.
    fn relocate_module_literals(&mut self, module: &mut CodeModule) {
        if module.literal_pool.len() <= 1 {
            module.literal_pool = LiteralSnapshot::empty();
            return;
        }
        // Module's literal pool reserves index `0` as `Nil` and places objects starting at `1`.
        let tail = &module.literal_pool[1..];
        let mut delta = 0;
        let mut ext_funs: Vec<(u32, u32, u8)> = Vec::new();
        let block = self
            .shared
            .literals
            .insert(tail.len(), Arc::from([]), |base, dst| {
                delta = base - 1;
                // Every rebased local coordinate lies in this block and must
                // fit in RawWord's packed word index.
                let last = base + dst.len() - 1;
                debug_assert_eq!(
                    RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, last).ptr_index(),
                    last
                );
                relocate_literal_words(tail, dst, delta, module.fun_entry_id, &mut ext_funs);
            });
        if !ext_funs.is_empty() {
            Arc::make_mut(&mut self.active_export_stubs).extend(ext_funs);
        }
        module.literal_block = Some(block.base);
        for root in module.root_literals.iter_mut() {
            *root = shift_lit_ptr(*root, delta);
        }
        module.attributes_lit = shift_lit_ptr(module.attributes_lit, delta);
        module.compile_info_lit = shift_lit_ptr(module.compile_info_lit, delta);
        module.debug_info_lit = shift_lit_ptr(module.debug_info_lit, delta);
        for lit_root in module.lit_table_roots.iter_mut() {
            *lit_root = shift_lit_ptr(*lit_root, delta);
        }
        for map_op in module.map_ops.iter_mut() {
            if let Some(kt) = map_op.literal_key_tuple.as_mut() {
                *kt = shift_lit_ptr(*kt, delta);
            }
        }
        for rec in module.record_defs.iter_mut() {
            rec.keys_lit_word = shift_lit_ptr(rec.keys_lit_word, delta);
        }
        self.global_lit_version = self.global_lit_version.max(block.version);
        module.literal_pool = LiteralSnapshot::empty();
    }
}

/// Copies a module's literal objects after the reserved nil to an equal-sized
/// destination, rebasing local coordinates and stamping local fun entries.
fn relocate_literal_words(
    tail: &[RawWord],
    out: &mut [RawWord],
    delta: usize,
    mod_id: u32,
    ext_funs: &mut Vec<(u32, u32, u8)>,
) {
    let mut cursor = 0usize;
    while cursor < tail.len() {
        let w0 = tail[cursor];
        if (w0.0 & TAG_MASK) != TAG_HEADER {
            // 2-word `Cons` cell in `SPACE_LITERAL`.
            out[cursor] = shift_lit_ptr(w0, delta);
            out[cursor + 1] = shift_lit_ptr(tail[cursor + 1], delta);
            cursor += 2;
        } else if (w0.0 & HDR_SUBTAG_MASK) == HDR_CLOSURE
            && (((w0.0 >> 7) & 0xFF) as u8 & dreamvm_core_word::CLOSURE_FLAG_EXT_FUN) == 0
        {
            let flags = ((w0.0 >> 7) & 0xFF) as u8;
            let payload = RawWord::header_payload(w0.0);
            let orig_packed = tail[cursor + 1].0;
            let new_packed = (mod_id as u64) | (orig_packed & 0xFFFF_FFFF_0000_0000);
            out[cursor] = RawWord::closure_header(payload, flags | CLOSURE_FLAG_HAS_MOD_ID);
            out[cursor + 1] = RawWord(new_packed);
            for off in 2..(2 + payload) {
                out[cursor + off] = shift_lit_ptr(tail[cursor + off], delta);
            }
            cursor += 2 + payload;
        } else {
            if (w0.0 & HDR_SUBTAG_MASK) == HDR_CLOSURE {
                let flags = ((w0.0 >> 7) & 0xFF) as u8;
                if (flags & dreamvm_core_word::CLOSURE_FLAG_EXT_FUN) != 0
                    && let Some(&packed_w) = tail.get(cursor + 1)
                    && let Some(arity) = tail
                        .get(cursor + 2)
                        .and_then(|w| w.as_small())
                        .and_then(|n| u8::try_from(n).ok())
                {
                    ext_funs.push(((packed_w.0 >> 32) as u32, packed_w.0 as u32, arity));
                }
            }
            let payload = RawWord::header_payload(w0.0);
            let (total, traced_start, traced_end) = match w0.0 & HDR_SUBTAG_MASK {
                HDR_TUPLE => (1 + payload, 1, 1 + payload),
                HDR_FLATMAP => (2 + payload, 1, 2 + payload),
                HDR_HEAP_BIN => (1 + payload.div_ceil(8), 0, 0),
                HDR_BIG_INT => (1 + payload, 0, 0),
                HDR_REFC_BIN | HDR_FLOAT | HDR_LOCAL_REF | dreamvm_core_word::HDR_COLD_HANDLE => {
                    (2, 0, 0)
                }
                HDR_SUB_BIN => (4, 1, 2),
                HDR_HAMT_NODE => {
                    let total = RawWord::hamt_node_words(w0.0);
                    (total, 1, total)
                }
                HDR_CLOSURE => (2 + payload, 2, 2 + payload),
                HDR_NATIVE_REC => (3 + payload, 2, 3 + payload),
                _ => (1, 0, 0),
            };
            for off in 0..total {
                let w = tail[cursor + off];
                out[cursor + off] = if off >= traced_start && off < traced_end {
                    shift_lit_ptr(w, delta)
                } else {
                    w
                };
            }
            cursor += total;
        }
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
#[path = "tests/export_ic_publication.rs"]
mod export_ic_publication;

#[cfg(all(test, feature = "loader"))]
#[path = "tests/type_table_reload_and_behaviours.rs"]
mod type_table_reload_and_behaviours;

#[cfg(test)]
#[path = "tests/code_server.rs"]
mod code_server_tests;

#[cfg(all(test, feature = "loader"))]
#[path = "tests/loader_source_names.rs"]
mod loader_source_names;

#[cfg(test)]
mod hook_replacement_locks {
    use super::*;
    use core::sync::atomic::{AtomicBool, Ordering};

    /// A replaced host hook's final capture runs after the setter released
    /// its lock, so it may call back into this server without deadlocking.
    #[test]
    fn a_replaced_host_writer_is_dropped_outside_the_lock() {
        let server = Arc::new(CodeServer::new());
        struct FinalCapture {
            lock_free: Arc<AtomicBool>,
            server: Arc<CodeServer>,
        }
        impl Drop for FinalCapture {
            fn drop(&mut self) {
                self.lock_free.store(
                    self.server.host_writer.try_write().is_ok(),
                    Ordering::SeqCst,
                );
            }
        }
        let install_with_capture = |server: &Arc<CodeServer>, lock_free: Arc<AtomicBool>| {
            let capture = FinalCapture {
                lock_free,
                server: Arc::clone(server),
            };
            let hook: HostWriteFn = Arc::new(move |_, _| {
                let _ = &capture;
                Ok(())
            });
            server.set_host_writer(hook);
        };

        let replaced_flag = Arc::new(AtomicBool::new(false));
        install_with_capture(&server, Arc::clone(&replaced_flag));
        // Replacing the stored writer drops it; its final capture must
        // observe the setter's lock already released.
        install_with_capture(&server, Arc::new(AtomicBool::new(false)));
        assert!(
            replaced_flag.load(Ordering::SeqCst),
            "the replaced writer must be dropped after the lock is released"
        );
    }

    /// Invoking the installed writer must run it outside the read guard, so
    /// the callback can itself take this server's locks.
    #[test]
    fn an_invoked_host_writer_runs_outside_the_read_guard() {
        let server = Arc::new(CodeServer::new());
        let lock_free = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&lock_free);
        let callback_server = Arc::clone(&server);
        let hook: HostWriteFn = Arc::new(move |_, _| {
            observed.store(
                callback_server.host_writer.try_write().is_ok(),
                Ordering::SeqCst,
            );
            Ok(())
        });
        server.set_host_writer(hook);
        server
            .write_host_output(true, b"probe")
            .expect("host writer runs");
        assert!(
            lock_free.load(Ordering::SeqCst),
            "the writer must be invoked with this server's lock released"
        );
    }

    /// A prelowered iterator that queries the cache while being consumed
    /// cannot re-lock it: the iterator is consumed before the mutex is taken.
    #[cfg(feature = "loader")]
    #[test]
    fn a_self_querying_prelowered_iterator_consumes_before_locking() {
        let server = Arc::new(CodeServer::new());
        let options = beam_loader::LoadOptions::default();
        let cache_free = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&cache_free);
        let module = CodeModule::new(1, &[Insn::ret(0)], Arc::from([RawWord::nil()]), &[], 0);
        let cache_server = Arc::clone(&server);
        let iterator = [module].into_iter().inspect(move |m| {
            let _ = m;
            observed.store(
                cache_server.prelowered_modules.try_lock().is_ok(),
                Ordering::SeqCst,
            );
        });
        server.insert_prelowered_modules(options, iterator);
        assert!(
            cache_free.load(Ordering::SeqCst),
            "the cache must not be locked while the iterator is consumed"
        );
        assert_eq!(server.prelowered_module_count(), 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_batch_never_reports_its_code_as_loaded() {
        let prepared = || {
            let module = CodeModule::new(7, &[Insn::ret(0)], Arc::from([]), &[], 0);
            Arc::new(PreparedCode::new(module))
        };
        // Two images of one module cannot load together.
        let batch = [prepared(), prepared()];
        let mut server = CodeServer::new();
        std::thread::scope(|scope| {
            // Stops the load after it has taken the first image.
            let second = batch[1].module();
            let load = scope.spawn(|| server.finish_loading(&batch));
            while batch[0].module().is_some() {
                std::thread::yield_now();
            }
            let was_loaded = batch[0].is_loaded();
            drop(second);
            assert!(!was_loaded);
            let refused = load.join().expect("load returns");
            assert_eq!(refused, Err(CodeLoadError::OnLoadAlreadyPending));
        });
        assert!(batch.iter().all(|code| !code.is_loaded()));

        server.finish_loading(&batch[..1]).expect("still loadable");
        assert!(batch[0].is_loaded() && !batch[1].is_loaded());
        assert_eq!(
            server.finish_loading(&batch[..1]),
            Err(CodeLoadError::AlreadyLoaded)
        );
    }

    #[test]
    fn synthetic_operands_preserve_full_register_indices() {
        assert_eq!(Insn::load_small(255, 1).a(), 255);
        let mov = Insn::mov(254, 253);
        assert_eq!((mov.a(), mov.b()), (254, 253));
        let add = Insn::add_small(252, 251, 250);
        assert_eq!((add.a(), add.b(), add.c()), (252, 251, 250));
    }

    #[test]
    fn type_test_kind_discriminants_agree_with_the_decode_table() {
        for byte in 0_u8..=15 {
            let kind = TypeTestKind::from_u8(byte).expect("every 4-bit discriminant decodes");
            assert_eq!(kind as u8, byte);
        }
        assert_eq!(TypeTestKind::from_u8(16), None);
    }

    #[test]
    fn export_entry_active_retains_loaded_exports_and_staged_stubs() {
        let mut cs = CodeServer::new();
        let (m, f, a) = (7_001, 7_002, 1);
        assert!(!cs.export_entry_active(m, f, a));
        let mut module = CodeModule::new(
            m,
            &[Insn::load_small(0, 1), Insn::ret(0)],
            Arc::from([RawWord::nil()]),
            &[],
            0,
        );
        module.exports.insert((f, a), 0);
        cs.register_module(module);
        assert!(cs.export_entry_active(m, f, a));
        assert!(!cs.export_entry_active(m, f, a + 1));
        assert_eq!(cs.delete_module(m), Ok(true));
        assert!(cs.export_entry_active(m, f, a));
        cs.make_export_stub(m, f, a + 1);
        assert!(!cs.export_entry_active(m, f, a + 1));
        assert!(cs.soft_purge(m, |_| false));
        assert!(cs.export_entry_active(m, f, a + 1));
    }

    #[test]
    fn jump_tables_resolve_keys_and_default_targets() {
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
    }

    #[test]
    fn dense_int_offsets_beyond_the_span_fail_without_overflow() {
        // A `min_val` from outside the TAG_SMALL domain (public constructor,
        // snapshot decoder) must not wrap the offset arithmetic; the lookup
        // answers the fail target instead.
        let extreme = JumpTableDesc::dense_int(i64::MIN, &[100, 101], 999);
        assert_eq!(extreme.resolve(RawWord::small(0)), 999);
        assert_eq!(extreme.resolve(RawWord::small(1 << 59)), 999);

        let negative_base = JumpTableDesc::dense_int(-4, &[100, 101, 102, 103, 104], 999);
        assert_eq!(negative_base.resolve(RawWord::small(-4)), 100);
        assert_eq!(negative_base.resolve(RawWord::small(-1)), 103);
        assert_eq!(negative_base.resolve(RawWord::small(0)), 104);
        assert_eq!(negative_base.resolve(RawWord::small(1)), 999);
    }

    #[test]
    fn spec_verified_detects_attr_proplist_true_and_rejects_missing_or_false() {
        let atoms = dreamvm_core_word::AtomTable::new();
        let verified_key = atoms.intern("dreamvm_spec_verified");
        let other_key = atoms.intern("vsn");

        // Literal word zero is reserved. Each root is a one-entry attribute list.
        let lits = vec![
            RawWord::nil(),
            // [1..3]: [true]
            RawWord::atom(dreamvm_core_word::ATOM_TRUE),
            RawWord::nil(),
            // [3..6]: {dreamvm_spec_verified, [true]}
            RawWord::tuple_header(2),
            RawWord::atom(verified_key),
            RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, 1),
            // [6..8]: [{dreamvm_spec_verified, [true]}]
            RawWord::direct(dreamvm_core_word::TAG_TUPLE, SPACE_LITERAL, 3),
            RawWord::nil(),
            // [8..11]: {vsn, 1}
            RawWord::tuple_header(2),
            RawWord::atom(other_key),
            RawWord::small(1),
            // [11..13]: [{vsn, 1}]
            RawWord::direct(dreamvm_core_word::TAG_TUPLE, SPACE_LITERAL, 8),
            RawWord::nil(),
        ];

        let mut verified_mod = CodeModule::new(
            atoms.intern("verified_mod"),
            &[Insn::ret(0)],
            Arc::from(lits),
            &[],
            0,
        );
        verified_mod.attributes_lit =
            RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, 6);
        assert!(verified_mod.is_spec_verified(Some(&atoms)));

        verified_mod.attributes_lit =
            RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, 11);
        assert!(!verified_mod.is_spec_verified(Some(&atoms)));

        // A coordinate past the end of the snapshot is also rejected.
        verified_mod.attributes_lit =
            RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, 13);
        assert!(!verified_mod.is_spec_verified(Some(&atoms)));

        let false_lits = vec![
            RawWord::nil(),
            RawWord::atom(dreamvm_core_word::ATOM_FALSE),
            RawWord::nil(),
            RawWord::tuple_header(2),
            RawWord::atom(verified_key),
            RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, 1),
            RawWord::direct(dreamvm_core_word::TAG_TUPLE, SPACE_LITERAL, 3),
            RawWord::nil(),
        ];
        let mut false_mod = CodeModule::new(
            atoms.intern("false_mod"),
            &[Insn::ret(0)],
            Arc::from(false_lits),
            &[],
            0,
        );
        false_mod.attributes_lit = RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_LITERAL, 6);
        assert!(!false_mod.is_spec_verified(Some(&atoms)));
    }

    #[test]
    fn boot_snapshot_preserves_fun_identity_and_retired_lambdas_across_purge_and_reload() {
        let atoms = Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
        let mod_name = atoms.intern("fun_snap_purge_mod");
        let make_mod = |md5: [u8; 16], old_uniq: u32| {
            let mut m =
                CodeModule::new(mod_name, &[Insn::ret(0)], Arc::from([RawWord::NIL]), &[], 0);
            m.md5 = md5;
            let mut lams = Vec::new_in(OriginAlloc::new());
            lams.push(LambdaDesc {
                fun_atom: atoms.intern("-f/0-fun-0-"),
                arity: 1,
                num_free: 0,
                entry_pc: 0,
                index: 0,
                old_index: 0,
                old_uniq,
            });
            m.lambdas = lams.into_boxed_slice();
            m
        };

        let md5_a = [0xAA; 16];
        let md5_b = [0xBB; 16];

        let mut cs = CodeServer::new();
        atoms.attach_fun_table(Arc::clone(&cs.fun_identities));

        // Load g0 (md5_a) -> reload g1 (md5_b) -> purge g0 -> reload g2 (md5_a).
        cs.register_module(make_mod(md5_a, 111));
        let g0 = cs.active_id_of(mod_name).unwrap();
        cs.register_module(make_mod(md5_b, 222));
        let g1 = cs.active_id_of(mod_name).unwrap();
        assert!(!cs.purge(mod_name, |_| 0));
        assert!(cs.get_by_id(g0).is_none(), "g0 is purged");
        cs.register_module(make_mod(md5_a, 111));
        let g2 = cs.active_id_of(mod_name).unwrap();
        assert_ne!(g2, g0);
        assert_eq!(cs.get_by_id(g2).unwrap().fun_entry_id, g0);

        // Export and restore boot snapshot.
        let snapshot = cs.export_boot_snapshot();
        let restored = CodeServer::from_boot_snapshot(
            snapshot_codec::CodeServerRestoreInput {
                epoch: snapshot.epoch,
                modules_by_id: &snapshot.modules_by_id,
                module_atoms_by_id: &snapshot.module_atoms_by_id,
                slots: &snapshot.slots,
                active_export_stubs: &snapshot.active_export_stubs,
                fun_entries: &snapshot.fun_entries,
                fun_identities: &snapshot.fun_identities,
                retired_lambdas: &snapshot.retired_lambdas,
                literal_source: dreamvm_core_heap::literal_pool::LiteralWordsSource::Owned(
                    snapshot.literal_words,
                ),
                literal_blocks: vec![],
                persistent_terms: &snapshot.persistent_terms,
                app_env: snapshot.app_env,
                started_apps: &snapshot.started_apps,
                autoload_paths: &snapshot.autoload_paths,
                autoload_handed_off: snapshot.autoload_handed_off,
                autoload_kept: snapshot.autoload_kept,
                code_server_started: snapshot.code_server_started,
                boot_started: snapshot.boot_started,
                export_redirect: snapshot.export_redirect,
                boot_init: snapshot.boot_init,
                literal_area_collector: snapshot.literal_area_collector,
                system_logger: snapshot.system_logger,
                init_args: snapshot.init_args,
                plain_args: snapshot.plain_args,
                isolate_fresh_ics: false,
            },
            dreamvm_core_heap::cold_resources::SharedColdResourceTable::new(),
            |_| None,
        );
        let atoms_restored = Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
        assert_eq!(atoms_restored.intern("fun_snap_purge_mod"), mod_name);
        atoms_restored.attach_fun_table(Arc::clone(&restored.fun_identities));

        // 1. `fun_generation(g0)` resolves to `g2` (no `{badfun, F}`).
        let (target_gen, target_mod) = restored
            .fun_generation(g0)
            .expect("fun_generation must resolve purged fun_entry_id to reloaded g2");
        assert_eq!(target_gen, g2);
        assert_eq!(target_mod.md5, md5_a);
        assert!(restored.fun_code(g0).is_some());
        assert!(restored.fun_generation(g1).is_some());

        // 2. `fun_identities` retains `g0`, so `=:=` and `phash2` succeed on restored closures.
        assert!(restored.fun_identities.get(g0).is_some());
        let mut owner = dreamvm_core_heap::region::RegionOwner::with_capacity(64, 16);
        let (f_g0, f_wire) = owner
            .with_heap_mut(|h| {
                let f0 = h.alloc_closure(CLOSURE_FLAG_HAS_MOD_ID, u64::from(g0), &[]);
                let uniq_bin = dreamvm_core_heap::binary::alloc_binary_raw(h, &md5_a);
                let meta0 = RawWord::small(1i64 << 32);
                let meta1 = RawWord::small(111);
                let fw = h.alloc_closure(
                    dreamvm_core_word::CLOSURE_FLAG_WIRE_FUN,
                    u64::from(mod_name),
                    &[meta0, meta1, uniq_bin, RawWord::pid(0, 1)],
                );
                (f0, fw)
            })
            .unwrap()
            .0;
        owner
            .with_turn_read(f_g0, |read, _| {
                assert!(dreamvm_core_heap::compare::beam_eq_exact(
                    *read,
                    Some(&atoms_restored),
                    f_g0,
                    f_wire
                ));
                let h1 =
                    dreamvm_core_heap::portable_hash::phash2_turn_read(read, &atoms_restored, f_g0)
                        .expect("phash2 on restored g0 closure must succeed");
                let h2 = dreamvm_core_heap::portable_hash::phash2_turn_read(
                    read,
                    &atoms_restored,
                    f_wire,
                )
                .expect("phash2 on wire closure must succeed");
                assert_eq!(h1, h2);
            })
            .unwrap();
    }

    #[test]
    fn boot_snapshot_backfills_purged_fun_entry_id_when_fun_identities_input_empty() {
        let atoms = Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
        let mod_name = atoms.intern("fun_snap_backfill_mod");
        let fun_name = atoms.intern("f");
        let md5_a = [0x33u8; 16];
        let md5_b = [0x44u8; 16];

        let mut cs = CodeServer::new();
        atoms.attach_fun_table(Arc::clone(&cs.fun_identities));

        let make_mod = |md5: [u8; 16], old_uniq: u32| {
            let mut m = CodeModule::new(mod_name, &[Insn::ret(0)], [], &[], 0);
            m.md5 = md5;
            let mut lambdas = Vec::new_in(OriginAlloc::new());
            lambdas.push(LambdaDesc {
                fun_atom: fun_name,
                arity: 2,
                entry_pc: 0,
                index: 0,
                old_index: 0,
                num_free: 0,
                old_uniq,
            });
            m.lambdas = lambdas.into_boxed_slice();
            m
        };

        // Load g0 (md5_a) -> reload g1 (md5_b) -> purge g0 -> reload g2 (md5_a) so g2.fun_entry_id == g0.
        cs.register_module(make_mod(md5_a, 333));
        let g0 = cs.active_id_of(mod_name).unwrap();
        cs.register_module(make_mod(md5_b, 444));
        assert!(!cs.purge(mod_name, |_| 0));
        assert!(cs.get_by_id(g0).is_none());
        cs.register_module(make_mod(md5_a, 333));
        let g2 = cs.active_id_of(mod_name).unwrap();
        assert_ne!(g2, g0);
        assert_eq!(cs.get_by_id(g2).unwrap().fun_entry_id, g0);

        let snapshot = cs.export_boot_snapshot();
        let restored = CodeServer::from_boot_snapshot(
            snapshot_codec::CodeServerRestoreInput {
                epoch: snapshot.epoch,
                modules_by_id: &snapshot.modules_by_id,
                module_atoms_by_id: &snapshot.module_atoms_by_id,
                slots: &snapshot.slots,
                active_export_stubs: &snapshot.active_export_stubs,
                fun_entries: &snapshot.fun_entries,
                fun_identities: &[],
                retired_lambdas: &[],
                literal_source: dreamvm_core_heap::literal_pool::LiteralWordsSource::Owned(
                    snapshot.literal_words,
                ),
                literal_blocks: vec![],
                persistent_terms: &snapshot.persistent_terms,
                app_env: snapshot.app_env,
                started_apps: &snapshot.started_apps,
                autoload_paths: &snapshot.autoload_paths,
                autoload_handed_off: snapshot.autoload_handed_off,
                autoload_kept: snapshot.autoload_kept,
                code_server_started: snapshot.code_server_started,
                boot_started: snapshot.boot_started,
                export_redirect: snapshot.export_redirect,
                boot_init: snapshot.boot_init,
                literal_area_collector: snapshot.literal_area_collector,
                system_logger: snapshot.system_logger,
                init_args: snapshot.init_args,
                plain_args: snapshot.plain_args,
                isolate_fresh_ics: false,
            },
            dreamvm_core_heap::cold_resources::SharedColdResourceTable::new(),
            |_| None,
        );

        let fi_g0 = restored
            .fun_identities
            .get(g0)
            .expect("m.fun_entry_id (g0) must be backfilled when input.fun_identities is empty");
        assert_eq!(fi_g0.module_atom, mod_name);
        assert_eq!(fi_g0.uniq, md5_a);
        assert_eq!(fi_g0.lambdas.len(), 1);
        assert_eq!(fi_g0.lambdas[0].arity, 2);

        let (resolved_gen, _) = restored
            .fun_generation(g0)
            .expect("fun_entries must retain purged g0 -> reloaded g2");
        assert_eq!(resolved_gen, g2);
    }
}
