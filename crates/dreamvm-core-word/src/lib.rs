#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! **Internal DREAM runtime crate for BEAM term representation.**<br>
//! For the public Rust SDK, use [`dreamvm`](https://docs.rs/dreamvm) (`dreamvm = "0.1"`).
//!
//! A [`RawWord`] holds an immediate value, such as a small integer, or
//! identifies a heap object by its [`SpaceId`] and word offset. A
//! [`HeaderWord`] describes a boxed object's layout. A [`BrandWord`] ties
//! a word to the execution turn in which the runtime can use it.
//!
//! [`AtomTable`] interns Erlang atom names, and [`NodeIdentityTable`] maps
//! remote node names and creation numbers to compact identifiers.

use core::cmp::Ordering;
use core::marker::PhantomData;
use std::collections::HashMap;
use std::sync::RwLock;

pub mod float_fmt;
pub mod frozen_atoms;
pub mod fun_identity;
pub mod local_ref;

pub use float_fmt::{format_float, format_float_scientific};
pub use frozen_atoms::{
    FROZEN_ATOM_FLAG_ORDERED_SEALED, FROZEN_ATOMS_MAGIC, FrozenAtomBase, FrozenAtomError,
    FrozenAtomScanError, hash_atom_bytes, scan_beam_iff_atoms,
};
pub use fun_identity::{
    FunIdentity, FunIdentityTable, FunLambda, FunUniq, LocalFunEntry, local_fun_entry,
};
pub use local_ref::{
    MAX_REFERENCE, REF_ID_LIMIT, advance_ref_id_past, alloc_ref_id, current_ref_id_watermark,
    decode_local_ref_parts, decode_vm_local_ref_id, local_ref_from_numbers, local_ref_numbers,
};

// ============================================================================
// Primary 3-Bit Tag & 2-Bit SpaceId
// ============================================================================

pub const TAG_MASK: u64 = 0b111;
pub const TAG_SMALL: u64 = 0b000;
pub const TAG_IMM: u64 = 0b001;
pub const TAG_CONS: u64 = 0b010;
pub const TAG_TUPLE: u64 = 0b011;
pub const TAG_BOXED: u64 = 0b100;
pub const TAG_HEADER: u64 = 0b101;
pub const TAG_FORWARD: u64 = 0b110;
pub const TAG_OVERFLOW: u64 = 0b111;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrimaryTag {
    Small = 0b000,
    Imm = 0b001,
    Cons = 0b010,
    Tuple = 0b011,
    Boxed = 0b100,
    Header = 0b101,
    Forward = 0b110,
    Overflow = 0b111,
}

pub const SPACE_MASK: usize = 0b11;
pub const SPACE_YOUNG: usize = 0b00;
pub const SPACE_OLD: usize = 0b01;
pub const SPACE_LITERAL: usize = 0b10;
pub const SPACE_DETACHED: usize = 0b11;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpaceId {
    Young = 0b00,
    Old = 0b01,
    Literal = 0b10,
    Detached = 0b11,
}

impl SpaceId {
    #[inline(always)]
    pub const fn from_bits(bits: usize) -> Self {
        match bits & SPACE_MASK {
            0 => Self::Young,
            1 => Self::Old,
            2 => Self::Literal,
            _ => Self::Detached,
        }
    }
}

// ============================================================================
// Immediate Subtags (`bits 0..8`, with `bits 0..3 == TAG_IMM = 0b001`)
// ============================================================================

pub const IMM_BYTE_MASK: u64 = 0xFF;
pub const IMM_NIL_TAG: u64 = 0x01;
pub const IMM_EMPTY_TUPLE_TAG: u64 = 0x21;
pub const IMM_NON_VALUE_TAG: u64 = 0x41;
pub const IMM_CATCH_VAL_TAG: u64 = 0x61;

pub const IMM_ATOM_TAG: u64 = 0x09;
pub const IMM_PID_TAG: u64 = 0x11;
pub const IMM_PORT_TAG: u64 = 0x19;

pub const NIL_RAW: u64 = IMM_NIL_TAG;
pub const EMPTY_TUPLE_RAW: u64 = IMM_EMPTY_TUPLE_TAG;
pub const NON_VALUE_RAW: u64 = IMM_NON_VALUE_TAG;
pub const CATCH_VAL_RAW: u64 = IMM_CATCH_VAL_TAG;

/// DREAM's native 61-bit signed small-integer range (`TAG_SMALL = 0b000`, 3-bit tag).
/// Every integer outside `[-2^60, 2^60 - 1]` is boxed as an inline `HDR_BIG_INT`.
pub const SMALL_MIN: i64 = -(1_i64 << 60);
pub const SMALL_MAX: i64 = (1_i64 << 60) - 1;

/// Compact VM-internal bootstrap atoms pre-seeded in every `AtomTable` (`1..=48`).
pub const BOOTSTRAP_ATOMS: [&str; 48] = [
    "ok",
    "error",
    "true",
    "false",
    "DOWN",
    "process",
    "normal",
    "timeout",
    "throw",
    "exit",
    "EXIT",
    "badarg",
    "badarith",
    "badmatch",
    "function_clause",
    "case_clause",
    "if_clause",
    "try_clause",
    "undef",
    "badfun",
    "badarity",
    "infinity",
    "badmap",
    "badkey",
    "erlang",
    "badrecord",
    "undefined",
    "port",
    "init",
    "monitor",
    "busy_port",
    "trace",
    "open",
    "closed",
    "close",
    "command",
    "connect",
    "connected",
    "data",
    "tcp",
    "send",
    "receive",
    "in",
    "out",
    "getting_linked",
    "getting_unlinked",
    "einval",
    "control",
];

/// The id of one of DREAM's bootstrap atoms. Any other name fails constant
/// evaluation; a dynamic call panics.
pub const fn static_atom(name: &str) -> u32 {
    let mut i = 0;
    while i < BOOTSTRAP_ATOMS.len() {
        if str_eq(BOOTSTRAP_ATOMS[i], name) {
            return i as u32 + 1;
        }
        i += 1;
    }
    panic!("not one of DREAM's bootstrap atoms");
}

const fn str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

pub const ATOM_OK: u32 = static_atom("ok");
pub const ATOM_ERROR: u32 = static_atom("error");
pub const ATOM_TRUE: u32 = static_atom("true");
pub const ATOM_FALSE: u32 = static_atom("false");
pub const ATOM_DOWN: u32 = static_atom("DOWN");
pub const ATOM_PROCESS: u32 = static_atom("process");
pub const ATOM_NORMAL: u32 = static_atom("normal");
pub const ATOM_TIMEOUT: u32 = static_atom("timeout");
pub const ATOM_THROW: u32 = static_atom("throw");
pub const ATOM_EXIT: u32 = static_atom("exit");
pub const ATOM_EXIT_UPPER: u32 = static_atom("EXIT");
pub const ATOM_BADARG: u32 = static_atom("badarg");
pub const ATOM_BADARITH: u32 = static_atom("badarith");
pub const ATOM_BADMATCH: u32 = static_atom("badmatch");
pub const ATOM_FUNCTION_CLAUSE: u32 = static_atom("function_clause");
pub const ATOM_CASE_CLAUSE: u32 = static_atom("case_clause");
pub const ATOM_IF_CLAUSE: u32 = static_atom("if_clause");
pub const ATOM_TRY_CLAUSE: u32 = static_atom("try_clause");
pub const ATOM_UNDEF: u32 = static_atom("undef");
pub const ATOM_BADFUN: u32 = static_atom("badfun");
pub const ATOM_BADARITY: u32 = static_atom("badarity");
pub const ATOM_INFINITY: u32 = static_atom("infinity");
pub const ATOM_BADMAP: u32 = static_atom("badmap");
pub const ATOM_BADKEY: u32 = static_atom("badkey");
pub const ATOM_ERLANG: u32 = static_atom("erlang");
pub const ATOM_BADRECORD: u32 = static_atom("badrecord");
pub const ATOM_UNDEFINED: u32 = static_atom("undefined");
pub const ATOM_PORT: u32 = static_atom("port");
pub const ATOM_INIT: u32 = static_atom("init");

pub const CLOSURE_FLAG_EXT_FUN: u8 = 1 << 0;
/// Set in `HDR_CLOSURE` `flags` when `packed as u32` stores an exact `CodeServer` `mod_id`
/// (allowing closures created in `pending` or `old` to resolve their exact generation, and
/// raising `{badfun, Fun}` once `old` is purged).
pub const CLOSURE_FLAG_HAS_MOD_ID: u8 = 1 << 1;
pub const CLOSURE_FLAG_WIRE_FUN: u8 = 1 << 2;
/// Set in `HDR_CLOSURE` `flags` for first-class Captured Rust Funs (`ColdKind::NativeCallable`).
pub const CLOSURE_FLAG_NATIVE_FUN: u8 = 1 << 3;
/// Canonical synthetic module atom name reported by `erlang:fun_info/1,2` for native closures.
pub const NATIVE_FUN_MODULE_NAME: &str = "dreamvm_native_fun";
/// 16-byte `NEW_FUN_EXT` wire magic identifying a `CLOSURE_FLAG_NATIVE_FUN` handle wrapper.
pub const NATIVE_FUN_WIRE_MAGIC: [u8; 16] = *b"DREAMVM_NAT_FUN1";
pub const BIG_INT_FLAG_NEGATIVE: u8 = 1 << 0;
pub const NATIVE_REC_FLAG_EXPORTED: u8 = 1 << 0;

