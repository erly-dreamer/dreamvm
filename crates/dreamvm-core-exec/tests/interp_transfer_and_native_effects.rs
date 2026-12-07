#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! The interpreter's transfer, growth and collection reporting contracts, and the
//! polyglot driver's native-effect delivery.
//!
//! The interpreter tests run synthetic and hand-assembled instruction streams in a
//! hand-built turn environment, because the failure each pins (a code image that is
//! gone, a record shorter than its descriptor, a quota that refuses a growth) cannot be
//! produced by a well-formed `.beam`. The native-effect tests run on a `SimCluster`.

use core::future::Future;
use core::pin::pin;
use core::task::Poll;
use std::sync::Arc;

use dreamvm_core_actor::system_monitor::{GcWatch, arm_gc, disarm_gc};
use dreamvm_core_actor::{
    CallAction, CastAction, ColdSuspendedState, DetachedTerm, GenCallFrom, LocalTimerWheel,
    MailboxQueue, ServiceCtx, TurnKind, TurnOutcome, TypedGenServer, XRegFile, gate_bits,
};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{
    CALL_FRAME_BEAM_MARKER, CallFrame, CodeModule, CodeServer, ExportRedirect,
    FAULT_BAD_CALL_FRAME, FAULT_BAD_TUPLE_ELEM, FAULT_UNCAUGHT_EXCEPTION, Insn, JumpTableDesc,
    NUM_F_REGS, Op16, Opcode, Reg16, UpdateRecordDesc, unpack_on_load_trap_payload,
};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::interp::{
    InterpTurnEnv, copy_record_source, gc_turn_roots, gc_turn_roots_full,
    has_isolate_quota_refusal, reserve_stack_words, run_turn_with_kernel_osr_tracked,
};
use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};
use dreamvm_core_heap::{Code, OriginAlloc, Processes, RegionOwner};
use dreamvm_core_word::{ATOM_BADRECORD, AtomTable, RawWord};

/// Everything an [`InterpTurnEnv`] borrows, owned by one synthetic process.
struct Rig {
    module: Arc<CodeModule>,
    xregs: XRegFile,
    fregs: [f64; NUM_F_REGS],
    heap: RegionOwner,
    gc_reds: u32,
    mailbox: MailboxQueue,
    wheel: LocalTimerWheel,
    outbox: Vec<dreamvm_core_actor::OutboundMsg>,
    active_mod_id: u32,
    call_frames: Vec<CallFrame, OriginAlloc<Processes>>,
    catch_frames: Vec<dreamvm_core_code::CatchFrame, OriginAlloc<Processes>>,
    saved_words: Vec<RawWord, OriginAlloc<Processes>>,
    cold: Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    pc: u32,
    reds: u32,
    msg_head: u32,
    save_cursor: u32,
    y_mark: usize,
    ic_table: Vec<u32>,
}

impl Rig {
    fn new(module: CodeModule) -> Self {
        Self::of(Arc::new(module))
    }

    /// A process running `module`, which other processes (and the code server) may share.
    fn of(module: Arc<CodeModule>) -> Self {
        Self {
            ic_table: vec![0; module.ic_count],
            module,
            xregs: XRegFile::new(),
            fregs: [0.0; NUM_F_REGS],
            heap: RegionOwner::with_capacity(256, 0),
            gc_reds: 0,
            mailbox: MailboxQueue::new(),
            wheel: LocalTimerWheel::new(0),
            outbox: Vec::new(),
            active_mod_id: 0,
            call_frames: Vec::new_in(OriginAlloc::new()),
            catch_frames: Vec::new_in(OriginAlloc::new()),
            saved_words: Vec::new_in(OriginAlloc::new()),
            cold: Some(ColdSuspendedState::new_empty()),
            pc: 0,
            reds: 100_000,
            msg_head: 0,
            save_cursor: 0,
            y_mark: 0,
        }
    }

