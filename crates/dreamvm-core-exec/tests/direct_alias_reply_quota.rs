#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! A same-scheduler alias reply obeys the isolate mailbox-depth quota exactly
//! like the queued fold: the scheduler's direct writer bails out to the fold,
//! which refuses the ordinary message and records the refusal.

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_actor::kernel::alloc_local_ref_on_owner;
use dreamvm_core_actor::kernel::pack_alias_ref_id;
use dreamvm_core_code::CodeServer;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::quota::{
    IsolateMemoryQuota, IsolateQuotaAccount, IsolateQuotaKind, with_isolate_quota,
};
use dreamvm_core_word::{AtomTable, RawWord};
use std::sync::Arc;

/// The receiver waits for a message across its turn budget and reports
/// whether one arrived; the sender emits the alias reply from its own turn.
fn spawn_waiting_body(sim: &mut SimCluster) -> RawWord {
    sim.spawn_async_future(move |handle| async move {
        let mut got = false;
        for _ in 0..8 {
            let inbound = core::future::poll_fn(|cx| {
                let mut recv = core::pin::pin!(handle.recv());
                recv.as_mut().poll(cx).map(Some)
            })
            .await;
            if inbound.is_some() {
                got = true;
                break;
            }
            handle.sleep_ms(1).await;
        }
        RawWord::atom(if got { 11 } else { 12 })
    })
}

fn spawn_sender_body(sim: &mut SimCluster, alias_ref: u64, reply: DetachedTerm) -> RawWord {
    sim.spawn_async_future(move |handle| async move {
        handle.alias_send(alias_ref, reply);
        RawWord::atom(11)
    })
}

/// Registers `alias_ref` on the receiver once its slot exists.
fn register_alias(sim: &mut SimCluster, body: RawWord, alias_ref: u64) {
    let (sched, _, slot_idx) = body.as_pid().expect("body pid");
    let actor = sim.shards[sched as usize]
        .slots
        .get_mut(slot_idx as usize)
        .expect("body slot")
        .as_mut()
        .expect("body actor");
    actor.register_alias(alias_ref);
}

const REPLY: i64 = 42;

fn tagged_reply(alias_ref: u64) -> DetachedTerm {
    let mut tag_heap = RegionOwner::with_capacity(16, 0);
    let tag_w = alloc_local_ref_on_owner(&mut tag_heap, alias_ref);
    let tag = DetachedTerm::from_owner(&mut tag_heap, tag_w);
    dreamvm_core_actor::port_trace::tuple_term(&[
        tag,
        DetachedTerm::immediate(RawWord::small(REPLY)),
    ])
}

fn mailbox_empty(sim: &mut SimCluster, body: RawWord) -> bool {
    let (sched, _, slot_idx) = body.as_pid().expect("body pid");
    sim.shards[sched as usize]
        .slots
        .get_mut(slot_idx as usize)
        .and_then(|slot| slot.as_ref())
        .is_some_and(|actor| actor.exec.mailbox.unread_len(0) == 0)
}

/// A same-scheduler alias reply obeys the isolate mailbox-depth quota exactly
/// like the queued fold: the scheduler's direct writer bails out to the fold,
/// which refuses the ordinary message and records the refusal.
#[test]
fn a_direct_alias_reply_refuses_under_the_mailbox_quota_like_the_queued_fold() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    // One scheduler, so the sender's turn emits the reply through the direct
    // same-scheduler writer.
    let sim = &mut SimCluster::with_code_and_atoms(
        1,
        0xA11A5,
        Arc::new(CodeServer::new()),
        Arc::clone(&atoms),
    );
    let receiver = spawn_waiting_body(sim);
    sim.run_until_quiescent(32, 2_000);
    let (sched, _, slot_idx) = receiver.as_pid().expect("receiver pid");
    let alias_ref = pack_alias_ref_id(sched, slot_idx, true);
    register_alias(sim, receiver, alias_ref);

    spawn_sender_body(sim, alias_ref, tagged_reply(alias_ref));

    let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_mailbox_messages: 0,
        ..IsolateMemoryQuota::default()
    });
    with_isolate_quota(Some(&acct), || {
        sim.run_until_quiescent(32, 2_000);
    });
    assert_eq!(
        acct.last_refusal_kind(),
        Some(IsolateQuotaKind::MailboxMessages),
        "the fold recorded the mailbox refusal"
    );
    assert!(
        mailbox_empty(sim, receiver),
        "the refused reply never enters the mailbox"
    );
}

#[test]
fn an_alias_reply_without_a_quota_reaches_the_body() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let sim = &mut SimCluster::with_code_and_atoms(
        1,
        0xA11A5,
        Arc::new(CodeServer::new()),
        Arc::clone(&atoms),
    );
    let receiver = spawn_waiting_body(sim);
    sim.run_until_quiescent(32, 2_000);
    let (sched, _, slot_idx) = receiver.as_pid().expect("receiver pid");
    let alias_ref = pack_alias_ref_id(sched, slot_idx, true);
    register_alias(sim, receiver, alias_ref);

    spawn_sender_body(sim, alias_ref, tagged_reply(alias_ref));
    sim.run_until_quiescent(32, 2_000);
    let got = match sim
        .completed_record(receiver)
        .expect("receiver finished")
        .normal_return
    {
        Some(DetachedTerm::Immediate(w)) => w.as_atom().expect("reply atom"),
        other => panic!("unexpected receiver return: {other:?}"),
    };
    assert_eq!(got, 11, "the reply reached the receiver");
}