// ============================================================================
// Canonical `HeaderWord` Subtags (`bits 0..7`, `ERR_SENTINEL_TAG = 0x7D`)
// ============================================================================

pub const HDR_SUBTAG_MASK: u64 = 0x7F;
pub const HDR_TUPLE: u64 = TAG_HEADER; // (0x0 << 3) | TAG_HEADER = 0x05
pub const HDR_FLATMAP: u64 = (0x2 << 3) | TAG_HEADER; // 0x15
pub const HDR_HAMT_NODE: u64 = (0x3 << 3) | TAG_HEADER; // 0x1D
/// `HDR_HAMT_NODE` bit 7: a collision node (leaf count in bits `9..32`).
pub const HAMT_COLLISION_BIT: u64 = 1 << 7;
/// `HDR_HAMT_NODE` bit 8: the root (head) node, whose word 1 is the map size.
pub const HAMT_HEAD_BIT: u64 = 1 << 8;
pub const HDR_BIG_INT: u64 = (0x4 << 3) | TAG_HEADER; // 0x25
pub const HDR_FLOAT: u64 = (0x5 << 3) | TAG_HEADER; // 0x2D
pub const HDR_HEAP_BIN: u64 = (0x6 << 3) | TAG_HEADER; // 0x35
pub const HDR_SUB_BIN: u64 = (0x7 << 3) | TAG_HEADER; // 0x3D
pub const HDR_REFC_BIN: u64 = (0x8 << 3) | TAG_HEADER; // 0x45
pub const HDR_MATCH_CTX: u64 = (0x9 << 3) | TAG_HEADER; // 0x4D
pub const HDR_CLOSURE: u64 = (0xA << 3) | TAG_HEADER; // 0x55
pub const HDR_COLD_HANDLE: u64 = (0xB << 3) | TAG_HEADER; // 0x5D
pub const HDR_NATIVE_REC: u64 = (0xC << 3) | TAG_HEADER; // 0x65
pub const HDR_LOCAL_REF: u64 = (0xD << 3) | TAG_HEADER; // 0x6D
pub const HDR_EXTERNAL_ID: u64 = (0xE << 3) | TAG_HEADER; // 0x75

/// Register-only `BifRet<'call>` error sentinel (`0x7D`, `bit 7 = 0`).
/// Never stored in heap slots; tested via a single `cmp al, 0x7d`.
pub const ERR_SENTINEL_TAG: u64 = (0xF << 3) | TAG_HEADER; // 0x7D