    fn with_env<R>(
        &mut self,
        code_server: Option<&CodeServer>,
        f: impl FnOnce(&mut InterpTurnEnv<'_, '_>) -> R,
    ) -> R {
        let mut env = InterpTurnEnv {
            raising_bif: None,
            self_pid: RawWord::local_pid(0, 0, 1),
            regs: self.xregs.regs(),
            x_window: 16,
            fregs: &mut self.fregs,
            heap: &mut self.heap,
            gc_reductions: &mut self.gc_reds,
            mailbox: &mut self.mailbox,
            timer_wheel: &mut self.wheel,
            outbox: &mut self.outbox,
            module: &self.module,
            active_mod_id: &mut self.active_mod_id,
            code_server,
            atoms: None,
            call_frames: &mut self.call_frames,
            catch_frames: &mut self.catch_frames,
            saved_words: &mut self.saved_words,
            cold_suspended: &mut self.cold,
            pc: &mut self.pc,
            reductions_left: &mut self.reds,
            msg_head: &mut self.msg_head,
            save_cursor: &mut self.save_cursor,
            young_stack_watermark: &mut self.y_mark,
            ic_table: &mut self.ic_table,
        };
        f(&mut env)
    }

    fn run_turn(
        &mut self,
        code_server: Option<&CodeServer>,
        allow_osr: bool,
    ) -> (TurnOutcome, bool) {
        self.with_env(code_server, |env| {
            let mut osr_yielded = false;
            let out = run_turn_with_kernel_osr_tracked(env, None, allow_osr, &mut osr_yielded);
            (out, osr_yielded)
        })
    }
}

fn plain_module(insns: &[Insn]) -> CodeModule {
    CodeModule::new(1, insns, [RawWord::nil()], &[RawWord::nil()], 0)
}

// ---------------------------------------------------------------------------
// Synthetic `SelectValJump` backedges feed tier-up like the other backedges.
// ---------------------------------------------------------------------------

fn select_val_loop() -> CodeModule {
    // `x1 = 0` selects pc 0 from the table, which is behind the jump.
    let table = JumpTableDesc::dense_int(0, &[0], 0);
    CodeModule::with_tables(
        1,
        &[Insn::load_small(1, 0), Insn::select_val_jump(1, 0)],
        [RawWord::nil()],
        &[RawWord::nil()],
        vec![table],
        &[],
        0,
    )
}

#[test]
fn a_backward_select_val_jump_offers_the_turn_to_native_code() {
    let mut rig = Rig::new(select_val_loop());
    let (out, osr_yielded) = rig.run_turn(None, true);
    assert_eq!(out, TurnOutcome::YIELD);
    assert!(
        osr_yielded,
        "the loop warmed its function: the edge must offer OSR"
    );
    assert!(
        rig.reds > 0,
        "an OSR yield leaves the unspent budget to native code"
    );
}

#[test]
fn a_backward_select_val_jump_runs_the_budget_out_when_osr_is_off() {
    let mut rig = Rig::new(select_val_loop());
    let (out, osr_yielded) = rig.run_turn(None, false);
    assert_eq!(out, TurnOutcome::YIELD);
    assert!(!osr_yielded);
    assert_eq!(rig.reds, 0);
}

/// Lowered `BSelectVal` / `BSelectTupleArity` at pc 1 select pc 0 for the value in `x0`.
fn lowered_select_loop(opcode: Opcode, table: JumpTableDesc) -> CodeModule {
    CodeModule::with_tables(
        1,
        &[
            Insn::load_small(0, 0),
            Insn::pack_ri32(opcode, 0, Op16::x_reg(0).0, 0),
        ],
        [RawWord::nil()],
        &[RawWord::nil()],
        vec![table],
        &[],
        0,
    )
}

