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
