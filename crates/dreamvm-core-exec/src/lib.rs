#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! # `dreamvm-core-exec` (Layer 13)
//!
//! End-to-end composed execution runtime uniting:
//! - Single-loop 64-bit `Insn(u64)` bytecode interpreter (`run_turn`) returning a 16-byte
//!   `ScalarPair` `TurnOutcome` by value (in `rax`/`rdx` under the System V AMD64 ABI,
//!   `0` `sret` spills),
//! - Polyglot `SchedulerRuntime<D: RuntimeDriver>` (`RealDriver` + deterministic `SimDriver`)
//!   executing BEAM bytecode actors and Rust `AsyncActorBody` actors under unified `Pid`s,
//!   `[Option<Actor>]::get_disjoint_mut` zero-slab same-scheduler delivery, `LocalTimerWheel`,
//!   `recv_mark`/`recv_set`, and OTP monitor `DOWN` semantics, and
//! - Exported `asm_probe_*` codegen verification seams for `rustc 1.100.0` (`LLVM 23.1.5`).

/// `dreamvm_user_io` (`sources/dreamvm_user_io.erl`): the `user` and
/// `standard_error` I/O servers for VMs without OTP's terminal stack, a minimal
/// `init` responder for embedded startup, and startup code for OTP's loader, code purger, and literal-area collector.
pub const DREAMVM_USER_IO_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_user_io.beam");

pub mod backtrace;
pub mod beam_ops;
pub mod cluster;
pub mod dream_debug;
mod emulator_log;
mod erl_ddll;
pub mod erl_debugger;
mod erl_tracer;
mod erts_debug;
pub mod incident_export;
pub mod interp;
pub mod polyglot;
pub mod programs;
pub mod provenance;
pub mod runtime;
pub mod sim_cluster_multi;
pub mod sim_replay;
pub mod snapshot_cbor;
pub mod system_trace;
pub mod trace_ops;
mod tracer_module;
mod yielding_b2t;

pub use cluster::{
    CodeOnLoadFailure, CodeServerView, CompletedActorRecord, KernelTurnCtx, KernelTurnEvent,
    MultiSchedulerPool, SchedulerShard, SimCluster,
};
#[doc(hidden)]
pub use dreamvm_core_bif::scheduler_thread;
pub use dreamvm_core_bif::{
    AllowedModules, BifVisibilityMask, SandboxPolicy, SandboxPolicyError, SandboxSurface,
};
pub use emulator_log::system_logger_target;

/// Default OS thread stack size (`16 MiB`) for scheduler and main execution threads.
pub const BEAM_INTERP_STACK_SIZE: usize = 16 * 1024 * 1024;

use dreamvm_core_actor::{Actor, ActorHot, LocalTimerWheel, MailboxQueue, TimerToken, TurnOutcome};
use dreamvm_core_bif::{
    BifCtx, BifRet, BifVal, bif_bs_get_u32_be, bif_hd, bif_ok_tuple, bif_sub_binary_slice,
    bif_update_map_exact, bif_ws_mask_xor4,
};
use dreamvm_core_code::{Insn, MAX_X_REGS};
use dreamvm_core_heap::binary::{pack_bytes_be_into_slice, sub_binary_from_borrowed_subslice};
use dreamvm_core_heap::ets::EtsShard;
use dreamvm_core_heap::flatmap::map_get_atom;
use dreamvm_core_heap::hamt::hamt_get;
use dreamvm_core_heap::{HeapErr, HeapMut, RegionOwner, TurnRead};
use dreamvm_core_word::{BrandWord, RawWord};

use crate::interp::step_fast_insn;
use crate::runtime::turn_entry_fast_pc;

// ============================================================================
// EXPORTED ASSEMBLY PROBES (`rustc 1.100.0` / `LLVM 23.1.5` `--emit=asm`)
// ============================================================================

#[inline(never)]
pub fn asm_probe_as_small(val: BifVal<'_>) -> Option<i64> {
    val.as_small()
}