fn lowered_select_loops() -> [(&'static str, CodeModule); 2] {
    [
        (
            "BSelectVal",
            lowered_select_loop(Opcode::BSelectVal, JumpTableDesc::dense_int(0, &[0], 0)),
        ),
        (
            // `x0 = 0` is not a tuple, so the table's failure target is taken.
            "BSelectTupleArity",
            lowered_select_loop(
                Opcode::BSelectTupleArity,
                JumpTableDesc::tuple_arity(vec![(2, 1)], 0),
            ),
        ),
    ]
}

#[test]
fn a_backward_lowered_select_offers_the_turn_to_native_code() {
    for (name, module) in lowered_select_loops() {
        let mut rig = Rig::new(module);
        let (out, osr_yielded) = rig.run_turn(None, true);
        assert_eq!(out, TurnOutcome::YIELD, "{name}");
        assert!(osr_yielded, "{name}: the edge must offer OSR");
        assert!(rig.reds > 0, "{name}: an OSR yield keeps the budget");
    }
}

#[test]
fn a_backward_lowered_select_runs_the_budget_out_when_osr_is_off() {
    for (name, module) in lowered_select_loops() {
        let mut rig = Rig::new(module);
        let (out, osr_yielded) = rig.run_turn(None, false);
        assert_eq!(out, TurnOutcome::YIELD, "{name}");
        assert!(!osr_yielded, "{name}");
        assert_eq!(rig.reds, 0, "{name}");
    }
}

// ---------------------------------------------------------------------------
// `BReturn` never pairs the callee's image with the caller's return address.
// ---------------------------------------------------------------------------

#[test]
fn a_return_to_a_vanished_caller_image_faults_in_place() {
    let mut rig = Rig::new(plain_module(&[Insn::pack(Opcode::BReturn, 0, 0, 0, 0)]));
    rig.active_mod_id = 3;
    rig.call_frames.push(CallFrame {
        caller_mod_id: 7,
        ret_pc: 0,
        saved_base: 0,
        ret_dst: CALL_FRAME_BEAM_MARKER,
        saved_count: 0,
    });
    let code_server = CodeServer::new();
    let (out, _) = rig.run_turn(Some(&code_server), false);
    assert_eq!(out, TurnOutcome::fault(FAULT_BAD_CALL_FRAME));
    assert_eq!(rig.active_mod_id, 3, "the callee keeps its own id");
}

// ---------------------------------------------------------------------------
// `BUpdateRecord` publishes only a complete update.
// ---------------------------------------------------------------------------

/// `x0 = {1, 2}`, then `x0 = x0#{offset := 9}` for one update at `offset` of a record
/// declared to have `size` fields.
fn update_record_module(size: u32, offset: u32) -> CodeModule {
    update_record_module_from(size, offset, Op16::x_reg(0))
}

/// Like [`update_record_module`], but the update reads its source from `src`.
fn update_record_module_from(size: u32, offset: u32, src: Op16) -> CodeModule {
    let mut updates = Vec::with_capacity_in(1, OriginAlloc::<Code>::new());
    updates.push((offset, Op16::small_imm14(9)));
    let mut module = plain_module(&[
        Insn::load_small(1, 1),
        Insn::load_small(2, 2),
        Insn::tuple2(0, 1, 2),
        Insn::pack_ri32(Opcode::BUpdateRecord, 0, Reg16::x(0).0, 0),
        Insn::ret(0),
    ]);
    module.update_records.push(UpdateRecordDesc {
        size,
        src,
        updates: updates.into_boxed_slice(),
    });
    module
}

#[test]
fn a_record_update_inside_the_tuple_replaces_the_field() {
    let mut rig = Rig::new(update_record_module(2, 2));
    let (out, _) = rig.run_turn(None, false);
    assert_eq!(out.kind, TurnKind::Completed);
    let word = RawWord(out.payload);
    let fields = rig
        .heap
        .with_turn_read(word, |read, root| {
            (1..=2)
                .map(|i| {
                    read.tuple_element_1based(root, i)
                        .and_then(|e| e.raw().as_small())
                })
                .collect::<Vec<_>>()
        })
        .expect("the result is a tuple");
    assert_eq!(fields, [Some(1), Some(9)]);
}

#[test]
fn a_record_update_past_the_tuple_faults_instead_of_dropping_the_field() {
    // The loader never admits an offset beyond the declared size; a hand-built descriptor can.
    let mut rig = Rig::new(update_record_module(2, 3));
    let (out, _) = rig.run_turn(None, false);
    assert_eq!(out, TurnOutcome::fault(FAULT_BAD_TUPLE_ELEM));
}

#[test]
fn a_record_update_of_an_integer_is_a_badrecord_even_when_word_zero_is_a_tuple() {
    // `x0 = {1, 2}` is the first thing on the young heap, so the integer `0`, read as a heap
    // coordinate, would land on a header of the declared arity. It is not a tuple.
    let mut rig = Rig::new(update_record_module_from(2, 1, Op16::small_imm14(0)));
    let (out, _) = rig.run_turn(None, false);
    assert_eq!(out, TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION));
    // The JIT's `BUpdateRecord` helper reads its source through `copy_record_source` too, so
    // the refusal holds for both engines. The heap still holds `{1, 2}` at word zero.
    let desc = rig.module.update_records[0].clone();
    let refused = rig.with_env(None, |env| copy_record_source(env, &desc));
    assert_eq!(refused.err(), Some(RawWord::small(0)));
    let mut rig = Rig::new(update_record_module(2, 1));
    rig.run_turn(None, false);
    let desc = rig.module.update_records[0].clone();
    let copied = rig.with_env(None, |env| copy_record_source(env, &desc));
    assert!(
        copied.is_ok(),
        "a real tuple of the declared size is copied"
    );
}

