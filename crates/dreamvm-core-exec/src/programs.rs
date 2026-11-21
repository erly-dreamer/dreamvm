//! Reference bytecode micro-programs exercising recursive calls, list construction,
//! Elixir `%Struct{}` inline-cached updates, zero-copy `SubBin` slicing, multi-frame
//! `HDR_MATCH_CTX` protocol parsing, `SelectValJump` side-tables, and `O(1)` `recv_mark` /
//! `recv_set` selective receive.

use std::sync::Arc;

use dreamvm_core_bif::{Bif1Id, Bif2Id, Bif3Id};
use dreamvm_core_code::{CodeModule, Insn, JumpTableDesc, Opcode, WAIT_FOREVER_MS};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::{ATOM_OK, RawWord};

/// Recursive `fib(n)` (`x0 -> fib(x0)`).
pub fn build_fib_module() -> Arc<CodeModule> {
    let insns = [
        Insn::load_small(1, 2),
        Insn::jump_if_small_lt(0, 1, 10),
        Insn::mov(1, 0),
        Insn::load_small(2, 1),
        Insn::sub_small(0, 1, 2),
        Insn::call_local(2, 2, 0),
        Insn::load_small(3, 2),
        Insn::sub_small(0, 1, 3),
        Insn::call_local(3, 3, 0),
        Insn::add_small(0, 2, 3),
        Insn::ret(0),
    ];
    Arc::new(CodeModule::new(
        1,
        &insns,
        Arc::from([RawWord::nil()]),
        &[RawWord::nil()],
        0,
    ))
}

/// Builds `[1, 2, ..., N]` (`N` in `x0`) via `Cons` and sums via `CallBif1(Hd)` + `CallBif1(Tl)`.
pub fn build_list_build_and_sum_module() -> Arc<CodeModule> {
    let insns = [
        Insn::load_literal(1, 0),
        Insn::load_small(2, 1),
        Insn::load_small(3, 0),
        Insn::jump_if_eq(0, 3, 7),
        Insn::cons(1, 0, 1),
        Insn::sub_small(0, 0, 2),
        Insn::jump(3),
        Insn::load_small(4, 0),
        Insn::load_literal(5, 0),
        Insn::jump_if_eq(1, 5, 14),
        Insn::call_bif1(6, Bif1Id::Hd, 1),
        Insn::add_small(4, 4, 6),
        Insn::call_bif1(1, Bif1Id::Tl, 1),
        Insn::jump(9),
        Insn::ret(4),
    ];
    Arc::new(CodeModule::new(
        2,
        &insns,
        Arc::from([RawWord::nil()]),
        &[RawWord::nil()],
        0,
    ))
}

/// Elixir `%State{__struct__: State, count: 0, status: :ok}` loop (`N` iterations in `x0`).
///
/// Each update leaves the previous struct as garbage while one struct stays live. A
/// `test_heap` reserves the new struct first, as compiled BEAM code does before it
/// builds terms, so a full young block is collected at its current size rather than
/// grown around an allocation that already overflowed it.
pub fn build_elixir_struct_loop_module() -> Arc<CodeModule> {
    pub const ATOM_STRUCT: u32 = 20;
    pub const ATOM_STATE_MOD: u32 = 21;
    pub const ATOM_COUNT: u32 = 22;
    pub const ATOM_STATUS: u32 = 23;
    /// A three-key flatmap: header, key tuple, and three values.
    const STRUCT_WORDS: u16 = 5;

    let mut builder = RegionOwner::with_capacity(16, 16);
    let keys_word = builder.intern_literal_key_tuple(&[
        RawWord::atom(ATOM_STRUCT),
        RawWord::atom(ATOM_COUNT),
        RawWord::atom(ATOM_STATUS),
    ]);
    let init_struct = builder.intern_literal_flatmap(
        keys_word,
        &[
            RawWord::atom(ATOM_STATE_MOD),
            RawWord::small(0),
            RawWord::atom(ATOM_OK),
        ],
    );

    let insns = [
        Insn::load_literal(1, 0),
        Insn::load_small(2, 0),
        Insn::load_small(3, 1),
        Insn::jump_if_eq(2, 0, 10),
        Insn::map_get_atom_ic(4, 1, 0, ATOM_COUNT),
        Insn::add_small(4, 4, 3),
        Insn::pack_ri32(Opcode::BTestHeap, 0, 5, STRUCT_WORDS as u32),
        Insn::map_update_exact_ic(1, 1, 4, 1, ATOM_COUNT),
        Insn::add_small(2, 2, 3),
        Insn::jump(3),
        Insn::map_get_atom_ic(5, 1, 0, ATOM_COUNT),
        Insn::map_get_atom_ic(6, 1, 2, ATOM_STATUS),
        Insn::tuple2(0, 6, 5),
        Insn::ret(0),
    ];

    Arc::new(CodeModule::new(
        3,
        &insns,
        builder.lit.clone(),
        &[init_struct],
        4,
    ))
}

