//! End-to-end payment ledger demonstration runner.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
use dreamvm::grain::{FsWalGrainStore, GrainStorageAdapter, RequestId};

use crate::ledger::{
    LedgerCall, LedgerGrain, LedgerReply, audit_side_effects_for, reset_audit_side_effects_for,
};

/// Summary of the end-to-end durable ledger run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DemoSummary {
    pub initial_deposit_cents: i64,
    pub duplicate_retry_cents: i64,
    pub alice_post_transfer_cents: i64,
    pub bob_post_transfer_cents: i64,
    pub fee_cents: i64,
    pub receipt: String,
    pub alice_replayed_cents: i64,
    pub audit_side_effects: usize,
    pub alice_notices_count: usize,
    pub shutdown: ShutdownOutcome,
}

/// Execute the full payment ledger workflow against `FsWalGrainStore` at `wal_dir`.
pub async fn run_ledger_demo(wal_dir: &Path) -> Result<DemoSummary, Box<dyn std::error::Error>> {
    reset_audit_side_effects_for("acct-alice");

    let store: Arc<dyn GrainStorageAdapter> = Arc::new(FsWalGrainStore::open(wal_dir)?);
    let vm = Vm::start(VmConfig::new()).await?;
    let node = vm.node().clone();
    node.register_grain::<LedgerGrain>(Arc::clone(&store))?;

    // 1. Lazy activation + `RequestId` idempotency:
    let alice = node.grain::<LedgerGrain>("acct-alice");
    let deposit_id = RequestId(0xA11C_E001);
    let LedgerReply::Balance(initial_deposit_cents) = alice
        .call_with_id(
            deposit_id,
            LedgerCall::Deposit {
                cents: 10_000,
                memo: "initial-funding".into(),
            },
        )
        .await?
    else {
        return Err("expected LedgerReply::Balance".into());
    };

    // Duplicate retry carrying the same `RequestId` returns the committed reply (`10_000`)
    // without executing `Deposit` a second time!
    let LedgerReply::Balance(duplicate_retry_cents) = alice
        .call_with_id(
            deposit_id,
            LedgerCall::Deposit {
                cents: 10_000,
                memo: "duplicate-retry".into(),
            },
        )
        .await?
    else {
        return Err("expected cached LedgerReply::Balance".into());
    };

    // 2. Causal `CallChain` transfer (`acct-alice -> acct-bob -> acct-alice` standing check)
    //    with journaled `ctx.effect(...)` receipt and durable `OneShot` reminder:
    let reminder_due_ms = u64::MAX / 4;
    let LedgerReply::Settled {
        alice_balance: alice_post_transfer_cents,
        bob_balance: bob_post_transfer_cents,
        fee_cents,
        receipt,
    } = alice
        .call(LedgerCall::TransferTo {
            recipient: "acct-bob".to_string(),
            amount_cents: 2_500,
            settlement_due_ms: reminder_due_ms,
        })
        .await?
    else {
        return Err("expected LedgerReply::Settled".into());
    };

    // 3. Simulate an ungraceful crash of `"acct-alice"` (dropping in-memory state with zero
    //    passivation snapshot), then wake from `FsWalGrainStore`: journal replay reconstructs
    //    the exact state WITHOUT re-running the external audit side effect!
    node.grain_host()
        .evict_without_passivate_blocking(alice.key(), Duration::from_secs(2));

    let LedgerReply::Snapshot(replayed_state) = alice.call(LedgerCall::Inspect).await? else {
        return Err("expected LedgerReply::Snapshot".into());
    };
    let alice_replayed_cents = replayed_state.balance_cents;
    let audit_side_effects = audit_side_effects_for("acct-alice");

    // 4. Passivate `"acct-alice"` cleanly, then advance the reminder wheel to `reminder_due_ms`:
    //    the durable `OneShot` reminder wakes `"acct-alice"` and records the settlement notice.
    node.grain_host()
        .passivate_grain_blocking(alice.key(), Duration::from_secs(2))?;
    assert_eq!(node.grain_host().tick_due_reminders(reminder_due_ms), 1);

    let mut alice_notices_count = 0;
    for _ in 0..40 {
        if let LedgerReply::Snapshot(s) = alice.call(LedgerCall::Inspect).await?
            && !s.settlement_notices.is_empty()
        {
            alice_notices_count = s.settlement_notices.len();
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let shutdown = vm.stop().await?;

    Ok(DemoSummary {
        initial_deposit_cents,
        duplicate_retry_cents,
        alice_post_transfer_cents,
        bob_post_transfer_cents,
        fee_cents,
        receipt,
        alice_replayed_cents,
        audit_side_effects,
        alice_notices_count,
        shutdown,
    })
}