#[test]
fn the_loader_keeps_the_declared_record_size_of_an_update() {
    // `update_record_test` updates `#point{x, y, z}`, a 4-tuple, in every function.
    let bytes = include_bytes!("../../dreamvm-test-support/fixtures/update_record_test.beam");
    let module = load_beam_module(bytes, &AtomTable::with_bootstrap()).unwrap();
    assert!(!module.update_records.is_empty());
    assert!(module.update_records.iter().all(|desc| desc.size == 4));
}

/// The fields of the `{badrecord, Src}` reason an uncaught `error` left in `x1`.
fn badrecord_source_fields(rig: &mut Rig) -> Vec<Option<i64>> {
    let reason = rig.xregs.regs()[1];
    rig.heap
        .with_turn_read(reason, |read, root| {
            assert_eq!(
                read.tuple_element_1based(root, 1).map(|e| e.raw()),
                Some(RawWord::atom(ATOM_BADRECORD))
            );
            let src = read.tuple_element_1based(root, 2).expect("the source");
            (1..=2)
                .map(|i| {
                    read.tuple_element_1based(src, i)
                        .and_then(|e| e.raw().as_small())
                })
                .collect()
        })
        .expect("the reason is a tuple")
}

#[test]
fn a_record_update_of_a_smaller_declared_size_is_a_badrecord() {
    // The source is `{1, 2}` and offset 1 fits it, but the record is declared as 1 field.
    let mut rig = Rig::new(update_record_module(1, 1));
    let (out, _) = rig.run_turn(None, false);
    assert_eq!(out, TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION));
    assert_eq!(badrecord_source_fields(&mut rig), [Some(1), Some(2)]);
}

#[test]
fn a_record_update_of_a_larger_declared_size_is_a_badrecord() {
    // Offset 2 fits the `{1, 2}` source, but the record is declared as 3 fields.
    let mut rig = Rig::new(update_record_module(3, 2));
    let (out, _) = rig.run_turn(None, false);
    assert_eq!(out, TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION));
    assert_eq!(badrecord_source_fields(&mut rig), [Some(1), Some(2)]);
}

// ---------------------------------------------------------------------------
// A collection the quota pressures still reports like any other.
// ---------------------------------------------------------------------------

#[test]
fn a_collection_under_quota_pressure_is_counted_and_billed() {
    let mut rig = Rig::new(plain_module(&[Insn::ret(0)]));
    let code_server = CodeServer::new();
    let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_total_bytes: 1,
        ..IsolateMemoryQuota::default()
    });
    with_isolate_quota(Some(&acct), || {
        rig.with_env(Some(&code_server), |env| gc_turn_roots_full(env, 1, true));
    });
    assert_eq!(
        code_server.garbage_collection_stats().0,
        1,
        "the code server's statistics saw the collection"
    );
    assert!(rig.gc_reds > 0, "the collection's cost waits for billing");
}

#[test]
fn a_collection_under_quota_pressure_is_reported_to_the_system_monitor() {
    let mut rig = Rig::new(plain_module(&[Insn::ret(0)]));
    let acct = quota_of(1);
    arm_gc(GcWatch {
        large_heap: 1,
        ..GcWatch::default()
    });
    with_isolate_quota(Some(&acct), || {
        rig.with_env(None, |env| gc_turn_roots(env, None, 1));
    });
    let events = disarm_gc();
    assert_eq!(events.len(), 1, "the large heap was reported: {events:?}");
    assert!(events[0].large_heap.is_some());
}

#[test]
fn a_hibernation_style_shrink_is_not_reported_to_the_system_monitor() {
    let mut rig = Rig::new(plain_module(&[Insn::ret(0)]));
    arm_gc(GcWatch {
        large_heap: 1,
        ..GcWatch::default()
    });
    rig.with_env(None, |env| gc_turn_roots_full(env, 1, true));
    assert!(disarm_gc().is_empty());
}

