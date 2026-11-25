#![forbid(unsafe_code)]

//! Durable payment ledger and transfer saga built on `dreamvm::grain`.
//!
//! Demonstrates:
//! - Lazy identity activation (`node.register_grain::<LedgerGrain>(store)`,
//!   `node.grain::<LedgerGrain>("acct-alice")`),
//! - Compile-time reentrancy safety via borrow-bounded `ctx.state(|s| ...)` and
//!   `ctx.update(|s| ...)` closures across `.await` points (`0` `unsafe`),
//! - Deadlock-free `ReentrancyPolicy::CallChain` transfers (`A -> B -> A` sender
//!   standing callback while unrelated external callers queue FIFO),
//! - `DurabilityMode::Journal` with `ctx.effect(|| ...)` deterministic completion
//!   replay over `FsWalGrainStore` and `RequestId` idempotency,
//! - Durable `ReminderSchedule::OneShot` delivery across passivation, and
//! - Step-by-step `upcast` and `upcast_entry` schema evolution (`1 -> 2`).

pub mod demo;
pub mod ledger;

pub use demo::{DemoSummary, run_ledger_demo};
pub use ledger::{
    LedgerCall, LedgerCallV1, LedgerGrain, LedgerReply, LedgerState, LedgerStateV1,
    audit_side_effects_for, reset_audit_side_effects_for,
};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
    use dreamvm::grain::{
        FsWalGrainStore, GrainKey, GrainStorageAdapter, JournalRecord, JournalTurnKind,
        SnapshotPayloadKind, SnapshotRecord, encode_grain_bytes,
    };

    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn payment_ledger_saga_replays_effects_once_and_delivers_reminders() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let summary = run_ledger_demo(tmp.path()).await.expect("run_ledger_demo");

        assert_eq!(summary.initial_deposit_cents, 10_000);
        assert_eq!(summary.duplicate_retry_cents, 10_000);
        assert_eq!(summary.alice_post_transfer_cents, 7_475);
        assert_eq!(summary.bob_post_transfer_cents, 2_500);
        assert_eq!(summary.fee_cents, 25);
        assert_eq!(summary.receipt, "RCPT-acct-alice-acct-bob-2500");
        assert_eq!(summary.alice_replayed_cents, 7_475);
        assert_eq!(
            summary.audit_side_effects, 1,
            "external audit receipt effect must execute only once across crash replay"
        );
        assert_eq!(summary.alice_notices_count, 1);
        assert_eq!(summary.shutdown, ShutdownOutcome::Drained);

        // Reopen `FsWalGrainStore` on a brand-new VM instance to verify full disk durability:
        let reopened_store: Arc<dyn GrainStorageAdapter> =
            Arc::new(FsWalGrainStore::open(tmp.path()).expect("reopen FsWalGrainStore"));
        let vm2 = Vm::start(VmConfig::new()).await.expect("start second VM");
        vm2.node()
            .register_grain::<LedgerGrain>(reopened_store)
            .expect("register LedgerGrain");

        let alice2 = vm2.node().grain::<LedgerGrain>("acct-alice");
        let LedgerReply::Snapshot(disk_state) =
            alice2.call(LedgerCall::Inspect).await.expect("inspect")
        else {
            panic!("expected Snapshot");
        };
        assert_eq!(disk_state.balance_cents, 7_475);
        assert_eq!(disk_state.transfers_completed, 1);
        assert_eq!(
            disk_state.last_audit_receipt.as_deref(),
            Some("RCPT-acct-alice-acct-bob-2500")
        );
        assert_eq!(disk_state.settlement_notices.len(), 1);
        assert_eq!(
            audit_side_effects_for("acct-alice"),
            1,
            "cold VM reopen from FsWalGrainStore must never re-run committed effects"
        );
        assert_eq!(vm2.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn schema_v1_snapshot_and_journal_upcast_cleanly_to_v2_with_vip_waiver() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(FsWalGrainStore::open(tmp.path()).expect("open wal"));
        let key = GrainKey::from_static("payment_ledger", "acct-vip");

        // Seed a `schema = 1` snapshot (`50_000` cents -> qualifies for `vip_fee_waiver`)
        // plus a trailing `schema = 1` journal turn (`Deposit(5_000)`):
        let loaded = store.fence_bump_and_load(&key, 1).expect("fence");
        store
            .put_snapshot(
                &key,
                loaded.epoch,
                &SnapshotRecord {
                    epoch: loaded.epoch,
                    last_turn_seq: 1,
                    schema: 1,
                    payload_kind: SnapshotPayloadKind::PortableEtf,
                    bytes: encode_grain_bytes(&LedgerStateV1 {
                        owner: "acct-vip".into(),
                        balance_cents: 50_000,
                    })
                    .unwrap(),
                    dedup_entries: Vec::new(),
                },
                1,
            )
            .expect("put v1 snapshot");
        store
            .append_journal(
                &key,
                loaded.epoch,
                &[
                    JournalRecord::TurnStart {
                        turn_seq: 2,
                        schema: 1,
                        request_id: None,
                        kind: JournalTurnKind::Call,
                        payload: encode_grain_bytes(&LedgerCallV1::Deposit(5_000)).unwrap(),
                    },
                    JournalRecord::TurnCommit {
                        turn_seq: 2,
                        reply_bytes: encode_grain_bytes(&LedgerReply::Balance(55_000)).unwrap(),
                    },
                ],
            )
            .expect("append v1 journal");

        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        vm.node()
            .register_grain::<LedgerGrain>(store as Arc<dyn GrainStorageAdapter>)
            .expect("register");

        // Waking `"acct-vip"` runs `upcast(1, ...)` + `upcast_entry(1, ...)` (`50_000 + 5_000 = 55_000`)
        // and grants the VIP fee waiver (`fee_cents == 0`) on a `CallChain` transfer!
        let vip = vm.node().grain::<LedgerGrain>("acct-vip");
        let settled = vip
            .call(LedgerCall::TransferTo {
                recipient: "acct-merchant".into(),
                amount_cents: 1_000,
                settlement_due_ms: u64::MAX / 4,
            })
            .await
            .expect("vip transfer");
        assert_eq!(
            settled,
            LedgerReply::Settled {
                alice_balance: 54_000,
                bob_balance: 1_000,
                fee_cents: 0,
                receipt: "RCPT-acct-vip-acct-merchant-1000".into(),
            }
        );

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unrelated_caller_queues_fifo_while_call_chain_transfer_runs() {
        let vm = Vm::start(VmConfig::new()).await.expect("start vm");
        let node = vm.node().clone();
        node.register_grain_in_memory::<LedgerGrain>()
            .expect("register in-memory");

        let alice = node.grain::<LedgerGrain>("acct-fifo-a");
        assert_eq!(
            alice
                .call(LedgerCall::Deposit {
                    cents: 5_000,
                    memo: "seed".into(),
                })
                .await
                .unwrap(),
            LedgerReply::Balance(5_000)
        );

        let alice_xfer = alice.clone();
        let alice_dep = alice.clone();
        let (xfer_res, dep_res) = tokio::join!(
            alice_xfer.call(LedgerCall::TransferTo {
                recipient: "acct-fifo-b".into(),
                amount_cents: 1_000,
                settlement_due_ms: u64::MAX / 4,
            }),
            alice_dep.call(LedgerCall::Deposit {
                cents: 500,
                memo: "concurrent-external".into(),
            })
        );
        assert!(matches!(xfer_res.unwrap(), LedgerReply::Settled { .. }));
        assert!(matches!(dep_res.unwrap(), LedgerReply::Balance(_)));

        // Final balance must deterministically equal `5_000 - 1_000 - 25 (fee) + 500 = 4_475`
        // regardless of arrival order, with zero lost updates across `A -> B -> A` reentrancy!
        let LedgerReply::Snapshot(final_state) = alice.call(LedgerCall::Inspect).await.unwrap()
        else {
            panic!("expected Snapshot");
        };
        assert_eq!(final_state.balance_cents, 4_475);
        assert_eq!(final_state.transfers_completed, 1);

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }
}