/// Zero-copy binary frame slicer (`<<Header:16/binary, Payload/binary>>`).
pub fn build_binary_frame_slicer_module() -> Arc<CodeModule> {
    let insns = [
        Insn::call_bif1(1, Bif1Id::ByteSize, 0),
        Insn::load_small(2, 0),
        Insn::load_small(3, 16),
        Insn::call_bif3(4, Bif3Id::BinaryPart, 0, 2, 3),
        Insn::sub_small(5, 1, 3),
        Insn::call_bif3(6, Bif3Id::BinaryPart, 0, 3, 5),
        Insn::tuple2(0, 4, 6),
        Insn::ret(0),
    ];
    Arc::new(CodeModule::new(
        4,
        &insns,
        Arc::from([RawWord::nil()]),
        &[RawWord::nil()],
        0,
    ))
}

/// Multi-frame TLS/WebSocket binary stream parser (`<<Type:8, Len:16/big, Payload:Len/binary, Rest/binary>>`).
///
/// Each frame's payload `SubBin` is garbage once measured, while the match context
/// stays live. A `test_heap` reserves the `SubBin` first, as OTP's binary-matching
/// instructions do, so a full young block is collected at its current size rather
/// than grown around an allocation that already overflowed it.
pub fn build_multi_frame_protocol_parser_module() -> Arc<CodeModule> {
    const SUB_BIN_WORDS: u16 = 4;
    let insns = [
        Insn::bs_start_match(1, 0),
        Insn::load_small(2, 0),
        Insn::load_small(3, 0),
        Insn::load_small(4, 1),
        Insn::bs_jump_if_tail_zero(1, 14),
        Insn::bs_get_u8(5, 1),
        Insn::bs_get_u16_be(6, 1),
        Insn::pack_ri32(Opcode::BTestHeap, 0, 7, SUB_BIN_WORDS as u32),
        Insn::bs_get_binary_reg(7, 1, 6),
        Insn::call_bif1(8, Bif1Id::ByteSize, 7),
        Insn::add_small(3, 3, 5),
        Insn::add_small(3, 3, 8),
        Insn::add_small(2, 2, 4),
        Insn::jump(4),
        Insn::tuple2(0, 2, 3),
        Insn::ret(0),
    ];
    Arc::new(CodeModule::new(
        5,
        &insns,
        Arc::from([RawWord::nil()]),
        &[RawWord::nil()],
        0,
    ))
}

/// `O(1)` `recv_mark` / `recv_set` selective-receive module matching `{Ref, Payload}` (`Ref` in `x0`).
pub fn build_selective_recv_with_marker_module() -> Arc<CodeModule> {
    let insns = [
        // 0: mark current mailbox tail in marker slot 0, send `{self_Or_ping}`? Caller already flooded mailbox,
        //    so `recv_mark(0)` marks AFTER the 5,000 noise messages, then actor waits for `{x0, Reply}`!
        Insn::recv_mark(0),
        Insn::load_small(4, 1),
        Insn::load_small(5, 2),
        // 3: jump cursor straight to marker 0 in O(1)!
        Insn::recv_set(0),
        // 4: loop: peek at cursor or park
        Insn::recv_peek_cursor_or_wait(1, WAIT_FOREVER_MS),
        // 5: x2 = element(1, x1)
        Insn::call_bif2(2, Bif2Id::Element, 4, 1),
        // 6: if x2 == x0 goto 8
        Insn::jump_if_eq(2, 0, 8),
        // 7: advance cursor and loop
        Insn::recv_next_cursor(4),
        // 8: matched! x3 = element(2, x1), remove at cursor, return x3
        Insn::call_bif2(3, Bif2Id::Element, 5, 1),
        Insn::recv_remove_cursor(),
        Insn::ret(3),
    ];
    Arc::new(CodeModule::with_tables(
        6,
        &insns,
        Arc::from([RawWord::nil()]),
        &[RawWord::nil()],
        Vec::new(),
        &[0],
        0,
    ))
}

/// `SelectValJump` module dispatching `x0` through a `DenseInt` jump table (`10..=12` -> `100, 200, 300`, else `-1`).
pub fn build_select_val_dispatch_module() -> Arc<CodeModule> {
    let jt = JumpTableDesc::dense_int(10, &[2, 4, 6], 8);
    let insns = [
        // 0: jump table dispatch on x0
        Insn::select_val_jump(0, 0),
        Insn::load_small(0, -999),
        // 2: case 10
        Insn::load_small(0, 100),
        Insn::ret(0),
        // 4: case 11
        Insn::load_small(0, 200),
        Insn::ret(0),
        // 6: case 12
        Insn::load_small(0, 300),
        Insn::ret(0),
        // 8: default
        Insn::load_small(0, -1),
        Insn::ret(0),
    ];
    Arc::new(CodeModule::with_tables(
        7,
        &insns,
        Arc::from([RawWord::nil()]),
        &[RawWord::nil()],
        vec![jt],
        &[],
        0,
    ))
}