// ---------------------------------------------------------------------------
// Stack growth admits the extent the stack's allocation grows by.
// ---------------------------------------------------------------------------

/// The extent of a first growth: the stack's minimum capacity, in bytes.
const FIRST_GROWTH_BYTES: usize = 4 * 8;

fn quota_of(max_total_bytes: usize) -> Arc<IsolateQuotaAccount> {
    IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_total_bytes,
        ..IsolateMemoryQuota::default()
    })
}

#[test]
fn stack_growth_charges_exactly_what_it_allocates() {
    let mut rig = Rig::new(plain_module(&[Insn::ret(0)]));
    let acct = quota_of(FIRST_GROWTH_BYTES);
    with_isolate_quota(Some(&acct), || {
        rig.with_env(None, |env| {
            reserve_stack_words(env, 3);
            assert!(!has_isolate_quota_refusal(env));
        });
    });
    assert_eq!(rig.saved_words.capacity() * 8, FIRST_GROWTH_BYTES);
    assert_eq!(acct.total_live_bytes(), FIRST_GROWTH_BYTES);
}

#[test]
fn a_first_growth_of_one_to_four_words_fits_the_four_word_extent() {
    for need in 1..=4 {
        let mut rig = Rig::new(plain_module(&[Insn::ret(0)]));
        let acct = quota_of(FIRST_GROWTH_BYTES);
        with_isolate_quota(Some(&acct), || {
            rig.with_env(None, |env| {
                reserve_stack_words(env, need);
                assert!(!has_isolate_quota_refusal(env), "{need} words");
            });
        });
        assert_eq!(rig.saved_words.capacity() * 8, FIRST_GROWTH_BYTES);
    }
}

#[test]
fn a_stack_with_room_asks_the_quota_for_nothing() {
    let mut rig = Rig::new(plain_module(&[Insn::ret(0)]));
    rig.saved_words.reserve_exact(4);
    let acct = quota_of(0);
    with_isolate_quota(Some(&acct), || {
        rig.with_env(None, |env| {
            reserve_stack_words(env, 4);
            assert!(!has_isolate_quota_refusal(env));
        });
    });
    assert_eq!(acct.total_live_bytes(), 0);
}

#[test]
fn stack_growth_is_refused_before_it_allocates_past_the_quota() {
    let mut rig = Rig::new(plain_module(&[Insn::ret(0)]));
    let acct = quota_of(FIRST_GROWTH_BYTES - 1);
    with_isolate_quota(Some(&acct), || {
        rig.with_env(None, |env| {
            reserve_stack_words(env, 3);
            assert!(has_isolate_quota_refusal(env));
        });
    });
    assert_eq!(
        rig.saved_words.capacity(),
        0,
        "a refused growth allocates nothing"
    );
    assert_eq!(acct.total_live_bytes(), 0);
}

// ---------------------------------------------------------------------------
// A redirected export is keyed to the module that answers it.
// ---------------------------------------------------------------------------

const REQUESTED: u32 = 40;
const ANSWERING: u32 = 41;
const FUN: u32 = 42;

fn answering_module() -> CodeModule {
    let mut answering = CodeModule::new(
        ANSWERING,
        &[Insn::pack(Opcode::BReturn, 0, 0, 0, 0)],
        [RawWord::nil()],
        &[RawWord::nil()],
        0,
    );
    answering.exports.insert((FUN, 0), 0);
    answering
}

/// A code server where `REQUESTED:FUN/0` is answered by `ANSWERING:FUN/0`.
fn redirecting_code_server() -> CodeServer {
    let code_server = CodeServer::new();
    code_server.set_export_redirect(ExportRedirect {
        module: REQUESTED,
        functions: vec![(FUN, 0)],
        target_module: ANSWERING,
    });
    code_server
}

/// A caller whose only instruction is a tail call to `REQUESTED:FUN/0`.
fn requested_caller_rig() -> Rig {
    let mut caller = CodeModule::new_ext_call_trampoline(REQUESTED, FUN, 0);
    caller.name_atom = 43;
    let mut rig = Rig::new(caller);
    rig.active_mod_id = u32::MAX;
    rig
}

