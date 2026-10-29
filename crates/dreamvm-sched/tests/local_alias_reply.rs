#![cfg(feature = "beam")]

//! The local channel-alias reply route (v0.8 C3): `reply_gen_call` routes an
//! `[alias | Ref]`-tagged reply for a LOCAL alias TO THE ALIAS REF
//! (`SendDest::LocalAliasRef`), and the drain resolves it through the alias
//! registry exactly as a BEAM `Alias ! Msg` does.
//!
//! These prove the two behaviors the fix is FOR (the old local shortcut to the
//! caller pid's mailbox got both wrong):
//!   - the ENABLED case: an off-VM channel-alias caller (the `Node::call` reply
//!     route) receives its reply locally;
//!   - the HYGIENE case: a reply to an alias unregistered by the caller's
//!     timeout DROPS silently, where the old shortcut delivered mailbox garbage.
//!
//! Both drive the REAL scheduler drain (`HostOp::OffVmSendSource { LocalAliasRef }` ->
//! selected publication -> the alias resolution). No `.beam` needed -- this is the
//! delivery seam, not bytecode execution.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_node_substrate::{HostOp, SelectedHostSendSource, SendDest};
use dreamvm_process::CompletionSender;
use dreamvm_sched::Scheduler;
use dreamvm_term::{OwnedTerm, Ref as DreamRef};
use erly_etf::Term;
use tokio::sync::oneshot;

fn reply_channel() -> (CompletionSender, oneshot::Receiver<OwnedTerm>) {
    let (tx, rx) = oneshot::channel::<OwnedTerm>();
    let sender = CompletionSender::new_owned(move |term| {
        let _ = tx.send(term);
    });
    (sender, rx)
}

/// Push a `HostOp::OffVmSendSource` to a local alias ref and pump the drain a few slots.
fn send_to_local_alias(sched: &mut Scheduler, alias: DreamRef, msg: Term) {
    let from = sched.test_admit_resident(dreamvm_process::SpawnOpts::default());
    let source = SelectedHostSendSource::from_etf(&msg, sched.vm_identity_domain())
        .expect("prepare exact off-VM alias reply source");
    sched
        .host_op_sender()
        .send(HostOp::OffVmSendSource {
            from,
            dest: SendDest::LocalAliasRef { alias_ref: alias },
            source,
        })
        .expect("host op queued");
    for _ in 0..10 {
        let _ = sched.run_one();
    }
}

#[test]
fn local_alias_reply_reaches_an_off_vm_channel_caller() {
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let alias = sched
        .eval_handle()
        .mint_alias()
        .expect("mint live eval alias");

    // The off-VM caller's channel alias (what Node::call registers).
    let (sender, mut rx) = reply_channel();
    sched.test_insert_channel_alias(alias.clone(), sender);

    // The server replies to the alias ref: the drain resolves the channel alias
    // and hands the term to the waiting caller.
    send_to_local_alias(&mut sched, alias, Term::SmallInteger(42));

    assert_eq!(
        dreamvm_etf::owned_to_etf(
            rx.try_recv()
                .expect("the channel caller received its reply")
        )
        .expect("project actual owned alias reply"),
        Term::SmallInteger(42),
    );
}

#[test]
fn local_alias_reply_after_timeout_unregister_drops_silently() {
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let alias = sched
        .eval_handle()
        .mint_alias()
        .expect("mint live eval alias");

    let (sender, mut rx) = reply_channel();
    sched.test_insert_channel_alias(alias.clone(), sender);

    // The caller's timeout fires: it unregisters the channel alias (taking the
    // sender drops it, closing the reply channel) -- the hygiene the old local
    // shortcut bypassed.
    let taken = sched.test_take_channel_alias(&alias);
    assert!(
        taken.is_some(),
        "the alias was registered before the timeout"
    );
    drop(taken);

    // A late server reply to the now-spent alias must DROP silently (no panic, no
    // misrouted mailbox garbage).
    send_to_local_alias(&mut sched, alias, Term::SmallInteger(99));

    assert!(
        matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed)),
        "the reply channel closed on the timeout-unregister and no late reply arrived"
    );
}
