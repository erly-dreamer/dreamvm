#![forbid(unsafe_code)]

//! # `dreamvm-core-code` (Layer 6)
//!
//! 64-bit `Insn(u64)` `BytecodeStream`, compact `Op16` / `Reg16` operand descriptors,
//! inline-cache side-tables (`24 B` `ExportIC`, `24 B` `MapKeyIC`, `16 B` `BifIC`),
//! `SelectVal` `JumpTableDesc` (`DenseInt` `O(1)` + `SortedWord` binary search),
//! `RecvMarkerTable`, `OriginAlloc<Code>`-accounted `CodeModule`, and transactional
//! `CodeServer` `on_load` staging powered by Rust `1.100.0` `std::mem::DropGuard`.

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashMap;
use std::mem::DropGuard;
use std::sync::Arc;

use dreamvm_core_bif::{Bif1Id, Bif2Id, Bif3Id};
use dreamvm_core_heap::{Code, OriginAlloc};
use dreamvm_core_word::RawWord;

pub const NUM_X_REGS: usize = 16;
pub const WAIT_FOREVER_MS: u32 = u32::MAX;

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

/// 16-bit register index (`X` or `Y` slot).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(transparent)]
pub struct Reg16(pub u16);

/// 16-bit compact operand descriptor (`07-otp29-opcode-lowering-and-crate-apis.md`):
/// `bits 0..2` kind (`00 = XReg`, `01 = YReg`, `10 = SmallImm14`, `11 = LiteralIdx14`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(transparent)]
pub struct Op16(pub u16);

impl Op16 {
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
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Opcode {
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
            resolved_slot: AtomicU64::new(u64::MAX),
        }
    }
}

// ============================================================================
// `SelectVal` Jump Tables & `RecvMarkerTable` Accounted Under `OriginAlloc<Code>`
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

fn alloc_code_slice<T: Copy>(src: &[T]) -> Box<[T], OriginAlloc<Code>> {
    let mut vec: Vec<T, OriginAlloc<Code>> = Vec::with_capacity_in(src.len(), OriginAlloc::new());
    vec.extend_from_slice(src);
    vec.into_boxed_slice()
}

fn alloc_code_vec_with<T>(
    len: usize,
    mut f: impl FnMut(usize) -> T,
) -> Box<[T], OriginAlloc<Code>> {
    let mut vec: Vec<T, OriginAlloc<Code>> = Vec::with_capacity_in(len, OriginAlloc::new());
    for i in 0..len {
        vec.push(f(i));
    }
    vec.into_boxed_slice()
}

/// Saved caller activation record indexing into `BeamHome::saved_words`.
#[derive(Clone, Copy, Debug)]
pub struct CallFrame {
    pub ret_pc: u32,
    pub ret_dst: u8,
    pub saved_count: u8,
    pub saved_base: u32,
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
            ic_count,
        }
    }
}

/// Module registry with epoch-counted hot code swap and transactional `on_load` staging
/// guarded by Rust `1.100.0` `std::mem::DropGuard`.
pub struct CodeServer {
    epoch: u64,
    active: HashMap<u32, Arc<CodeModule>>,
    staged_on_load: HashMap<u32, Arc<CodeModule>>,
}

impl Default for CodeServer {
    fn default() -> Self {
        Self::new()
    }
}

impl CodeServer {
    pub fn new() -> Self {
        Self {
            epoch: 1,
            active: HashMap::new(),
            staged_on_load: HashMap::new(),
        }
    }

    #[inline(always)]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn get_active(&self, name_atom: u32) -> Option<&Arc<CodeModule>> {
        self.active.get(&name_atom)
    }

    /// Stages `module` into `staged_on_load`, runs `on_load_hook(&module)`, and promotes it
    /// to `active` (bumping `epoch`) ONLY on `Ok(())`. If `on_load_hook` returns `Err` or
    /// unwinds, Rust `1.100.0` `std::mem::DropGuard` automatically purges the staged entry!
    pub fn load_with_on_load<E>(
        &mut self,
        module: CodeModule,
        on_load_hook: impl FnOnce(&CodeModule) -> Result<(), E>,
    ) -> Result<Arc<CodeModule>, E> {
        let name_atom = module.name_atom;
        let arc_mod = Arc::new(module);
        self.staged_on_load.insert(name_atom, Arc::clone(&arc_mod));

        let guard = DropGuard::new(&mut self.staged_on_load, move |staged| {
            staged.remove(&name_atom);
        });

        on_load_hook(&arc_mod)?;

        let staged = DropGuard::dismiss(guard);
        staged.remove(&name_atom);
        self.epoch = self.epoch.wrapping_add(1);
        self.active.insert(name_atom, Arc::clone(&arc_mod));
        Ok(arc_mod)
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