#[test]
fn a_redirected_export_is_cached_under_the_answering_modules_epoch() {
    let mut code_server = redirecting_code_server();
    code_server.register_module(CodeModule::new(
        REQUESTED,
        &[Insn::ret(0)],
        [RawWord::nil()],
        &[RawWord::nil()],
        0,
    ));
    code_server.register_module(answering_module());
    let (answering_id, _) = code_server.resolve_export(REQUESTED, FUN, 0).unwrap();

    let mut rig = requested_caller_rig();
    let (out, _) = rig.run_turn(Some(&code_server), false);
    assert_eq!(
        out.kind,
        TurnKind::Completed,
        "the redirect answered: {out:?}"
    );
    assert_eq!(
        rig.module.export_ics[0].probe(code_server.module_epoch_of(ANSWERING)),
        Some((answering_id, 0)),
        "the answering module's reload moves the epoch the cache is fresh under"
    );
}

fn requested_module() -> CodeModule {
    let mut requested = CodeModule::new(
        REQUESTED,
        &[Insn::ret(0)],
        [RawWord::nil()],
        &[RawWord::nil()],
        0,
    );
    requested.exports.insert((FUN, 0), 0);
    requested
}

#[test]
fn installing_a_redirect_retargets_a_call_site_that_was_already_warm() {
    let mut code_server = CodeServer::new();
    code_server.register_module(requested_module());
    code_server.register_module(answering_module());
    let mut caller = CodeModule::new_ext_call_trampoline(REQUESTED, FUN, 0);
    caller.name_atom = 43;
    let caller = code_server.register_module(caller);
    let (requested_id, _) = code_server.resolve_export(REQUESTED, FUN, 0).unwrap();
    assert_eq!(
        code_server.module_epoch_of(REQUESTED),
        code_server.module_epoch_of(ANSWERING),
        "the two modules share an epoch value, so the epoch alone cannot tell them apart"
    );

    let mut rig = Rig::of(caller.clone());
    rig.active_mod_id = u32::MAX;
    assert_eq!(
        rig.run_turn(Some(&code_server), false).0.kind,
        TurnKind::Completed
    );
    assert_eq!(
        caller.export_ics[0].probe(code_server.module_epoch_of(REQUESTED)),
        Some((requested_id, 0)),
        "the site is warm on the requested module's own export"
    );

    code_server.set_export_redirect(ExportRedirect {
        module: REQUESTED,
        functions: vec![(FUN, 0)],
        target_module: ANSWERING,
    });
    let (answering_id, _) = code_server.resolve_export(REQUESTED, FUN, 0).unwrap();
    assert_ne!(answering_id, requested_id);
    let mut rig = Rig::of(caller.clone());
    rig.active_mod_id = u32::MAX;
    assert_eq!(
        rig.run_turn(Some(&code_server), false).0.kind,
        TurnKind::Completed
    );
    assert_eq!(
        rig.active_mod_id, answering_id,
        "the call entered the answering module"
    );

    // Reloading the answering module moves the epoch the redirected site is fresh under.
    code_server.register_module(answering_module());
    let (reloaded_id, _) = code_server.resolve_export(REQUESTED, FUN, 0).unwrap();
    assert_ne!(reloaded_id, answering_id);
    let mut rig = Rig::of(caller.clone());
    rig.active_mod_id = u32::MAX;
    assert_eq!(
        rig.run_turn(Some(&code_server), false).0.kind,
        TurnKind::Completed
    );
    assert_eq!(
        rig.active_mod_id, reloaded_id,
        "the site followed the reload"
    );
}

#[test]
fn a_dynamic_apply_redirected_to_a_module_with_a_pending_on_load_parks_on_that_module() {
    let mut code_server = redirecting_code_server();
    code_server
        .stage_on_load(answering_module(), RawWord::local_pid(0, 0, 2))
        .unwrap();
    let mut applier = CodeModule::new(
        43,
        &[Insn::pack_rrr(Opcode::BApply, 0, 1, 0, 0)],
        [RawWord::nil()],
        &[RawWord::nil()],
        0,
    );
    applier.name_atom = 43;
    let mut rig = Rig::new(applier);
    rig.active_mod_id = u32::MAX;
    rig.xregs.regs()[0] = RawWord::atom(REQUESTED);
    rig.xregs.regs()[1] = RawWord::atom(FUN);
    let (out, _) = rig.run_turn(Some(&code_server), false);
    assert_eq!(out.kind, TurnKind::Trap, "{out:?}");
    assert_eq!(unpack_on_load_trap_payload(out.payload), Some(ANSWERING));
}