#[inline(never)]
pub fn asm_probe_turn_tuple_elem<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    tuple: BrandWord<'turn>,
    index_1based: usize,
) -> Option<BrandWord<'turn>> {
    read.tuple_element_1based(tuple, index_1based)
}

#[inline(never)]
pub fn asm_probe_bif_hd<'call>(ctx: &BifCtx<'call>, list: BifVal<'call>) -> BifRet<'call> {
    bif_hd(ctx, list)
}

#[inline(never)]
pub fn asm_probe_bif_ok_tuple<'call>(
    ctx: &mut BifCtx<'call>,
    ok_atom: BifVal<'call>,
    payload: BifVal<'call>,
) -> BifRet<'call> {
    bif_ok_tuple(ctx, ok_atom, payload)
}

#[inline(never)]
pub fn asm_probe_map_get_ic_hit<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    map: BrandWord<'turn>,
    key_atom_idx: u32,
    ic_slot: &mut u32,
) -> Option<BrandWord<'turn>> {
    map_get_atom(read, map, key_atom_idx, ic_slot)
}

#[inline(never)]
pub fn asm_probe_map_update_exact_ic_hit<'call>(
    ctx: &mut BifCtx<'call>,
    map: BifVal<'call>,
    key_atom_idx: u32,
    new_val: BifVal<'call>,
    ic_slot: &mut u32,
) -> BifRet<'call> {
    bif_update_map_exact(ctx, map, key_atom_idx, new_val, ic_slot)
}

#[inline(never)]
pub fn asm_probe_sub_binary_slice<'call>(
    ctx: &mut BifCtx<'call>,
    bin: BifVal<'call>,
    byte_offset: usize,
    byte_len: usize,
) -> BifRet<'call> {
    bif_sub_binary_slice(ctx, bin, byte_offset, byte_len)
}

#[inline(never)]
pub fn asm_probe_timer_cancel(wheel: &mut LocalTimerWheel, token: TimerToken) -> Option<u64> {
    wheel.cancel(token)
}

#[inline(never)]
pub fn asm_probe_interp_step_outcome(
    regs: &mut [RawWord; MAX_X_REGS],
    pc: &mut u32,
    insns: &[Insn],
) -> TurnOutcome {
    step_fast_insn(regs, pc, insns)
}

#[inline(never)]
pub fn asm_probe_turn_entry_fast(actor: &Actor) -> Option<u32> {
    turn_entry_fast_pc(actor)
}

#[inline(never)]
pub fn asm_probe_hamt_get_level1<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    map: BrandWord<'turn>,
    key: BrandWord<'turn>,
) -> Option<BrandWord<'turn>> {
    hamt_get(read, None, map, key)
}

#[inline(never)]
pub fn asm_probe_bs_get_u32_be<'call>(
    ctx: &mut BifCtx<'call>,
    mctx: BifVal<'call>,
) -> BifRet<'call> {
    bif_bs_get_u32_be(ctx, mctx)
}

#[inline(never)]
pub fn asm_probe_bif_ws_mask<'call>(
    ctx: &mut BifCtx<'call>,
    payload_bin: BifVal<'call>,
    mask_u32: u32,
) -> BifRet<'call> {
    bif_ws_mask_xor4(ctx, payload_bin, mask_u32)
}

#[inline(never)]
pub fn asm_probe_ets_lookup_imm(
    shard: &EtsShard,
    key: RawWord,
    pos_1based: usize,
) -> Option<RawWord> {
    shard.lookup_element_imm(key, pos_1based)
}

#[inline(never)]
pub fn asm_probe_recv_set_jump(hot: &mut ActorHot, mailbox: &MailboxQueue, slot: usize) {
    mailbox.recv_set(slot, hot.msg_head, &mut hot.save_cursor);
}

// --- Rust `1.100.0` Modern Toolchain Leverage Probes ---