#[test]
fn direct_alias_reply_enforces_nonzero_mailbox_depth_limit() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let sim = &mut SimCluster::with_code_and_atoms(
        1,
        0xA11A6,
        Arc::new(CodeServer::new()),
        Arc::clone(&atoms),
    );
    let receiver = sim.spawn_async_future(move |handle| async move {
        let _first = handle.recv().await;
        // Park waiting for a second message that must never arrive under max_mailbox_messages = 1.
        let _second = handle.recv().await;
        RawWord::atom(11)
    });
    sim.run_until_quiescent(32, 2_000);
    let (sched, _, slot_idx) = receiver.as_pid().expect("receiver pid");
    let alias_ref = pack_alias_ref_id(sched, slot_idx, false);
    register_alias(sim, receiver, alias_ref);

    let reply1 = tagged_reply(alias_ref);
    let reply2 = tagged_reply(alias_ref);
    sim.spawn_async_future(move |handle| async move {
        // Emit two same-scheduler alias replies in one turn before the receiver runs.
        handle.alias_send(alias_ref, reply1);
        handle.alias_send(alias_ref, reply2);
        RawWord::atom(11)
    });

    let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_mailbox_messages: 1,
        ..IsolateMemoryQuota::default()
    });
    with_isolate_quota(Some(&acct), || {
        sim.run_until_quiescent(32, 2_000);
    });
    assert_eq!(
        acct.last_refusal_kind(),
        Some(IsolateQuotaKind::MailboxMessages),
        "second same-scheduler alias reply must be refused at max_mailbox_messages = 1"
    );
    assert!(
        !sim.has_completed_record(receiver),
        "receiver must remain parked waiting for the refused second message"
    );
}

#[test]
fn self_alias_reply_and_self_send_honor_mailbox_quota() {
    use dreamvm_core_actor::{
        ColdSuspendedState, LocalTimerWheel, MailboxQueue, XRegFile, pack_alias_ref_id_for_pid,
    };
    use dreamvm_core_code::{CodeModule, NUM_F_REGS};
    use dreamvm_core_exec::cluster::{KernelTurnCtx, KernelTurnEvent, flush_self_turn_signals};
    use dreamvm_core_exec::interp::InterpTurnEnv;
    use dreamvm_core_heap::{OriginAlloc, RegionOwner};

    let dir = dreamvm_core_actor::PidSlotDirectory::new(1, 1, 2, 3);
    let (_, self_pid, _) = dir.reserve_pid_on(0);
    let alias_ref = pack_alias_ref_id_for_pid(self_pid, true, false);
    let atoms = AtomTable::with_bootstrap();
    let module = CodeModule::new(1, &[], [], &[], 0);
    let mut xregs = XRegFile::new();
    let mut fregs = [0.0f64; NUM_F_REGS];
    let mut heap = RegionOwner::with_capacity(64, 0);
    let mut gc_reds = 0u32;
    let mut mailbox = MailboxQueue::new();
    let mut wheel = LocalTimerWheel::new(0);
    let mut outbox = Vec::new();
    let mut active_mod_id = 0u32;
    let mut call_frames = Vec::new_in(OriginAlloc::new());
    let mut catch_frames = Vec::new_in(OriginAlloc::new());
    let mut saved_words = Vec::new_in(OriginAlloc::new());
    let mut cold = Some(ColdSuspendedState::new_empty());
    cold.as_mut().unwrap().active_aliases.push(alias_ref);
    let mut pc = 0u32;
    let mut reds = 4000u32;
    let mut msg_head = 0u32;
    let mut save_cursor = 0u32;
    let mut y_mark = 0usize;
    let mut ic_table = [];
    let mut events = vec![
        KernelTurnEvent::AliasSend {
            alias_ref,
            payload: DetachedTerm::immediate(RawWord::small(7)),
            priority: false,
        },
        KernelTurnEvent::Send {
            target: self_pid,
            payload: DetachedTerm::immediate(RawWord::small(9)),
        },
    ];
    let mut trap_exit = false;
    let mut links = Vec::new_in(OriginAlloc::new());
    let mut gates = 0u32;

    let acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_mailbox_messages: 0,
        ..IsolateMemoryQuota::default()
    });
    {
        let mut env = InterpTurnEnv {
            raising_bif: None,
            self_pid,
            regs: xregs.regs(),
            x_window: 16,
            fregs: &mut fregs,
            heap: &mut heap,
            gc_reductions: &mut gc_reds,
            mailbox: &mut mailbox,
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            module: &module,
            active_mod_id: &mut active_mod_id,
            code_server: None,
            atoms: Some(&atoms),
            call_frames: &mut call_frames,
            catch_frames: &mut catch_frames,
            saved_words: &mut saved_words,
            cold_suspended: &mut cold,
            pc: &mut pc,
            reductions_left: &mut reds,
            msg_head: &mut msg_head,
            save_cursor: &mut save_cursor,
            young_stack_watermark: &mut y_mark,
            ic_table: &mut ic_table,
        };
        let mut kctx = KernelTurnCtx {
            dir: &dir,
            events: &mut events,
            terminate_self: None,
            trap_exit: &mut trap_exit,
            links: &mut links,
            monitored_by: &[],
            gates: &mut gates,
            default_young_cap: 64,
            default_old_cap: 0,
            total_reds_base: 0,
            turn_budget: 4000,
            answering_for_rust_home: false,
        };
        with_isolate_quota(Some(&acct), || {
            let _ = flush_self_turn_signals(&mut env, &mut kctx, true);
        });
    }
    assert_eq!(
        acct.last_refusal_kind(),
        Some(IsolateQuotaKind::MailboxMessages)
    );
    assert_eq!(
        mailbox.unread_len(msg_head),
        0,
        "self alias reply and self send must be refused under max_mailbox_messages = 0"
    );
    assert!(
        cold.as_ref().unwrap().active_aliases.contains(&alias_ref),
        "refused oneshot self-alias reply must not consume the alias"
    );
}