#[test]
fn a_call_redirected_to_a_module_with_a_pending_on_load_parks_on_that_module() {
    let mut code_server = redirecting_code_server();
    code_server
        .stage_on_load(answering_module(), RawWord::local_pid(0, 0, 2))
        .unwrap();
    assert!(code_server.has_pending_on_load(ANSWERING));
    assert!(!code_server.has_pending_on_load(REQUESTED));

    let mut rig = requested_caller_rig();
    let (out, _) = rig.run_turn(Some(&code_server), false);
    assert_eq!(out.kind, TurnKind::Trap, "{out:?}");
    assert_eq!(
        unpack_on_load_trap_payload(out.payload),
        Some(ANSWERING),
        "the caller waits on the module whose on_load is pending"
    );
}

// ---------------------------------------------------------------------------
// Polyglot native effects.
// ---------------------------------------------------------------------------

fn sim() -> SimCluster {
    SimCluster::with_code_and_atoms(
        1,
        0xEFFEC7,
        Arc::new(CodeServer::new()),
        Arc::new(AtomTable::with_bootstrap()),
    )
}

fn received_atom(sim: &SimCluster, pid: RawWord) -> Option<u32> {
    match sim.completed_record(pid)?.normal_return.as_ref()? {
        DetachedTerm::Immediate(w) => w.as_atom(),
        _ => None,
    }
}

/// A service that applies a function with too many arguments to a `.beam` export and
/// reports the outcome to `report_to` from its completion callback.
struct ApplyReporter {
    report_to: RawWord,
    args: usize,
}

impl TypedGenServer for ApplyReporter {
    type CallReq = (RawWord, i64);
    type CallReply = (RawWord, i64);
    type CastMsg = i64;

    fn handle_call(
        &mut self,
        _from: &GenCallFrom,
        _req: Self::CallReq,
        _ctx: &mut ServiceCtx<'_>,
    ) -> CallAction<Self::CallReply> {
        CallAction::Defer
    }

    fn handle_info(&mut self, _msg: RawWord, ctx: &mut ServiceCtx<'_>) -> CastAction {
        ctx.request_apply_beam("no_such_module", "f", vec![RawWord::nil(); self.args], true);
        CastAction::Continue
    }

    fn on_apply_complete(
        &mut self,
        _outcome: dreamvm_core_actor::BoundaryOutcome,
        ctx: &mut ServiceCtx<'_>,
    ) {
        ctx.send(self.report_to, &RawWord::atom(dreamvm_core_word::ATOM_OK));
    }
}

#[test]
fn a_rejected_same_pid_apply_still_delivers_the_callbacks_send() {
    let mut sim = sim();
    let receiver = sim.spawn_async_future(|handle| async move {
        match handle.recv().await {
            DetachedTerm::Immediate(w) => w,
            other => panic!("unexpected report {other:?}"),
        }
    });
    sim.run_until_quiescent(32, 2_000);
    // 256 arguments do not fit an arity, so the driver rejects the apply itself.
    let service = sim.spawn_service(ApplyReporter {
        report_to: receiver,
        args: 256,
    });
    sim.spawn_async_future(move |handle| async move {
        handle.send(
            dreamvm_core_actor::SentTo::Process(service),
            DetachedTerm::immediate(RawWord::atom(dreamvm_core_word::ATOM_OK)),
        );
        RawWord::atom(dreamvm_core_word::ATOM_OK)
    });
    sim.run_until_quiescent(64, 8_000);
    assert_eq!(
        received_atom(&sim, receiver),
        Some(dreamvm_core_word::ATOM_OK),
        "the callback's send reached its target"
    );
}