/// 100% `#![forbid(unsafe_code)]` SSE4.1 value-SIMD atom-key scan (`_mm_cmpeq_epi64` + `u32::lowest_one`).
///
/// # Safety
/// Callers must execute on an `x86_64` CPU with `sse2` and `sse4.1` enabled.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2,sse4.1")]
#[inline(never)]
pub fn asm_probe_flatmap_atom_simd_sse41(keys: &[RawWord], needle: RawWord) -> Option<usize> {
    dreamvm_core_heap::flatmap::find_atom_key_simd_sse41(keys, needle)
}

/// Rust `1.98` `[u8]::subslice_range` zero-`unsafe` borrowed `SubBin` creation.
#[inline(never)]
pub fn asm_probe_subbin_from_subslice(
    heap: &mut HeapMut<'_>,
    orig_bin: RawWord,
    backing: &[u8],
    subslice: &[u8],
) -> Result<RawWord, HeapErr> {
    sub_binary_from_borrowed_subslice(heap, orig_bin, backing, subslice)
}

/// Rust `1.88` `[u8]::as_chunks::<8>()` + `u64::from_be_bytes` hardware `bswap` packer.
#[inline(never)]
pub fn asm_probe_heap_bin_pack_be(dst: &mut [RawWord], bytes: &[u8]) {
    pack_bytes_be_into_slice(dst, bytes);
}