// FlatMap header flags (`bits 7..15` of `HeaderWord`), describing the map's keys
// tuple. A flatmap's keys are an ordinary `HDR_TUPLE`, so the flags live here.
pub const FLATMAP_FLAG_ALL_ATOMS: u8 = 1 << 0;
pub const FLATMAP_FLAG_SORTED_CANON: u8 = 1 << 1;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HeaderSubtag {
    Tuple = 0x0,
    FlatMap = 0x2,
    HamtNode = 0x3,
    BigInt = 0x4,
    Float = 0x5,
    HeapBin = 0x6,
    SubBin = 0x7,
    RefcBin = 0x8,
    MatchCtx = 0x9,
    Closure = 0xA,
    ColdHandle = 0xB,
    NativeRecord = 0xC,
    LocalRef = 0xD,
    ExternalId = 0xE,
    ErrSentinel = 0xF,
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HeaderWord(pub u64);

impl HeaderWord {
    /// Packs `subtag`, `flags` and `payload` into one header word. Bits of
    /// `payload` above 49 are truncated by the shift; runtime callers keep
    /// payloads within their object layouts.
    #[inline(always)]
    pub const fn new(subtag: HeaderSubtag, flags: u8, payload: u64) -> Self {
        Self((payload << 15) | ((flags as u64) << 7) | ((subtag as u64) << 3) | TAG_HEADER)
    }

    #[inline(always)]
    pub const fn subtag_raw(self) -> u64 {
        self.0 & HDR_SUBTAG_MASK
    }

    #[inline(always)]
    pub const fn flags(self) -> u8 {
        ((self.0 >> 7) & 0xFF) as u8
    }

    #[inline(always)]
    pub const fn payload(self) -> usize {
        self.payload_bits() as usize
    }

    #[inline(always)]
    const fn payload_bits(self) -> u64 {
        self.0 >> 15
    }
}

// ============================================================================
// 64-Bit `RawWord` & `'turn`-Branded `BrandWord`
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct RawWord(pub u64);

impl RawWord {
    pub const NIL: Self = Self(NIL_RAW);
    pub const EMPTY_TUPLE: Self = Self(EMPTY_TUPLE_RAW);
    pub const NON_VALUE: Self = Self(NON_VALUE_RAW);
    pub const CATCH_VAL: Self = Self(CATCH_VAL_RAW);

    /// Packs `val` as a `TAG_SMALL` immediate, discarding bits above the 61
    /// stored ones. Use [`Self::try_from_i64`] when the value may leave
    /// `[SMALL_MIN, SMALL_MAX]`.
    #[inline(always)]
    pub const fn small(val: i64) -> Self {
        Self(((val as u64) << 3) | TAG_SMALL)
    }

    #[inline(always)]
    pub const fn try_from_i64(val: i64) -> Option<Self> {
        if val >= SMALL_MIN && val <= SMALL_MAX {
            Some(Self::small(val))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_small(self) -> Option<i64> {
        if (self.0 & TAG_MASK) == TAG_SMALL {
            Some((self.0 as i64) >> 3)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn atom(index: u32) -> Self {
        Self(((index as u64) << 8) | IMM_ATOM_TAG)
    }

    #[inline(always)]
    pub const fn as_atom(self) -> Option<u32> {
        if (self.0 & IMM_BYTE_MASK) == IMM_ATOM_TAG {
            Some((self.0 >> 8) as u32)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn is_atom(self) -> bool {
        (self.0 & IMM_BYTE_MASK) == IMM_ATOM_TAG
    }

    /// A local pid on the home scheduler, masking `generation` to its 14 stored bits.
    #[inline(always)]
    pub const fn pid(local_id: u32, generation: u16) -> Self {
        Self::local_pid(0, generation & 0x3FFF, local_id)
    }

    /// Packs a local pid, masking `sched_home` to 10 bits and `generation` to 14
    /// bits. `local_id` fills the 32 bits above the immediate tag exactly.
    #[inline(always)]
    pub const fn local_pid(sched_home: u16, generation: u16, local_id: u32) -> Self {
        Self(
            (((sched_home as u64) & 0x3FF) << 54)
                | (((generation as u64) & 0x3FFF) << 40)
                | ((local_id as u64) << 8)
                | IMM_PID_TAG,
        )
    }

    #[inline(always)]
    pub const fn as_pid(self) -> Option<(u16, u16, u32)> {
        if (self.0 & IMM_BYTE_MASK) == IMM_PID_TAG {
            let local_id = ((self.0 >> 8) & 0xFFFF_FFFF) as u32;
            let generation = ((self.0 >> 40) & 0x3FFF) as u16;
            let sched_home = ((self.0 >> 54) & 0x3FF) as u16;
            Some((sched_home, generation, local_id))
        } else {
            None
        }
    }

    /// The `(Number, Serial)` a local pid has on the wire (`NEW_PID_EXT`) and in
    /// `pid_to_list/1`: its slot, and its scheduler home above its generation.
    #[inline]
    pub const fn local_pid_numbers(self) -> Option<(u32, u32)> {
        match self.as_pid() {
            Some((sched_home, generation, slot)) => Some((
                slot,
                ((sched_home as u32 & 0x3FF) << 14) | (generation as u32 & 0x3FFF),
            )),
            None => None,
        }
    }

    /// The local pid with these wire numbers, if a pid word can hold them: the
    /// serial must fit a scheduler home and a generation (24 bits).
    #[inline]
    pub const fn local_pid_from_numbers(number: u32, serial: u32) -> Option<Self> {
        if serial >> 24 != 0 {
            return None;
        }
        Some(Self::local_pid(
            ((serial >> 14) & 0x3FF) as u16,
            (serial & 0x3FFF) as u16,
            number,
        ))
    }

    /// Packs a local port, masking `generation` to its 14 stored bits.
    #[inline(always)]
    pub const fn port(local_id: u32, generation: u16) -> Self {
        Self((((generation as u64) & 0x3FFF) << 40) | ((local_id as u64) << 8) | IMM_PORT_TAG)
    }

    /// The local port numbered `number`, as `#Port<0.N>` and the wire name it:
    /// the generation above the low 32 bits, the slot below. `None` above the
    /// 46 bits a port word holds.
    #[inline(always)]
    pub const fn port_from_number(number: u64) -> Option<Self> {
        if number >> 46 != 0 {
            return None;
        }
        Some(Self::port(number as u32, (number >> 32) as u16))
    }

    /// The number of a local port word, which `port_to_list/1`, term order and
    /// the external format all use (see [`Self::port_from_number`]).
    #[inline(always)]
    pub const fn as_port_number(self) -> Option<u64> {
        match self.as_port() {
            Some((local_id, generation)) => {
                Some((((generation & 0x3FFF) as u64) << 32) | local_id as u64)
            }
            None => None,
        }
    }

    #[inline(always)]
    pub const fn as_port(self) -> Option<(u32, u16)> {
        if (self.0 & IMM_BYTE_MASK) == IMM_PORT_TAG {
            let local_id = ((self.0 >> 8) & 0xFFFF_FFFF) as u32;
            let generation = ((self.0 >> 40) & 0x3FFF) as u16;
            Some((local_id, generation))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn nil() -> Self {
        Self(NIL_RAW)
    }

    #[inline(always)]
    pub const fn is_nil(self) -> bool {
        self.0 == NIL_RAW
    }

    #[inline(always)]
    pub const fn is_non_value(self) -> bool {
        self.0 == NON_VALUE_RAW
    }

    #[inline(always)]
    pub const fn tag(self) -> u64 {
        self.0 & TAG_MASK
    }

    #[inline(always)]
    pub const fn primary_tag(self) -> PrimaryTag {
        match self.0 & TAG_MASK {
            0 => PrimaryTag::Small,
            1 => PrimaryTag::Imm,
            2 => PrimaryTag::Cons,
            3 => PrimaryTag::Tuple,
            4 => PrimaryTag::Boxed,
            5 => PrimaryTag::Header,
            6 => PrimaryTag::Forward,
            _ => PrimaryTag::Overflow,
        }
    }

    #[inline(always)]
    pub const fn is_direct_ptr(self) -> bool {
        matches!(self.0 & TAG_MASK, TAG_CONS | TAG_TUPLE | TAG_BOXED)
    }

    /// Packs a direct pointer, masking `tag` and `space` and truncating
    /// `word_idx` above the 59 stored bits.
    #[inline(always)]
    pub const fn direct(tag: u64, space: usize, word_idx: usize) -> Self {
        Self(((word_idx as u64) << 5) | (((space & SPACE_MASK) as u64) << 3) | (tag & TAG_MASK))
    }

    #[inline(always)]
    pub const fn ptr_space(self) -> usize {
        ((self.0 >> 3) as usize) & SPACE_MASK
    }

    #[inline(always)]
    pub const fn ptr_space_id(self) -> SpaceId {
        SpaceId::from_bits(self.ptr_space())
    }

    #[inline(always)]
    pub const fn ptr_index(self) -> usize {
        (self.0 >> 5) as usize
    }

    /// 1-word GC forwarding pointer (`TAG_FORWARD = 0b110`), checkable in 1 insn `(w & 7) == 6`.
    /// Truncates `dst_word_idx` above the 59 stored bits.
    #[inline(always)]
    pub const fn forward(dst_space: usize, dst_word_idx: usize) -> Self {
        Self(((dst_word_idx as u64) << 5) | (((dst_space & SPACE_MASK) as u64) << 3) | TAG_FORWARD)
    }

    #[inline(always)]
    pub const fn as_forward(self) -> Option<(usize, usize)> {
        if (self.0 & TAG_MASK) == TAG_FORWARD {
            let space = ((self.0 >> 3) as usize) & SPACE_MASK;
            let idx = (self.0 >> 5) as usize;
            Some((space, idx))
        } else {
            None
        }
    }

    /// Mid-turn spill reference to a saved pointer word, masking `orig_ptr_tag`
    /// and truncating `overflow_word_idx` above the 58 stored bits.
    #[inline(always)]
    pub const fn overflow_ref(orig_ptr_tag: u64, overflow_word_idx: usize) -> Self {
        Self(((overflow_word_idx as u64) << 6) | ((orig_ptr_tag & TAG_MASK) << 3) | TAG_OVERFLOW)
    }

    #[inline(always)]
    pub const fn as_overflow_ref(self) -> Option<(u64, usize)> {
        if (self.0 & TAG_MASK) == TAG_OVERFLOW {
            let orig_tag = (self.0 >> 3) & TAG_MASK;
            let idx = (self.0 >> 6) as usize;
            Some((orig_tag, idx))
        } else {
            None
        }
    }

    // --- Canonical HeaderWord constructors ---

    #[inline(always)]
    pub const fn tuple_header(arity: usize) -> Self {
        Self(HeaderWord::new(HeaderSubtag::Tuple, 0, arity as u64).0)
    }

    #[inline(always)]
    pub const fn flatmap_header(arity: usize, flags: u8) -> Self {
        Self(HeaderWord::new(HeaderSubtag::FlatMap, flags, arity as u64).0)
    }

    #[inline(always)]
    pub const fn heap_bin_header(byte_len: usize) -> Self {
        Self(HeaderWord::new(HeaderSubtag::HeapBin, 0, byte_len as u64).0)
    }

    #[inline(always)]
    pub const fn refc_bin_header(byte_len: usize) -> Self {
        Self(HeaderWord::new(HeaderSubtag::RefcBin, 0, byte_len as u64).0)
    }

    #[inline(always)]
    pub const fn sub_bin_header(bit_len_rem: u8, bit_off_rem: u8) -> Self {
        let flags = ((bit_off_rem & 7) << 3) | (bit_len_rem & 7);
        Self(HeaderWord::new(HeaderSubtag::SubBin, flags, 0).0)
    }

    #[inline(always)]
    pub const fn sub_bin_rem_bits(hdr: u64) -> (u8, u8) {
        let flags = ((hdr >> 7) & 0xFF) as u8;
        (flags & 7, (flags >> 3) & 7)
    }

    #[inline(always)]
    pub const fn float_header() -> Self {
        Self(HeaderWord::new(HeaderSubtag::Float, 0, 0).0)
    }

    #[inline(always)]
    pub const fn match_ctx_header() -> Self {
        Self(HeaderWord::new(HeaderSubtag::MatchCtx, 0, 0).0)
    }

    #[inline(always)]
    pub const fn closure_header(env_len: usize, flags: u8) -> Self {
        Self(HeaderWord::new(HeaderSubtag::Closure, flags, env_len as u64).0)
    }

    #[inline(always)]
    pub const fn local_ref_header() -> Self {
        Self(HeaderWord::new(HeaderSubtag::LocalRef, 0, 0).0)
    }

    #[inline(always)]
    pub const fn native_rec_header(field_count: usize, is_exported: bool) -> Self {
        let flags = if is_exported {
            NATIVE_REC_FLAG_EXPORTED
        } else {
            0
        };
        Self(HeaderWord::new(HeaderSubtag::NativeRecord, flags, field_count as u64).0)
    }

    #[inline(always)]
    pub const fn native_rec_is_exported(hdr: u64) -> bool {
        ((hdr >> 7) & (NATIVE_REC_FLAG_EXPORTED as u64)) != 0
    }

    #[inline(always)]
    pub const fn big_int_header(is_negative: bool, limb_count: usize) -> Self {
        let flags = if is_negative {
            BIG_INT_FLAG_NEGATIVE
        } else {
            0
        };
        Self(HeaderWord::new(HeaderSubtag::BigInt, flags, limb_count as u64).0)
    }

    #[inline(always)]
    pub const fn big_int_is_negative(hdr: u64) -> bool {
        ((hdr >> 7) & (BIG_INT_FLAG_NEGATIVE as u64)) != 0
    }

    /// Header of a large map's root (head) node: 32-bit child bitmap (`5` bits/level).
    /// Children start after one size word (the map's entry count as a small integer), so
    /// the node occupies `2 + n` words.
    #[inline(always)]
    pub const fn hamt_head_header(bitmap: u32) -> Self {
        Self(((bitmap as u64) << 32) | HAMT_HEAD_BIT | HDR_HAMT_NODE)
    }

    /// Header of an inner large-map node (32-bit child bitmap, `1 + n` words).
    #[inline(always)]
    pub const fn hamt_inner_header(bitmap: u32) -> Self {
        Self(((bitmap as u64) << 32) | HDR_HAMT_NODE)
    }

    /// Header of a collision node: `len` `[K|V]` leaves whose 64-bit hashes are equal
    /// (`1 + len` words).
    #[inline(always)]
    pub const fn hamt_collision_header(len: usize) -> Self {
        Self((((len as u64) & 0x7F_FFFF) << 9) | HAMT_COLLISION_BIT | HDR_HAMT_NODE)
    }

    #[inline(always)]
    pub const fn is_hamt_collision(hdr: u64) -> bool {
        (hdr & HDR_SUBTAG_MASK) == HDR_HAMT_NODE && (hdr & HAMT_COLLISION_BIT) != 0
    }

    #[inline(always)]
    pub const fn is_hamt_head(hdr: u64) -> bool {
        (hdr & HDR_SUBTAG_MASK) == HDR_HAMT_NODE && (hdr & HAMT_HEAD_BIT) != 0
    }

    /// The 32-bit slot bitmap of a head or inner node (`0` for a collision node).
    #[inline(always)]
    pub const fn hamt_bitmap(hdr: u64) -> u32 {
        (hdr >> 32) as u32
    }

    /// Number of child words: occupied slots, or a collision node's leaves.
    #[inline(always)]
    pub const fn hamt_child_len(hdr: u64) -> usize {
        if (hdr & HAMT_COLLISION_BIT) != 0 {
            ((hdr >> 9) & 0x7F_FFFF) as usize
        } else {
            ((hdr >> 32) as u32).count_ones() as usize
        }
    }

    /// Word index of the first child: after the header, and after the size word of a head.
    #[inline(always)]
    pub const fn hamt_children_offset(hdr: u64) -> usize {
        if (hdr & HAMT_HEAD_BIT) != 0 { 2 } else { 1 }
    }

    /// Words the node occupies, header included.
    #[inline(always)]
    pub const fn hamt_node_words(hdr: u64) -> usize {
        Self::hamt_children_offset(hdr) + Self::hamt_child_len(hdr)
    }

    #[inline(always)]
    pub const fn header_payload(hdr: u64) -> usize {
        (hdr >> 15) as usize
    }

    /// Fast deterministic 32-bit `phash2`-style avalanche mix for immediate/small keys.
    #[inline(always)]
    pub const fn phash2_mix32(self) -> u32 {
        let mut z = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) as u32
    }

    /// Canonical immediate/small key ordering (`Small < Atom < Port < Pid < EmptyTuple < Nil`).
    /// For two atoms, `(idx << 8) | 0x09` is strictly monotonic in `idx` (`a.0.cmp(&b.0)`).
    #[inline(always)]
    pub fn immediate_key_cmp(self, other: Self) -> Ordering {
        if self.0 == other.0 {
            return Ordering::Equal;
        }
        match (self.as_small(), other.as_small()) {
            (Some(a), Some(b)) => return a.cmp(&b),
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            (None, None) => {}
        }
        let rank = |w: u64| -> u8 {
            match w & IMM_BYTE_MASK {
                IMM_ATOM_TAG => 1,
                IMM_PORT_TAG => 2,
                IMM_PID_TAG => 3,
                IMM_EMPTY_TUPLE_TAG => 4,
                IMM_NIL_TAG => 5,
                _ => 6,
            }
        };
        rank(self.0)
            .cmp(&rank(other.0))
            .then_with(|| self.0.cmp(&other.0))
    }
}

/// Lifetime-branded word for an open `'turn` scope (`TurnRead<'_, 'turn>`).
///
/// The brand is a cooperating scope marker, not an unforgeable proof:
/// [`Self::from_raw_unchecked_brand`] brands any word for any lifetime the
/// caller names, and [`Self::raw`] recovers the unbranded word. `'turn` APIs
/// rely on callers respecting the scope they opened.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct BrandWord<'turn> {
    raw: RawWord,
    _brand: PhantomData<fn(&'turn ()) -> &'turn ()>,
}

impl<'turn> BrandWord<'turn> {
    #[inline(always)]
    pub const fn from_raw_unchecked_brand(raw: RawWord) -> Self {
        Self {
            raw,
            _brand: PhantomData,
        }
    }

    #[inline(always)]
    pub const fn raw(self) -> RawWord {
        self.raw
    }

    #[inline(always)]
    pub const fn small(val: i64) -> Self {
        Self::from_raw_unchecked_brand(RawWord::small(val))
    }

    #[inline(always)]
    pub const fn atom(index: u32) -> Self {
        Self::from_raw_unchecked_brand(RawWord::atom(index))
    }

    #[inline(always)]
    pub const fn pid(local_id: u32, generation: u16) -> Self {
        Self::from_raw_unchecked_brand(RawWord::pid(local_id, generation))
    }

    #[inline(always)]
    pub const fn nil() -> Self {
        Self::from_raw_unchecked_brand(RawWord::nil())
    }

    #[inline(always)]
    pub const fn as_small(self) -> Option<i64> {
        self.raw.as_small()
    }

    #[inline(always)]
    pub const fn as_atom(self) -> Option<u32> {
        self.raw.as_atom()
    }
}

// ============================================================================
// Rust `1.100.0` First-Class Never Type (`!`) Helpers & Remote Node Interning
// ============================================================================

/// Unwraps an infallible `Result<T, !>` using Rust `1.100.0`'s stabilized `!` coercion.
#[inline(always)]
pub fn unwrap_infallible<T>(res: Result<T, !>) -> T {
    match res {
        Ok(val) => val,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeSlot(pub u32);

/// Append-only VM-global intern table mapping remote `(node_name, creation)` pairs
/// to compact `u32` `NodeSlot`s for `DirectBoxed` `HDR_EXTERNAL_ID` words (`0` `ColdSlot`s).
#[derive(Default)]
pub struct NodeIdentityTable {
    inner: RwLock<NodeTableInner>,
    /// This VM's own node name and creation, which local pids, ports and references
    /// name implicitly. Term order compares it with remote nodes (`CMP_NODES`).
    local: RwLock<Option<(String, u32)>>,
    /// The connection state of each peer's distribution entry, by node atom.
    dist_entries: std::sync::Mutex<HashMap<u32, DistEntry>>,
}

/// One peer's distribution entry, as `erts_internal:new_connection/1` and
/// `abort_pending_connection/2` move it (`erl_node_tables.c`, `dist.c`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DistEntry {
    /// The entry's current connection id.
    pub conn_id: u32,
    /// Whether a connection attempt under `conn_id` is pending.
    pub pending: bool,
}

#[derive(Default)]
struct NodeTableInner {
    entries: Vec<(String, u32)>,
    index: HashMap<(String, u32), u32>,
}

impl NodeIdentityTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Interns `(node_name, creation)`, returning its stable slot.
    ///
    /// The name is stored as given; this table performs no node-name
    /// validation. Term producers hold validated `erly_symbols::NodeName`
    /// values and enter through [`crate::erly_bridge::intern_erly_node`].
    pub fn intern(&self, node_name: &str, creation: u32) -> NodeSlot {
        let key = (node_name.to_owned(), creation);
        if let Some(&slot) = self.inner.read().unwrap().index.get(&key) {
            return NodeSlot(slot);
        }
        let mut guard = self.inner.write().unwrap();
        if let Some(&slot) = guard.index.get(&key) {
            return NodeSlot(slot);
        }
        debug_assert!(
            u32::try_from(guard.entries.len()).is_ok(),
            "node slot space exhausted"
        );
        let slot = guard.entries.len() as u32;
        guard.entries.push(key.clone());
        guard.index.insert(key, slot);
        NodeSlot(slot)
    }

    pub fn resolve(&self, slot: NodeSlot) -> Option<(String, u32)> {
        self.inner
            .read()
            .unwrap()
            .entries
            .get(slot.0 as usize)
            .cloned()
    }

    /// Records the node name and creation this VM runs under.
    pub fn set_local(&self, node_name: &str, creation: u32) {
        *self.local.write().unwrap_or_else(|e| e.into_inner()) =
            Some((node_name.to_owned(), creation));
    }

    /// The node name and creation this VM runs under, once recorded.
    pub fn local(&self) -> Option<(String, u32)> {
        self.local.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Runs `f` on this VM's distribution entries, by node atom.
    ///
    /// `f` holds the entry map's exclusive lock and must not call back into
    /// this table or block on another lock. The guard is recovered after a
    /// panic, so mutations `f` made before panicking remain visible.
    pub fn with_dist_entries<R>(&self, f: impl FnOnce(&mut HashMap<u32, DistEntry>) -> R) -> R {
        f(&mut self.dist_entries.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Atom-table capacity selected by `+t`.
///
/// Validates requests against `[MIN_REQUEST, MAX_REQUEST]` and enforces the exact
/// requested capacity without page rounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtomLimit(u32);

impl AtomLimit {
    /// `MIN_ATOM_TABLE_SIZE`.
    pub const MIN_REQUEST: u64 = 8_192;
    /// `MAX_ATOM_TABLE_SIZE` on 64-bit targets.
    pub const MAX_REQUEST: u64 = (1 << 31) - 1;
    /// `ATOM_LIMIT`.
    pub const DEFAULT: Self = Self(1 << 20);

    /// Returns the limit for a `+t` request, or `None` when outside `[MIN_REQUEST, MAX_REQUEST]`.
    #[must_use]
    pub const fn from_request(requested: u64) -> Option<Self> {
        if requested < Self::MIN_REQUEST || requested > Self::MAX_REQUEST {
            return None;
        }
        Some(Self(requested as u32))
    }

    /// Exact total atom capacity for sandboxed isolates (`N_frozen + max_delta_atoms`),
    /// allowing tight delta caps below `+t`'s CLI `MIN_REQUEST` floor.
    #[must_use]
    pub const fn from_exact_cap(cap: u32) -> Self {
        Self(cap)
    }

    /// `erlang:system_info(atom_limit)`.
    #[must_use]
    pub const fn reported(self) -> u32 {
        self.0
    }

    /// The exact number of atoms the table can hold.
    #[must_use]
    pub const fn capacity(self) -> u64 {
        self.0 as u64
    }
}

impl Default for AtomLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The atom table's memory, from [`AtomTable::memory`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtomMemory {
    /// Index structures plus the space reserved for names.
    pub allocated: usize,
    /// Index structures plus the name bytes in use.
    pub used: usize,
}

/// A new atom did not fit in the atom table.
///
/// OTP's `index_put_entry` (`index.c`) stops the whole emulator with `erts_exit` here.
/// DREAM deliberately keeps the VM running instead: callers report a `system_limit`
/// error to the process that asked for the atom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtomTableFull {
    pub limit: u32,
}

static NEXT_ATOM_TABLE_ID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// Byte-quota gate invoked before admitting a private delta atom into a [`SplitAtomTable`].
/// Returning `false` refuses interning with [`AtomTableFull`] (`BifErr::SystemLimit`).
///
/// Runs outside the atom table's `inner` read/write lock, so callbacks (and any
/// audit hooks they trigger) may safely query `lookup`, `resolve`, `count`, `len`,
/// `memory`, `delta_atoms`, or `try_intern` of existing atoms on the same table,
/// and unwinding does not poison the atom table. Callbacks must not recursively
/// insert a new dynamic atom into the same table while writer admission is in flight.
pub type AtomQuotaChargeFn = std::sync::Arc<dyn Fn(usize) -> bool + Send + Sync>;

/// Optional audit hook invoked outside internal locks when a [`SplitAtomTable`] refuses a new
/// delta atom because the delta is full (`(delta_cap, rejected_name)`).
pub type AtomDeltaExhaustedFn = std::sync::Arc<dyn Fn(u32, &str) + Send + Sync>;

/// Per-isolate delta configuration partitioning atom indices into shared immutable
/// `1..=N_frozen` ([`FrozenAtomBase`]) and private `N_frozen + 1 ..= N_cap` (`IsolateAtomDelta`).
#[derive(Clone)]
pub struct IsolateAtomDeltaPolicy {
    /// Requested maximum number of private delta atoms.
    /// The effective ceiling is available from [`AtomTable::delta_cap`].
    pub max_delta_atoms: u32,
    /// Optional per-isolate byte quota gate charged on each newly admitted delta atom.
    pub charge_bytes: Option<AtomQuotaChargeFn>,
    /// Optional audit callback invoked when delta interning is refused because
    /// the table reached its atom count cap (not when `charge_bytes` refuses).
    pub on_exhausted: Option<AtomDeltaExhaustedFn>,
}

impl core::fmt::Debug for IsolateAtomDeltaPolicy {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("IsolateAtomDeltaPolicy")
            .field("max_delta_atoms", &self.max_delta_atoms)
            .field("has_charge_bytes", &self.charge_bytes.is_some())
            .field("has_on_exhausted", &self.on_exhausted.is_some())
            .finish()
    }
}

/// Partitioned atom table sharing `1..=N_frozen` zero-copy from [`FrozenAtomBase`] while
/// isolating runtime-created atoms in a bounded per-isolate delta (`N_frozen + 1 ..= N_cap`).
pub type SplitAtomTable = AtomTable;

static NEXT_INSERT_GATE_THREAD_ID: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(1);

fn current_insert_gate_thread_id() -> u64 {
    std::thread_local! {
        static THREAD_ID: u64 = NEXT_INSERT_GATE_THREAD_ID
            .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    THREAD_ID.with(|id| *id)
}

struct InsertGateGuard<'a> {
    owner: &'a core::sync::atomic::AtomicU64,
    _guard: std::sync::MutexGuard<'a, ()>,
}

impl Drop for InsertGateGuard<'_> {
    fn drop(&mut self) {
        self.owner.store(0, core::sync::atomic::Ordering::Release);
    }
}

/// Append-only VM-global atom interner seeded in `O(1)` from a shared [`FrozenAtomBase`].
///
/// [`Self::try_intern`] checks the [`AtomLimit`] when admitting a new name from
/// BEAM code or external input. [`Self::intern`] admits VM-defined names past
/// the limit. Dynamic IDs start at `base.len() + 1` in admission order.
pub struct AtomTable {
    table_id: u64,
    base: std::sync::Arc<FrozenAtomBase>,
    dynamic_count: core::sync::atomic::AtomicUsize,
    insert_gate: std::sync::Mutex<()>,
    insert_gate_owner: core::sync::atomic::AtomicU64,
    inner: RwLock<AtomTableInner>,
    limit: AtomLimit,
    isolate_policy: Option<IsolateAtomDeltaPolicy>,
    /// The same VM's node table, so term order can compare the node names of pids,
    /// ports and references wherever it resolves atoms.
    nodes: std::sync::OnceLock<std::sync::Arc<NodeIdentityTable>>,
    funs: std::sync::OnceLock<std::sync::Arc<FunIdentityTable>>,
}

#[derive(Default)]
struct AtomTableInner {
    dynamic_by_id: Vec<String>,
    dynamic_by_str: HashMap<String, u32>,
    materialized_slice: Vec<String>,
}

impl AtomTableInner {
    fn insert(&mut self, base_len: usize, name: &str) -> u32 {
        let id = u32::try_from(base_len + self.dynamic_by_id.len() + 1)
            .expect("atom table capacity fits in u32");
        let owned = name.to_owned();
        self.dynamic_by_id.push(owned.clone());
        self.dynamic_by_str.insert(owned, id);
        id
    }

    /// `(index capacity, reserved name bytes, used name bytes)` across the
    /// dynamic containers, including the private dense name view.
    fn memory_parts(&self) -> (usize, usize, usize) {
        let tables = self.dynamic_by_id.capacity() * core::mem::size_of::<String>()
            + self.dynamic_by_str.capacity() * core::mem::size_of::<(String, u32)>()
            + self.materialized_slice.capacity() * core::mem::size_of::<String>();
        let names = self
            .dynamic_by_id
            .iter()
            .chain(self.dynamic_by_str.keys())
            .chain(self.materialized_slice.iter());
        let (reserved, used) = names.fold((0, 0), |(reserved, used), name| {
            (reserved + name.capacity(), used + name.len())
        });
        (tables, reserved, used)
    }
}

impl Default for AtomTable {
    fn default() -> Self {
        Self::with_bootstrap()
    }
}

impl AtomTable {
    /// Creates a minimal VM atom table pre-seeded in `O(1)` with `BOOTSTRAP_ATOMS` (`1..=48`).
    #[must_use]
    pub fn new() -> Self {
        Self::with_bootstrap()
    }

    #[must_use]
    pub fn with_bootstrap() -> Self {
        Self::with_limit(AtomLimit::DEFAULT)
    }

    #[must_use]
    pub fn with_limit(limit: AtomLimit) -> Self {
        Self::with_frozen_base_and_limit(std::sync::Arc::clone(FrozenAtomBase::bootstrap()), limit)
    }

    /// Creates an atom table sharing `base` (`1..=N_frozen`) in `O(1)` with `0` startup
    /// `HashMap` insertions, interning dynamic runtime atoms strictly at `>= N_frozen + 1`.
    #[must_use]
    pub fn with_frozen_base(base: std::sync::Arc<FrozenAtomBase>) -> Self {
        Self::with_frozen_base_and_limit(base, AtomLimit::DEFAULT)
    }

    /// [`Self::with_frozen_base`] with an explicit `+t` [`AtomLimit`].
    ///
    /// Every frozen ID remains available and the effective limit is clamped up to
    /// at least `base.len()` (bounded by [`AtomLimit::MAX_REQUEST`]) so
    /// `count() <= limit().capacity()` always holds. Callers that want to reject
    /// a smaller configured limit up front should check `base.len()` before calling.
    #[must_use]
    pub fn with_frozen_base_and_limit(
        base: std::sync::Arc<FrozenAtomBase>,
        limit: AtomLimit,
    ) -> Self {
        let min_cap = (base.len() as u64).min(AtomLimit::MAX_REQUEST);
        let effective_limit = if limit.capacity() < min_cap {
            AtomLimit::from_exact_cap(min_cap as u32)
        } else {
            limit
        };
        Self {
            table_id: NEXT_ATOM_TABLE_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
            base,
            dynamic_count: core::sync::atomic::AtomicUsize::new(0),
            insert_gate: std::sync::Mutex::new(()),
            insert_gate_owner: core::sync::atomic::AtomicU64::new(0),
            inner: RwLock::new(AtomTableInner::default()),
            limit: effective_limit,
            isolate_policy: None,
            nodes: std::sync::OnceLock::new(),
            funs: std::sync::OnceLock::new(),
        }
    }

    /// Creates a partitioned [`SplitAtomTable`] for a sandboxed isolate:
    /// - `1..=N_frozen` resolve immutably from `base` with `0` translation across host and isolates.
    /// - `N_frozen + 1 ..= N_frozen + delta_cap()` live privately in this isolate's
    ///   delta table, subject to `policy.charge_bytes`. The total count is capped
    ///   at [`AtomLimit::MAX_REQUEST`].
    #[must_use]
    pub fn with_split_isolate(
        base: std::sync::Arc<FrozenAtomBase>,
        policy: IsolateAtomDeltaPolicy,
    ) -> Self {
        let frozen_u32 = base.len() as u32;
        let cap = frozen_u32
            .saturating_add(policy.max_delta_atoms)
            .min(AtomLimit::MAX_REQUEST as u32);
        Self {
            table_id: NEXT_ATOM_TABLE_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed),
            base,
            dynamic_count: core::sync::atomic::AtomicUsize::new(0),
            insert_gate: std::sync::Mutex::new(()),
            insert_gate_owner: core::sync::atomic::AtomicU64::new(0),
            inner: RwLock::new(AtomTableInner::default()),
            limit: AtomLimit::from_exact_cap(cap),
            isolate_policy: Some(policy),
            nodes: std::sync::OnceLock::new(),
            funs: std::sync::OnceLock::new(),
        }
    }

    /// Number of immutable frozen base atoms (`N_frozen`).
    #[inline(always)]
    #[must_use]
    pub fn frozen_len(&self) -> usize {
        self.base.len()
    }

    /// Whether `id` (`1..=N_frozen`) belongs to the shared immutable [`FrozenAtomBase`].
    #[inline(always)]
    #[must_use]
    pub fn is_frozen_atom(&self, id: u32) -> bool {
        id >= 1 && (id as usize) <= self.base.len()
    }

    /// Number of runtime/delta atoms interned above `N_frozen`.
    #[inline(always)]
    #[must_use]
    pub fn delta_len(&self) -> usize {
        self.dynamic_count
            .load(core::sync::atomic::Ordering::Acquire)
    }

    /// Effective private atom ceiling for a [`SplitAtomTable`] isolate.
    ///
    /// The remaining count is this ceiling minus [`Self::delta_len`], saturating
    /// at zero. Byte quota may refuse admission sooner.
    #[inline(always)]
    #[must_use]
    pub fn delta_cap(&self) -> Option<u32> {
        self.isolate_policy
            .as_ref()
            .map(|_| self.limit.reported() - self.base.len() as u32)
    }

    /// Whether this table enforces a sandboxed [`IsolateAtomDeltaPolicy`].
    #[inline(always)]
    #[must_use]
    pub const fn is_split_isolate(&self) -> bool {
        self.isolate_policy.is_some()
    }

    /// Returns only the private delta atoms `(atom_id, name)` (`atom_id > N_frozen`) in ID order.
    #[must_use]
    pub fn delta_atoms(&self) -> Vec<(u32, String)> {
        if self.delta_len() == 0 {
            return Vec::new();
        }
        let base_len = self.base.len();
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .dynamic_by_id
            .iter()
            .enumerate()
            .map(|(i, s)| ((base_len + 1 + i) as u32, s.clone()))
            .collect()
    }

    /// Memory owned by this table's dynamic delta, including its private dense
    /// name view. Once materialized, that view also holds copies of the shared
    /// frozen names, so private bytes can exceed the dynamic names alone.
    /// Shared [`FrozenAtomBase`] storage is excluded.
    #[must_use]
    pub fn delta_memory(&self) -> AtomMemory {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (tables, reserved, used) = inner.memory_parts();
        AtomMemory {
            allocated: tables + reserved,
            used: tables + used,
        }
    }

    /// Seals all currently interned atoms (`1..=self.count()`) into an immutable [`FrozenAtomBase`]
    /// preserving every existing atom ID bit-for-bit.
    pub fn seal_to_frozen_base(&self) -> Result<std::sync::Arc<FrozenAtomBase>, FrozenAtomError> {
        if self.delta_len() == 0 {
            return Ok(std::sync::Arc::clone(&self.base));
        }
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut all = Vec::with_capacity(self.base.len() + guard.dynamic_by_id.len());
        for (_, s) in self.base.iter() {
            all.push(s.to_owned());
        }
        all.extend(guard.dynamic_by_id.iter().cloned());
        drop(guard);
        FrozenAtomBase::from_ordered_atoms(all).map(std::sync::Arc::new)
    }

    /// Monotonic process-unique identifier (`>= 1`) for this `AtomTable` instance,
    /// preventing address-reuse (`ABA`) collisions in thread-local atom ID caches.
    #[inline(always)]
    #[must_use]
    pub const fn table_id(&self) -> u64 {
        self.table_id
    }

    /// The immutable [`FrozenAtomBase`] (`1..=N_frozen`) seeding this table.
    #[inline(always)]
    #[must_use]
    pub fn frozen_base(&self) -> &std::sync::Arc<FrozenAtomBase> {
        &self.base
    }

    /// Attaches this VM's node table; the first attachment wins.
    pub fn attach_node_table(&self, nodes: std::sync::Arc<NodeIdentityTable>) {
        let _ = self.nodes.set(nodes);
    }

    /// This VM's node table, when one is attached.
    #[must_use]
    pub fn node_table(&self) -> Option<&NodeIdentityTable> {
        self.nodes.get().map(std::sync::Arc::as_ref)
    }

    /// Attaches this VM's fun identity table; the first attachment wins.
    pub fn attach_fun_table(&self, funs: std::sync::Arc<FunIdentityTable>) {
        let _ = self.funs.set(funs);
    }

    /// This VM's fun identity table, when one is attached.
    #[must_use]
    pub fn fun_table(&self) -> Option<&FunIdentityTable> {
        self.funs.get().map(std::sync::Arc::as_ref)
    }

    fn lock_insert_gate(&self, tid: u64) -> InsertGateGuard<'_> {
        let guard = self
            .insert_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.insert_gate_owner
            .store(tid, core::sync::atomic::Ordering::Release);
        InsertGateGuard {
            owner: &self.insert_gate_owner,
            _guard: guard,
        }
    }

    /// Interns a VM-defined name without consulting the [`AtomLimit`].
    #[inline]
    pub fn intern(&self, name: &str) -> u32 {
        if let Some(id) = self.base.lookup(name) {
            return id;
        }
        if self
            .dynamic_count
            .load(core::sync::atomic::Ordering::Acquire)
            != 0
            && let Some(&id) = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .dynamic_by_str
                .get(name)
        {
            return id;
        }
        self.intern_dynamic_slow(name)
    }

    #[cold]
    fn intern_dynamic_slow(&self, name: &str) -> u32 {
        let tid = current_insert_gate_thread_id();
        let _gate = if self
            .insert_gate_owner
            .load(core::sync::atomic::Ordering::Acquire)
            == tid
        {
            None
        } else {
            Some(self.lock_insert_gate(tid))
        };
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(&id) = guard.dynamic_by_str.get(name) {
            return id;
        }
        let id = guard.insert(self.base.len(), name);
        self.dynamic_count.store(
            guard.dynamic_by_id.len(),
            core::sync::atomic::Ordering::Release,
        );
        id
    }

    /// The id of the atom named `name`, if it exists, without creating it.
    #[inline]
    pub fn lookup(&self, name: &str) -> Option<u32> {
        if let Some(id) = self.base.lookup(name) {
            return Some(id);
        }
        if self
            .dynamic_count
            .load(core::sync::atomic::Ordering::Acquire)
            == 0
        {
            return None;
        }
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dynamic_by_str
            .get(name)
            .copied()
    }

    /// Interns a name chosen by BEAM code or external input, failing when a new atom
    /// would exceed the table's capacity.
    #[inline]
    pub fn try_intern(&self, name: &str) -> Result<u32, AtomTableFull> {
        if let Some(id) = self.base.lookup(name) {
            return Ok(id);
        }
        if self
            .dynamic_count
            .load(core::sync::atomic::Ordering::Acquire)
            != 0
            && let Some(&id) = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .dynamic_by_str
                .get(name)
        {
            return Ok(id);
        }
        self.try_insert(name)
    }

    #[cold]
    fn try_insert(&self, name: &str) -> Result<u32, AtomTableFull> {
        let tid = current_insert_gate_thread_id();
        if self
            .insert_gate_owner
            .load(core::sync::atomic::Ordering::Acquire)
            == tid
        {
            return Err(AtomTableFull {
                limit: self.limit.reported(),
            });
        }
        let gate = self.lock_insert_gate(tid);
        let full = {
            let guard = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(&id) = guard.dynamic_by_str.get(name) {
                return Ok(id);
            }
            let cur_total = self.base.len() + guard.dynamic_by_id.len();
            cur_total as u64 >= self.limit.capacity()
        };
        let policy = self.isolate_policy.as_ref();
        if full {
            drop(gate);
            if let Some(on_exhausted) = policy.and_then(|p| p.on_exhausted.as_ref()) {
                on_exhausted(self.limit.reported() - self.base.len() as u32, name);
            }
            return Err(AtomTableFull {
                limit: self.limit.reported(),
            });
        }
        // Charge outside `self.inner` so host quota/audit callbacks may inspect
        // this table (`lookup`, `resolve`, `count`, `memory`) without deadlocking
        // and unwinding cannot poison `self.inner`.
        if let Some(charge) = policy.and_then(|p| p.charge_bytes.as_ref()) {
            let entry_bytes = core::mem::size_of::<String>()
                + core::mem::size_of::<(String, u32)>()
                + name.len().saturating_mul(2);
            if !charge(entry_bytes) {
                return Err(AtomTableFull {
                    limit: self.limit.reported(),
                });
            }
        }
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(&id) = guard.dynamic_by_str.get(name) {
            return Ok(id);
        }
        let id = guard.insert(self.base.len(), name);
        self.dynamic_count.store(
            guard.dynamic_by_id.len(),
            core::sync::atomic::Ordering::Release,
        );
        drop(guard);
        drop(gate);
        Ok(id)
    }

    #[must_use]
    pub fn limit(&self) -> AtomLimit {
        self.limit
    }

    /// `erlang:system_info(atom_count)`.
    #[inline]
    #[must_use]
    pub fn count(&self) -> usize {
        self.base.len()
            + self
                .dynamic_count
                .load(core::sync::atomic::Ordering::Acquire)
    }

    /// Alias for [`Self::count`].
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.count()
    }

    /// Always `false` (`BOOTSTRAP_ATOMS` `1..=48` are always present).
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// Bytes behind `erlang:memory(atom)` and `erlang:memory(atom_used)`.
    ///
    /// The shared [`FrozenAtomBase`] contributes its serialized byte length to
    /// `allocated` and an encoded-size estimate bounded by that length to
    /// `used`. The dynamic delta contributes its index capacity and name
    /// bytes, including the private dense name view. The base's lazily
    /// materialized dense view is shared across tables and is not counted.
    #[must_use]
    pub fn memory(&self) -> AtomMemory {
        let base_alloc = self.base.as_bytes().len();
        let base_used =
            (self.base.len() + 1) * 4 + self.base.len() * 8 + self.base.utf8_byte_len() + 24;
        let inner = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (tables, reserved, used) = inner.memory_parts();
        AtomMemory {
            allocated: base_alloc + tables + reserved,
            used: base_used.min(base_alloc) + tables + used,
        }
    }

    #[inline]
    pub fn resolve(&self, id: u32) -> Option<String> {
        self.with_str(id, str::to_owned)
    }

    /// Alias for [`Self::with_str`].
    #[inline]
    pub fn get_str<R>(&self, id: u32, f: impl FnOnce(&str) -> R) -> Option<R> {
        self.with_str(id, f)
    }

    /// Resolves `id` and passes its borrowed name to `f`.
    /// For a dynamic name, `f` runs under the table's read lock and must avoid
    /// calling back into the same table, including for reads.
    #[inline]
    pub fn with_str<R>(&self, id: u32, f: impl FnOnce(&str) -> R) -> Option<R> {
        if id == 0 {
            return None;
        }
        if let Some(s) = self.base.get_str(id) {
            return Some(f(s));
        }
        let dyn_idx = (id as usize).checked_sub(self.base.len() + 1)?;
        if dyn_idx
            >= self
                .dynamic_count
                .load(core::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.dynamic_by_id.get(dyn_idx).map(|s| f(s.as_str()))
    }

    /// Passes two borrowed names to `f`. If either name is dynamic, the callback
    /// runs under the same read lock and callback restriction as [`Self::with_str`].
    #[inline]
    pub fn with_pair_str<R>(
        &self,
        id1: u32,
        id2: u32,
        f: impl FnOnce(&str, &str) -> R,
    ) -> Option<R> {
        if id1 == 0 || id2 == 0 {
            return None;
        }
        if let (Some(s1), Some(s2)) = (self.base.get_str(id1), self.base.get_str(id2)) {
            return Some(f(s1, s2));
        }
        let base_len = self.base.len();
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let s1 = match self.base.get_str(id1) {
            Some(s) => s,
            None => guard
                .dynamic_by_id
                .get((id1 as usize).checked_sub(base_len + 1)?)?
                .as_str(),
        };
        let s2 = match self.base.get_str(id2) {
            Some(s) => s,
            None => guard
                .dynamic_by_id
                .get((id2 as usize).checked_sub(base_len + 1)?)?
                .as_str(),
        };
        Some(f(s1, s2))
    }

    #[inline]
    pub fn eq_str(&self, id: u32, target: &str) -> bool {
        self.with_str(id, |s| s == target).unwrap_or(false)
    }

    /// Returns a dense snapshot `Vec<String>` indexed by atom ID (`[0] == ""`, `[1..=count()]`).
    #[must_use]
    pub fn snapshot_names(&self) -> Vec<String> {
        let dyn_len = self
            .dynamic_count
            .load(core::sync::atomic::Ordering::Acquire);
        if dyn_len == 0 {
            let mut out = Vec::with_capacity(self.base.len() + 1);
            out.push(String::new());
            for (_, s) in self.base.iter() {
                out.push(s.to_owned());
            }
            return out;
        }
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = Vec::with_capacity(self.base.len() + 1 + guard.dynamic_by_id.len());
        out.push(String::new());
        for (_, s) in self.base.iter() {
            out.push(s.to_owned());
        }
        out.extend(guard.dynamic_by_id.iter().cloned());
        out
    }

    /// Passes a dense atom-name slice indexed by ID to `f` (index zero is empty).
    /// The slice is materialized on demand. A table with dynamic names keeps its
    /// own dense copy and runs `f` under a read lock. The callback must avoid
    /// calling back into the same table in that case.
    #[inline]
    pub fn with_read_slice<R>(&self, f: impl FnOnce(&[String]) -> R) -> R {
        if self
            .dynamic_count
            .load(core::sync::atomic::Ordering::Acquire)
            == 0
        {
            return f(self.base.as_string_slice());
        }
        loop {
            {
                let guard = self
                    .inner
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let expected = self.base.len() + 1 + guard.dynamic_by_id.len();
                if guard.materialized_slice.len() == expected {
                    return f(&guard.materialized_slice);
                }
            }
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let base_slice = self.base.as_string_slice();
            let dyn_len = guard.dynamic_by_id.len();
            if guard.materialized_slice.is_empty() {
                guard
                    .materialized_slice
                    .reserve(base_slice.len() + dyn_len.max(64));
                guard.materialized_slice.extend_from_slice(base_slice);
            }
            let synced_dyn = guard.materialized_slice.len() - base_slice.len();
            if synced_dyn < dyn_len {
                let extra: Vec<String> = guard.dynamic_by_id[synced_dyn..].to_vec();
                guard.materialized_slice.extend(extra);
            }
            // Call f with a read guard, leaving other readers free to proceed.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_atom_total_cap_is_applied_before_charging() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let base = Arc::clone(FrozenAtomBase::bootstrap());
        let base_len = base.len() as u32;
        let charges = Arc::new(AtomicUsize::new(0));
        let refusals = Arc::new(AtomicUsize::new(0));
        let policy = IsolateAtomDeltaPolicy {
            max_delta_atoms: u32::MAX,
            charge_bytes: Some(Arc::new({
                let charges = Arc::clone(&charges);
                move |_| {
                    charges.fetch_add(1, Ordering::Relaxed);
                    true
                }
            })),
            on_exhausted: Some(Arc::new({
                let refusals = Arc::clone(&refusals);
                move |_, _| {
                    refusals.fetch_add(1, Ordering::Relaxed);
                }
            })),
        };
        let mut table = AtomTable::with_split_isolate(base, policy);
        // Exercise the same total-cap boundary without allocating billions of atoms.
        table.limit = AtomLimit::from_exact_cap(base_len + 1);
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let intern = |name| {
                start.wait();
                table.try_intern(name)
            };
            let a = scope.spawn(move || intern("last_atom_a"));
            let b = scope.spawn(move || intern("last_atom_b"));
            let outcomes = [a.join().unwrap(), b.join().unwrap()];
            assert!(outcomes.contains(&Ok(base_len + 1)));
            assert!(outcomes.contains(&Err(AtomTableFull {
                limit: base_len + 1
            })));
        });
        assert_eq!(charges.load(Ordering::Relaxed), 1);
        assert_eq!(refusals.load(Ordering::Relaxed), 1);
        assert_eq!(table.delta_len(), 1);
    }

    #[test]
    fn a_refused_byte_charge_is_not_reported_as_a_full_delta() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let full_reports = Arc::new(AtomicUsize::new(0));
        let table = AtomTable::with_split_isolate(
            Arc::clone(FrozenAtomBase::bootstrap()),
            IsolateAtomDeltaPolicy {
                max_delta_atoms: 16,
                charge_bytes: Some(Arc::new(|_| false)),
                on_exhausted: Some(Arc::new({
                    let full_reports = Arc::clone(&full_reports);
                    move |_, _| {
                        full_reports.fetch_add(1, Ordering::Relaxed);
                    }
                })),
            },
        );
        assert!(table.try_intern("refused_by_bytes").is_err());
        assert_eq!(table.delta_len(), 0);
        assert_eq!(full_reports.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn charge_bytes_callback_can_reenter_atom_table_reads_and_unwind_without_poison() {
        use std::sync::{Arc, OnceLock};

        let table_ref: Arc<OnceLock<Arc<AtomTable>>> = Arc::new(OnceLock::new());
        let observed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let panic_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let table = Arc::new(AtomTable::with_split_isolate(
            Arc::clone(FrozenAtomBase::bootstrap()),
            IsolateAtomDeltaPolicy {
                max_delta_atoms: 16,
                charge_bytes: Some(Arc::new({
                    let table_ref = Arc::clone(&table_ref);
                    let observed = Arc::clone(&observed);
                    let panic_once = Arc::clone(&panic_once);
                    move |_| {
                        if let Some(t) = table_ref.get() {
                            let ok_id = t.lookup("ok").expect("frozen ok atom");
                            assert_eq!(t.resolve(ok_id).as_deref(), Some("ok"));
                            assert!(t.count() >= t.frozen_len());
                            let _ = t.memory();
                            // An existing dynamic atom must also be readable while charging.
                            if let Some(seed_id) = t.lookup("seeded_dynamic") {
                                assert_eq!(t.resolve(seed_id).as_deref(), Some("seeded_dynamic"));
                                assert_eq!(t.try_intern("seeded_dynamic"), Ok(seed_id));
                                observed.store(true, core::sync::atomic::Ordering::SeqCst);
                            }
                        }
                        if panic_once.swap(false, core::sync::atomic::Ordering::SeqCst) {
                            panic!("simulated host quota callback unwind");
                        }
                        true
                    }
                })),
                on_exhausted: None,
            },
        ));
        let _ = table_ref.set(Arc::clone(&table));

        let seeded = table.try_intern("seeded_dynamic").expect("seed atom");
        let second = table
            .try_intern("reentrant_check_atom")
            .expect("reentrant lookup/resolve/count must not deadlock");
        assert_ne!(seeded, second);
        assert!(observed.load(core::sync::atomic::Ordering::SeqCst));

        // Unwinding inside `charge_bytes` must neither insert the atom nor poison the table.
        panic_once.store(true, core::sync::atomic::Ordering::SeqCst);
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = table.try_intern("panicking_atom");
        }));
        assert!(unwind.is_err());
        assert_eq!(table.lookup("panicking_atom"), None);
        assert_eq!(table.lookup("seeded_dynamic"), Some(seeded));
        let recovered = table
            .try_intern("after_unwind_atom")
            .expect("table must remain usable after callback unwind");
        assert_eq!(
            table.resolve(recovered).as_deref(),
            Some("after_unwind_atom")
        );
    }

    #[test]
    fn atom_table_charge_callback_reentrant_intern_and_try_intern_do_not_deadlock() {
        use std::sync::{Arc, OnceLock};

        let table_ref: Arc<OnceLock<Arc<AtomTable>>> = Arc::new(OnceLock::new());
        let vm_atom_id = Arc::new(core::sync::atomic::AtomicU32::new(0));
        let same_name_id = Arc::new(core::sync::atomic::AtomicU32::new(0));
        let guest_rejected = Arc::new(core::sync::atomic::AtomicBool::new(false));
        let trigger_same = Arc::new(core::sync::atomic::AtomicBool::new(false));

        let table_ref_cb = Arc::clone(&table_ref);
        let vm_atom_id_cb = Arc::clone(&vm_atom_id);
        let same_name_id_cb = Arc::clone(&same_name_id);
        let guest_rejected_cb = Arc::clone(&guest_rejected);
        let trigger_same_cb = Arc::clone(&trigger_same);

        let table = Arc::new(AtomTable::with_split_isolate(
            Arc::clone(FrozenAtomBase::bootstrap()),
            IsolateAtomDeltaPolicy {
                max_delta_atoms: 64,
                charge_bytes: Some(Arc::new(move |_| {
                    if let Some(t) = table_ref_cb.get() {
                        let id = t.intern("fresh_uninterned_vm_atom");
                        vm_atom_id_cb.store(id, core::sync::atomic::Ordering::SeqCst);
                        let res = t.try_intern("fresh_uninterned_guest_atom");
                        guest_rejected_cb.store(res.is_err(), core::sync::atomic::Ordering::SeqCst);
                        if trigger_same_cb.load(core::sync::atomic::Ordering::SeqCst) {
                            let same = t.intern("reentrant_same_name_atom");
                            same_name_id_cb.store(same, core::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    true
                })),
                on_exhausted: None,
            },
        ));
        let _ = table_ref.set(Arc::clone(&table));

        let outer = table
            .try_intern("outer_guest_atom")
            .expect("outer try_intern succeeds without deadlocking");
        let vm_id = vm_atom_id.load(core::sync::atomic::Ordering::SeqCst);
        assert_ne!(vm_id, 0);
        assert_ne!(vm_id, outer);
        assert_eq!(
            table.resolve(vm_id).as_deref(),
            Some("fresh_uninterned_vm_atom")
        );
        assert!(
            guest_rejected.load(core::sync::atomic::Ordering::SeqCst),
            "re-entrant try_intern of a fresh guest atom must return Err(AtomTableFull)"
        );
        assert_eq!(table.lookup("fresh_uninterned_guest_atom"), None);

        // When the re-entrant `intern` inserts the exact same name outer `try_intern` is
        // charging for, outer `try_intern` returns that existing ID without duplicating it.
        trigger_same.store(true, core::sync::atomic::Ordering::SeqCst);
        let count_before = table.count();
        let outer_same = table
            .try_intern("reentrant_same_name_atom")
            .expect("outer try_intern must reuse re-entrantly interned same name");
        let inner_same = same_name_id.load(core::sync::atomic::Ordering::SeqCst);
        assert_eq!(outer_same, inner_same);
        assert_eq!(
            table.count(),
            count_before + 1,
            "same-name re-entrant intern must not create a duplicate entry"
        );
    }

    #[test]
    fn split_atom_delta_cap_reports_the_clamped_count() {
        let base = std::sync::Arc::clone(FrozenAtomBase::bootstrap());
        let expected = AtomLimit::MAX_REQUEST as u32 - base.len() as u32;
        let table = AtomTable::with_split_isolate(
            base,
            IsolateAtomDeltaPolicy {
                max_delta_atoms: u32::MAX,
                charge_bytes: None,
                on_exhausted: None,
            },
        );
        assert_eq!(table.limit().capacity(), AtomLimit::MAX_REQUEST);
        assert_eq!(table.delta_cap(), Some(expected));
    }

    #[test]
    fn canonical_word_space_header_and_never_type_roundtrips() {
        for v in [0i64, 1, -1, 42, SMALL_MIN, SMALL_MAX] {
            let w = RawWord::try_from_i64(v).unwrap();
            assert_eq!(w.as_small(), Some(v));
            assert_eq!(w.primary_tag(), PrimaryTag::Small);
        }
        assert_eq!(SMALL_MIN, -(1_i64 << 60));
        assert_eq!(SMALL_MAX, (1_i64 << 60) - 1);
        assert!(RawWord::try_from_i64(SMALL_MAX + 1).is_none());
        assert!(RawWord::try_from_i64(SMALL_MIN - 1).is_none());

        let h32 = RawWord::hamt_head_header(0x8000_0001);
        assert!(RawWord::is_hamt_head(h32.0));
        assert_eq!(RawWord::hamt_bitmap(h32.0), 0x8000_0001);
        assert_eq!(RawWord::hamt_child_len(h32.0), 2);
        let i32_hdr = RawWord::hamt_inner_header(0xFFFF_FFFF);
        assert!(!RawWord::is_hamt_head(i32_hdr.0));
        assert_eq!(RawWord::hamt_bitmap(i32_hdr.0), 0xFFFF_FFFF);
        assert_eq!(RawWord::hamt_child_len(i32_hdr.0), 32);

        let a = RawWord::atom(0xDEAD_BEEF);
        assert_eq!(a.as_atom(), Some(0xDEAD_BEEF));

        let p = RawWord::local_pid(7, 123, 99_999);
        assert_eq!(p.as_pid(), Some((7, 123, 99_999)));

        for (space, expected_id) in [
            (SPACE_YOUNG, SpaceId::Young),
            (SPACE_OLD, SpaceId::Old),
            (SPACE_LITERAL, SpaceId::Literal),
            (SPACE_DETACHED, SpaceId::Detached),
        ] {
            let ptr = RawWord::direct(TAG_BOXED, space, 4096);
            assert!(ptr.is_direct_ptr());
            assert_eq!(ptr.ptr_space(), space);
            assert_eq!(ptr.ptr_space_id(), expected_id);
            assert_eq!(ptr.ptr_index(), 4096);
        }

        let fwd = RawWord::forward(SPACE_OLD, 16_384);
        assert_eq!(fwd.as_forward(), Some((SPACE_OLD, 16_384)));

        let ov = RawWord::overflow_ref(TAG_CONS, 77);
        assert_eq!(ov.as_overflow_ref(), Some((TAG_CONS, 77)));

        let hdr = HeaderWord::new(HeaderSubtag::FlatMap, FLATMAP_FLAG_ALL_ATOMS, 12);
        assert_eq!(hdr.subtag_raw(), HDR_FLATMAP);
        assert_eq!(hdr.flags(), FLATMAP_FLAG_ALL_ATOMS);
        assert_eq!(hdr.payload(), 12);

        let bh_pos = RawWord::big_int_header(false, 3);
        assert_eq!(bh_pos.0 & HDR_SUBTAG_MASK, HDR_BIG_INT);
        assert!(!RawWord::big_int_is_negative(bh_pos.0));
        assert_eq!(RawWord::header_payload(bh_pos.0), 3);

        let bh_neg = RawWord::big_int_header(true, 5);
        assert_eq!(bh_neg.0 & HDR_SUBTAG_MASK, HDR_BIG_INT);
        assert!(RawWord::big_int_is_negative(bh_neg.0));
        assert_eq!(RawWord::header_payload(bh_neg.0), 5);

        let infallible: Result<RawWord, !> = Ok(RawWord::small(100));
        assert_eq!(unwrap_infallible(infallible), RawWord::small(100));

        let nodes = NodeIdentityTable::new();
        let s1 = nodes.intern("peer@host", 3);
        let s2 = nodes.intern("peer@host", 3);
        assert_eq!(s1, s2);
        assert_eq!(nodes.resolve(s1), Some(("peer@host".to_owned(), 3)));
    }
}

pub mod erly_bridge;