#[test]
fn an_alias_reply_hop_names_the_live_owner_with_its_generation() {
    let mut sim = sim();
    // Turn slots over until a receiver lands in a reused slot, which has a nonzero
    // generation. A generation-zero projection would name a different process.
    let (receiver, sched, slot_idx) = {
        let mut found = None;
        for _ in 0..8 {
            let pid = sim
                .spawn_async_future(|_| async move { RawWord::atom(dreamvm_core_word::ATOM_OK) });
            sim.run_until_quiescent(32, 2_000);
            let next = sim.spawn_async_future(|handle| async move {
                let _ = handle.recv().await;
                RawWord::atom(dreamvm_core_word::ATOM_OK)
            });
            sim.run_until_quiescent(32, 2_000);
            let (sched, generation, slot_idx) = next.as_pid().expect("pid");
            if generation != 0 {
                found = Some((next, sched, slot_idx));
                break;
            }
            let _ = pid;
        }
        found.expect("slot reuse produced a nonzero generation")
    };
    let alias_ref = sim.dir.pack_local_alias_ref(receiver, true, false);
    sim.shards[sched as usize]
        .slots
        .get_mut(slot_idx as usize)
        .and_then(Option::as_mut)
        .expect("receiver actor")
        .register_alias(alias_ref);

    // The sender sleeps first, so its actor exists to be armed before it replies. A
    // message would not do: receiving one without a token resets the actor's own.
    let sender = sim.spawn_async_future(move |handle| async move {
        handle.sleep_ms(50).await;
        handle.alias_send(alias_ref, DetachedTerm::immediate(RawWord::small(1)));
        RawWord::atom(dreamvm_core_word::ATOM_OK)
    });
    // One turn: the sender's first poll parks it on its timer.
    sim.run_until_quiescent(32, 1);
    assert!(
        !sim.has_completed_record(sender),
        "the sender is still asleep"
    );
    let origin = sender;
    let token = sim
        .dir
        .causal_contexts
        .mint_context("alias-reply", 0, 0, origin, 0);
    let (s_sched, _, s_slot) = sender.as_pid().expect("sender pid");
    {
        let actor = sim.shards[s_sched as usize]
            .slots
            .get_mut(s_slot as usize)
            .and_then(Option::as_mut)
            .expect("sender actor");
        actor.hot.gates |= gate_bits::SEQ_CAUSAL;
        actor.cold_mut().causal_token = Some(Box::new(token));
    }
    sim.run_until_quiescent(32, 2_000);

    let record = sim
        .dir
        .causal_contexts
        .get_for_token(&token)
        .expect("the context is retained");
    let hop = record
        .hops
        .iter()
        .find(|h| h.note == "rust_alias_reply")
        .expect("the alias reply recorded a hop");
    assert_eq!(hop.to_pid, receiver);
}

// ---------------------------------------------------------------------------
// Concurrent same-pid applies run one at a time and each future gets its own result.
// ---------------------------------------------------------------------------

/// `w1_apply_probe:plus_one/1`, compiled from `sources/w1_apply_probe.erl`.
const APPLY_PROBE_BEAM: &[u8] = include_bytes!("../fixtures/w1_apply_probe.beam");

#[test]
fn two_polled_same_pid_applies_complete_in_order_with_their_own_results() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim =
        SimCluster::with_code_and_atoms(1, 0xA991, Arc::new(CodeServer::new()), Arc::clone(&atoms));
    sim.load_beam_module(
        load_beam_module(APPLY_PROBE_BEAM, &atoms).unwrap(),
        4000,
        400_000,
    )
    .unwrap();

    let pid = sim.spawn_async_future(|handle| async move {
        let arg = |n: i64| vec![DetachedTerm::immediate(RawWord::small(n))];
        // Both futures are polled before either completes, so both queue their request.
        let mut first = pin!(handle.apply_beam_caught("w1_apply_probe", "plus_one", arg(1)));
        let mut second = pin!(handle.apply_beam_caught("w1_apply_probe", "plus_one", arg(10)));
        let (mut a, mut b) = (None, None);
        core::future::poll_fn(|cx| {
            if a.is_none()
                && let Poll::Ready(v) = first.as_mut().poll(cx)
            {
                a = Some(v);
            }
            if b.is_none()
                && let Poll::Ready(v) = second.as_mut().poll(cx)
            {
                b = Some(v);
            }
            if a.is_some() && b.is_some() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        let small = |r: Option<Result<DetachedTerm, _>>| match r {
            Some(Ok(DetachedTerm::Immediate(w))) => w.as_small().unwrap(),
            _ => -1,
        };
        RawWord::small(small(a) * 100 + small(b))
    });
    sim.run_until_quiescent(256, 40_000);
    let record = sim.completed_record(pid).expect("the body finished");
    let Some(DetachedTerm::Immediate(w)) = &record.normal_return else {
        panic!("body did not return a small: {record:?}");
    };
    assert_eq!(
        w.as_small(),
        Some(2 * 100 + 11),
        "each apply kept its own result"
    );
}