/// Rust `1.100.0` `std::mem::DropGuard` transactional bump allocation over `OriginAlloc<Processes>`.
#[inline(never)]
pub fn asm_probe_region_owner_drop_guard_tx(
    owner: &mut RegionOwner,
    a: RawWord,
    b: RawWord,
    c: RawWord,
) -> Option<RawWord> {
    owner.try_transactional_young(|o| {
        let pair = o.try_alloc_tuple2(a, b)?;
        o.try_alloc_cons(pair, c)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::programs::{
        build_binary_frame_slicer_module, build_elixir_struct_loop_module, build_fib_module,
        build_list_build_and_sum_module, build_multi_frame_protocol_parser_module,
        build_select_val_dispatch_module, build_selective_recv_with_marker_module,
    };
    use crate::runtime::{RealDriver, SchedulerRuntime, SimDriver};
    use dreamvm_core_actor::{ActorStatus, AsyncActorBody, AsyncPoll, AsyncTurnCtx};
    use dreamvm_core_code::{CodeModule, Insn};
    use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
    use dreamvm_core_word::{ATOM_DOWN, ATOM_NORMAL, ATOM_OK, ATOM_PROCESS, ATOM_TIMEOUT};
    use std::sync::Arc;

    #[test]
    fn preemptive_fib_list_sum_elixir_struct_and_select_val_jump_table() {
        let mut rt = SchedulerRuntime::new(RealDriver::new());

        let fib_pid = rt.spawn_beam(build_fib_module(), RawWord::small(14), 64, 128);
        let list_pid = rt.spawn_beam(
            build_list_build_and_sum_module(),
            RawWord::small(250),
            32,
            64,
        );
        let struct_pid = rt.spawn_beam(
            build_elixir_struct_loop_module(),
            RawWord::small(1_000),
            48,
            96,
        );
        let jt_hit_pid = rt.spawn_beam(
            build_select_val_dispatch_module(),
            RawWord::small(11),
            16,
            16,
        );
        let jt_miss_pid = rt.spawn_beam(
            build_select_val_dispatch_module(),
            RawWord::small(99),
            16,
            16,
        );

        // Preempt every 19 reductions so all actors interleave across dozens of Minor GCs!
        rt.run_until_quiescent(19, 100_000);

        assert_eq!(rt.actors.get(fib_pid).unwrap().reg(0), RawWord::small(377));
        assert_eq!(
            rt.actors.get(list_pid).unwrap().reg(0),
            RawWord::small(250 * 251 / 2)
        );
        assert_eq!(
            rt.actors.get(jt_hit_pid).unwrap().reg(0),
            RawWord::small(200)
        );
        assert_eq!(
            rt.actors.get(jt_miss_pid).unwrap().reg(0),
            RawWord::small(-1)
        );

        let struct_actor = rt.actors.get(struct_pid).unwrap();
        assert!(
            struct_actor.exec.heap.minor_gc_count >= 20,
            "minor {} total {}",
            struct_actor.exec.heap.minor_gc_count,
            struct_actor.exec.heap.gc_count
        );
        struct_actor
            .exec
            .heap
            .with_turn_read(struct_actor.reg(0), |read, root| {
                assert_eq!(
                    read.tuple_element_1based(root, 1).unwrap().as_atom(),
                    Some(ATOM_OK)
                );
                assert_eq!(
                    read.tuple_element_1based(root, 2).unwrap().as_small(),
                    Some(1_000)
                );
            })
            .unwrap();
    }

    #[test]
    fn multi_frame_bs_match_500_frames_and_zero_copy_subbin_slicer() {
        let mut rt = SchedulerRuntime::new(RealDriver::new());
        let parser_mod = build_multi_frame_protocol_parser_module();
        let slicer_mod = build_binary_frame_slicer_module();

        // Build 500 frames: `<<Type:8, Len:16/big, Payload:Len/binary>>`
        let mut stream = Vec::with_capacity(500 * 24);
        let mut expected_sum: i64 = 0;
        for i in 0..500usize {
            let ty = ((i % 7) + 1) as u8;
            let len = (10 + (i % 19)) as u16;
            stream.push(ty);
            stream.extend_from_slice(&len.to_be_bytes());
            stream.extend(core::iter::repeat_n((i & 0xFF) as u8, len as usize));
            expected_sum += (ty as i64) + (len as i64);
        }

        let parser_pid = rt.spawn_beam(parser_mod, RawWord::nil(), 48, 128);
        {
            let actor = rt.actors.get_mut(parser_pid).unwrap();
            let (bin_word, _) = actor
                .exec
                .heap
                .with_heap_mut(|h| alloc_binary_raw(h, &stream))
                .unwrap();
            actor.set_reg(0, bin_word);
        }

        let slicer_pid = rt.spawn_beam(slicer_mod, RawWord::nil(), 32, 64);
        {
            let actor = rt.actors.get_mut(slicer_pid).unwrap();
            let (bin_word, _) = actor
                .exec
                .heap
                .with_heap_mut(|h| alloc_binary_raw(h, &stream[..128]))
                .unwrap();
            actor.set_reg(0, bin_word);
        }

        rt.run_until_quiescent(64, 50_000);

        let parser = rt.actors.get(parser_pid).unwrap();
        assert_eq!(parser.status(), ActorStatus::Completed);
        assert!(
            parser.exec.heap.minor_gc_count > 10,
            "minor {} total {}",
            parser.exec.heap.minor_gc_count,
            parser.exec.heap.gc_count
        );
        parser
            .exec
            .heap
            .with_turn_read(parser.reg(0), |read, root| {
                assert_eq!(
                    read.tuple_element_1based(root, 1).unwrap().as_small(),
                    Some(500)
                );
                assert_eq!(
                    read.tuple_element_1based(root, 2).unwrap().as_small(),
                    Some(expected_sum)
                );
            })
            .unwrap();

        let slicer = rt.actors.get(slicer_pid).unwrap();
        slicer
            .exec
            .heap
            .with_turn_read(slicer.reg(0), |read, root| {
                let hdr_part = read.tuple_element_1based(root, 1).unwrap();
                let body_part = read.tuple_element_1based(root, 2).unwrap();
                assert_eq!(
                    read_binary(read, hdr_part).unwrap().as_slice(),
                    &stream[..16]
                );
                assert_eq!(
                    read_binary(read, body_part).unwrap().as_slice(),
                    &stream[16..128]
                );
            })
            .unwrap();
    }

    #[test]
    fn selective_receive_recv_mark_recv_set_skips_5000_noise_messages_in_o1() {
        let mut rt = SchedulerRuntime::new(RealDriver::new());
        let recv_mod = build_selective_recv_with_marker_module();
        let req_ref = RawWord::small(0x7777);
        let worker_pid = rt.spawn_beam(recv_mod, req_ref, 64, 128);

        // Pre-fill mailbox with 5,000 unrelated `{noise_id, noise_id * 3}` messages BEFORE
        // `recv_mark(0)` via `ActorTable::send_direct` (`[Option<Actor>]::get_disjoint_mut`)!
        let noise_sender = rt.spawn_beam(
            Arc::new(CodeModule::new(
                98,
                &[Insn::load_small(0, 0), Insn::ret(0)],
                Arc::from([RawWord::nil()]),
                &[],
                0,
            )),
            RawWord::nil(),
            64,
            64,
        );
        // Pop `noise_sender` from `run_queue` so `worker_pid` runs first on quiescence.
        let _ = rt.run_queue.pop_back();
        for i in 0..5_000i64 {
            let noise_tup = {
                let s = rt.actors.get_mut(noise_sender).unwrap();
                s.exec.heap.young_top = 0;
                s.exec
                    .heap
                    .try_alloc_tuple2(RawWord::small(i), RawWord::small(i.wrapping_mul(3)))
                    .unwrap()
            };
            let _ = rt
                .actors
                .send_direct(noise_sender, worker_pid, noise_tup, &mut rt.timer_wheel);
        }

        // First turn executes `recv_mark(0)`, `recv_set(0)`, sees 0 messages after marker, and parks!
        rt.run_until_quiescent(100, 10);
        assert_eq!(
            rt.actors.get(worker_pid).unwrap().status(),
            ActorStatus::WaitingRecv
        );

        // Spawn a sender that sends `{0x7777, 424242}` via `get_disjoint_mut` zero-slab `send_direct`!
        let sender_code = Arc::new(CodeModule::new(
            99,
            &[
                Insn::load_small(2, 0x7777),
                Insn::load_small(3, 424_242),
                Insn::tuple2(4, 2, 3),
                Insn::send(0, 4),
                Insn::ret(3),
            ],
            Arc::from([RawWord::nil()]),
            &[],
            0,
        ));
        let _sender = rt.spawn_beam(sender_code, worker_pid, 32, 32);
        rt.run_until_quiescent(100, 10);

        let worker = rt.actors.get(worker_pid).unwrap();
        assert_eq!(worker.status(), ActorStatus::Completed);
        assert_eq!(worker.reg(0), RawWord::small(424_242));
        // Because `recv_set(0)` jumped directly past all 5,000 noise messages in O(1),
        // total reductions consumed was tiny (`<= 5` reductions, NOT `>= 5,000`)!
        assert!(worker.hot.total_reds <= 10);
    }

    struct PolyglotRpcClient {
        server_pid: RawWord,
        phase: u8,
        pinned_reply: [RawWord; 1],
        observed_alias_before_timeout: u64,
        observed_alias_after_timeout: u64,
        got_down: bool,
    }

    impl AsyncActorBody for PolyglotRpcClient {
        fn poll_turn(&mut self, ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
            match self.phase {
                0 => {
                    self.observed_alias_before_timeout = ctx.reply_alias_token;
                    // First test deterministic timer timeout (`250 ms` on `SimDriver`) + alias invalidation!
                    self.phase = 1;
                    AsyncPoll::WaitTimerMs(250)
                }
                1 => {
                    let Some(msg) = ctx.recv_pop() else {
                        return AsyncPoll::WaitRecv;
                    };
                    assert_eq!(msg, RawWord::atom(ATOM_TIMEOUT));
                    self.observed_alias_after_timeout = ctx.reply_alias_token;
                    assert_ne!(
                        self.observed_alias_before_timeout,
                        self.observed_alias_after_timeout
                    );

                    // Now send `{self_pid, 21}` to the BEAM server actor!
                    let req = ctx
                        .heap
                        .try_alloc_tuple2(ctx.pid, RawWord::small(21))
                        .unwrap();
                    ctx.send(self.server_pid, req);
                    self.phase = 2;
                    AsyncPoll::WaitRecv
                }
                2 => {
                    let Some(reply) = ctx.recv_pop() else {
                        return AsyncPoll::WaitRecv;
                    };
                    self.pinned_reply[0] = reply;
                    self.phase = 3;
                    AsyncPoll::WaitRecv
                }
                3 => {
                    let Some(down) = ctx.recv_pop() else {
                        return AsyncPoll::WaitRecv;
                    };
                    let ok = ctx
                        .heap
                        .with_turn_read(down, |read, bw| {
                            Some(
                                read.tuple_element_1based(bw, 1)?.as_atom() == Some(ATOM_DOWN)
                                    && read.tuple_element_1based(bw, 3)?.as_atom()
                                        == Some(ATOM_PROCESS)
                                    && read.tuple_element_1based(bw, 4)?.raw() == self.server_pid
                                    && read.tuple_element_1based(bw, 5)?.as_atom()
                                        == Some(ATOM_NORMAL),
                            )
                        })
                        .flatten()
                        .unwrap_or(false);
                    assert!(ok);
                    self.got_down = true;
                    AsyncPoll::Ready(self.pinned_reply[0])
                }
                _ => AsyncPoll::Ready(self.pinned_reply[0]),
            }
        }

        fn pinned_roots_mut(&mut self) -> &mut [RawWord] {
            &mut self.pinned_reply
        }
    }

    #[test]
    fn polyglot_beam_and_rust_async_actor_with_sim_driver_virtual_clock_and_monitor_down() {
        let mut rt = SchedulerRuntime::new(SimDriver::new(1_000, true));

        // BEAM server receives `{ClientPid, Val}`, computes `Val * 2`, sends `{:ok, Val * 2}` back, and exits `:normal`!
        let beam_server_mod = Arc::new(CodeModule::new(
            50,
            &[
                Insn::recv_peek_or_wait(0, 5_000),
                Insn::get_tuple_elem(1, 0, 1),
                Insn::get_tuple_elem(2, 0, 2),
                Insn::add_small(3, 2, 2),
                Insn::load_atom(4, ATOM_OK),
                Insn::tuple2(5, 4, 3),
                Insn::send(1, 5),
                Insn::ret(5),
            ],
            Arc::from([RawWord::nil()]),
            &[],
            0,
        ));

        let server_pid = rt.spawn_beam(beam_server_mod, RawWord::nil(), 32, 64);
        let client_pid = rt.spawn_rust_async(
            Box::new(PolyglotRpcClient {
                server_pid,
                phase: 0,
                pinned_reply: [RawWord::nil()],
                observed_alias_before_timeout: 0,
                observed_alias_after_timeout: 0,
                got_down: false,
            }),
            32,
            64,
        );
        rt.monitor(client_pid, server_pid).unwrap();

        // `SimDriver` automatically advances the virtual clock from `1_000 ms` to
        // `1_250 ms` across the timer epoch, and the test asserts the virtual
        // epochs rather than elapsed wall time.
        rt.run_until_quiescent(100, 100);
        assert_eq!(rt.driver.virtual_ms, 1_250);
        assert_eq!(rt.driver.wake_epochs_ms, vec![1_250]);

        let client = rt.actors.get(client_pid).unwrap();
        assert_eq!(client.status(), ActorStatus::Completed);
        client
            .exec
            .heap
            .with_turn_read(client.reg(0), |read, bw| {
                assert_eq!(
                    read.tuple_element_1based(bw, 1).unwrap().as_atom(),
                    Some(ATOM_OK)
                );
                assert_eq!(
                    read.tuple_element_1based(bw, 2).unwrap().as_small(),
                    Some(42)
                );
            })
            .unwrap();
    }
}
