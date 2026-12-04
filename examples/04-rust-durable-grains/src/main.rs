//! Walkthrough: a durable payment ledger built from grains.
//!
//! `main` starts a DREAM VM with a WAL directory, then runs Steps 1 to 5 in
//! order. Each step prints what happened. The tests at the bottom run the
//! same steps and check the numbers.

#![forbid(unsafe_code)]

mod audit_gateway;
mod ledger_grain;
mod schema_migration;

use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dreamvm::embed::{Vm, VmConfig};
use dreamvm::grain::{FsWalGrainStore, GrainRef, RequestId};
use dreamvm::process::Node;

use ledger_grain::{LedgerCall, LedgerGrain, LedgerReply, LedgerState};
use schema_migration::{LedgerCallV1, LedgerGrainV1};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() -> Result<()> {
    // A new, empty directory that is deleted when `scratch` goes out of scope.
    let scratch = tempfile::tempdir()?;
    walkthrough(scratch.path()).await
}

async fn walkthrough(scratch: &Path) -> Result<()> {
    let wal_dir = scratch.join("ledger-wal");
    let vm = start_ledger_vm(&wal_dir).await?;
    let node = vm.node();
    let alice = node.grain::<LedgerGrain>("acct-alice");
    let bob = node.grain::<LedgerGrain>("acct-bob");
    let settle_at_ms = one_day_from_now_ms()?;

    step_1_idempotent_deposit(&alice).await?;
    step_2_reentrant_transfer(&alice, &bob, settle_at_ms).await?;
    step_3_rebuild_from_wal(node, &bob).await?;
    let (vm, _, _) = step_4_reminder_after_restart(vm, &wal_dir, settle_at_ms).await?;
    vm.stop().await?;

    step_5_upgrade_v1_account(&scratch.join("v1-wal")).await?;
    Ok(())
}

/// Start a VM and register `LedgerGrain` over a WAL kept in `wal_dir`.
async fn start_ledger_vm(wal_dir: &Path) -> Result<Vm> {
    let vm = Vm::start(VmConfig::new()).await?;
    vm.node()
        .register_grain::<LedgerGrain>(Arc::new(FsWalGrainStore::open(wal_dir)?))?;
    Ok(vm)
}

// Step 1: the first call wakes acct-alice. The retry carries the same
// request id, so DREAM returns the committed reply instead of depositing twice.
async fn step_1_idempotent_deposit(alice: &GrainRef<LedgerGrain>) -> Result<i64> {
    let deposit = LedgerCall::Deposit { cents: 10_000 };
    let first = alice.call_with_id(RequestId(1001), deposit.clone()).await?;
    let retry = alice.call_with_id(RequestId(1001), deposit).await?;
    let balance = inspect(alice).await?.balance_cents;
    println!("Step 1: deposit replied {first:?}, retry replied {retry:?}, balance {balance}");
    Ok(balance)
}

// Step 2: alice sends 2,500 cents to bob. Bob asks alice for her VIP status
// while she waits on him, reports the transfer to the audit gateway, and
// schedules a settlement reminder.
async fn step_2_reentrant_transfer(
    alice: &GrainRef<LedgerGrain>,
    bob: &GrainRef<LedgerGrain>,
    settle_at_ms: u64,
) -> Result<LedgerReply> {
    let transfer = LedgerCall::TransferTo {
        recipient: "acct-bob".into(),
        cents: 2_500,
        settle_at_ms,
    };
    let reply = alice.call(transfer).await?;
    let bob_balance = inspect(bob).await?.balance_cents;
    println!("Step 2: transfer replied {reply:?}, acct-bob balance {bob_balance}");
    Ok(reply)
}

// Step 3: drop acct-bob from memory without saving a snapshot, as a crash
// would. The next call rebuilds him by replaying his WAL, and the recorded
// receipt is reused rather than calling the audit gateway again. Returns the
// number of accounts in memory right after the crash, then Bob's state and
// the gateway's call count.
async fn step_3_rebuild_from_wal(
    node: &Node,
    bob: &GrainRef<LedgerGrain>,
) -> Result<(usize, LedgerState, u32)> {
    let awake_before = node.grain_info().active_grains;
    node.grain_host()
        .evict_without_passivate_blocking(bob.key(), TIMEOUT)?;
    let awake_after = node.grain_info().active_grains;
    let state = inspect(bob).await?;
    let gateway_calls = audit_gateway::calls_for("acct-alice-transfer-1");
    println!(
        "Step 3: crashed acct-bob (accounts in memory {awake_before} -> {awake_after}); \
         rebuilt with balance {} and receipt {:?}; audit gateway calls: {gateway_calls}",
        state.balance_cents, state.last_receipt
    );
    Ok((awake_after, state, gateway_calls))
}

// Step 4: put acct-bob to sleep now (the 30 second idle timeout would do
// the same), restart the VM over the same WAL, then move the reminder clock
// to settlement time. The stored reminder wakes Bob from disk and
// `on_reminder` records the notice. Reminder delivery runs concurrently with
// `tick_due_reminders`, which only reports how many reminders were due, so
// this waits for the notice before reading it. Returns the new VM, the number
// of accounts in memory after Bob went to sleep, and Bob's notices.
async fn step_4_reminder_after_restart(
    vm: Vm,
    wal_dir: &Path,
    settle_at_ms: u64,
) -> Result<(Vm, usize, Vec<String>)> {
    let bob = vm.node().grain::<LedgerGrain>("acct-bob");
    let awake_before = vm.node().grain_info().active_grains;
    vm.node()
        .grain_host()
        .passivate_grain_blocking(bob.key(), TIMEOUT)?;
    let awake_after = vm.node().grain_info().active_grains;
    vm.stop().await?;

    let vm = start_ledger_vm(wal_dir).await?;
    let fired = vm.node().grain_host().tick_due_reminders(settle_at_ms);
    let bob = vm.node().grain::<LedgerGrain>("acct-bob");
    let notices = tokio::time::timeout(TIMEOUT, async {
        loop {
            let notices = inspect(&bob).await?.settlement_notices;
            if !notices.is_empty() {
                return Ok::<Vec<String>, Box<dyn Error>>(notices);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| {
        Box::<dyn Error>::from("the settlement reminder did not record a notice in time")
    })??;
    println!(
        "Step 4: acct-bob asleep (accounts in memory {awake_before} -> {awake_after}); \
         after a restart {fired} reminder fired; notices {notices:?}"
    );
    Ok((vm, awake_after, notices))
}

// Step 5: write acct-vip with the version 1 ledger (a snapshot plus one
// logged deposit after it), then read it with the current version 2 ledger.
async fn step_5_upgrade_v1_account(wal_dir: &Path) -> Result<LedgerState> {
    let old_vm = Vm::start(VmConfig::new()).await?;
    let old_node = old_vm.node();
    old_node.register_grain::<LedgerGrainV1>(Arc::new(FsWalGrainStore::open(wal_dir)?))?;
    let old_vip = old_node.grain::<LedgerGrainV1>("acct-vip");
    old_vip.call(LedgerCallV1::Deposit(45_000)).await?;
    old_node
        .grain_host()
        .passivate_grain_blocking(old_vip.key(), TIMEOUT)?;
    old_vip.call(LedgerCallV1::Deposit(5_000)).await?;
    old_node
        .grain_host()
        .evict_without_passivate_blocking(old_vip.key(), TIMEOUT)?;
    old_vm.stop().await?;

    let vm = start_ledger_vm(wal_dir).await?;
    let state = inspect(&vm.node().grain::<LedgerGrain>("acct-vip")).await?;
    vm.stop().await?;
    println!(
        "Step 5: upgraded acct-vip from schema 1: balance {}, VIP fee waiver {}",
        state.balance_cents, state.vip_fee_waiver
    );
    Ok(state)
}

async fn inspect(account: &GrainRef<LedgerGrain>) -> Result<LedgerState> {
    match account.call(LedgerCall::Inspect).await? {
        LedgerReply::State(state) => Ok(state),
        other => Err(format!("Inspect replied {other:?}").into()),
    }
}

fn one_day_from_now_ms() -> Result<u64> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    Ok(u64::try_from(
        (now + Duration::from_secs(24 * 60 * 60)).as_millis(),
    )?)
}

#[cfg(test)]
mod tests {
    use std::future::Future;

    use dreamvm::embed::ShutdownOutcome;

    use super::*;

    const RECEIPT: &str = "RCPT-acct-alice-transfer-1-2500";

    /// Fail promptly instead of hanging if two accounts ever wait on each other.
    async fn bounded<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::time::timeout(TIMEOUT, work)
            .await
            .map_err(|_| Box::<dyn Error>::from("a transfer did not finish in time"))?
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn steps_keep_balances_receipts_and_reminders_across_restarts() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let wal_dir = scratch.path().join("ledger-wal");
        let vm = start_ledger_vm(&wal_dir).await?;
        let node = vm.node();
        let alice = node.grain::<LedgerGrain>("acct-alice");
        let bob = node.grain::<LedgerGrain>("acct-bob");
        let settle_at_ms = one_day_from_now_ms()?;

        assert_eq!(step_1_idempotent_deposit(&alice).await?, 10_000);
        let transferred = bounded(step_2_reentrant_transfer(&alice, &bob, settle_at_ms)).await?;
        assert_eq!(
            transferred,
            LedgerReply::Transferred {
                balance_cents: 7_475,
                fee_cents: 25,
                receipt: RECEIPT.into()
            }
        );

        let (awake_after_crash, rebuilt, gateway_calls) =
            step_3_rebuild_from_wal(node, &bob).await?;
        assert_eq!(
            awake_after_crash, 1,
            "only acct-alice stays in memory after the crash"
        );
        assert_eq!(
            (rebuilt.balance_cents, rebuilt.last_receipt.as_deref()),
            (2_500, Some(RECEIPT))
        );
        assert_eq!(gateway_calls, 1, "replay must reuse the recorded receipt");

        // The reminder fires in a new VM, so it must have come from the WAL.
        let (reopened, awake_after_sleep, notices) =
            step_4_reminder_after_restart(vm, &wal_dir, settle_at_ms).await?;
        assert_eq!(
            awake_after_sleep, 1,
            "acct-bob left memory when he went to sleep"
        );
        assert_eq!(notices, [format!("settled {RECEIPT}")]);

        // The new VM sees everything that committed before the restart.
        let alice = inspect(&reopened.node().grain::<LedgerGrain>("acct-alice")).await?;
        assert_eq!((alice.balance_cents, alice.transfers_sent), (7_475, 1));
        let bob = inspect(&reopened.node().grain::<LedgerGrain>("acct-bob")).await?;
        assert_eq!(bob.balance_cents, 2_500);
        assert_eq!(audit_gateway::calls_for("acct-alice-transfer-1"), 1);
        assert_eq!(reopened.stop().await?, ShutdownOutcome::Drained);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn version_1_snapshot_and_logged_deposit_upgrade_on_wake() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let state = step_5_upgrade_v1_account(scratch.path()).await?;
        assert_eq!((state.balance_cents, state.vip_fee_waiver), (50_000, true));
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unrelated_deposit_waits_for_a_transfer_in_progress() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let vm = start_ledger_vm(scratch.path()).await?;
        let carol = vm.node().grain::<LedgerGrain>("acct-carol");
        carol.call(LedgerCall::Deposit { cents: 5_000 }).await?;

        // The transfer is sent first. The deposit is not part of its call
        // chain, so it waits until the transfer has debited 1,025 cents.
        let transfer = LedgerCall::TransferTo {
            recipient: "acct-dave".into(),
            cents: 1_000,
            settle_at_ms: one_day_from_now_ms()?,
        };
        let deposit = LedgerCall::Deposit { cents: 500 };
        let (sent, deposited) =
            bounded(async { Ok(tokio::join!(carol.call(transfer), carol.call(deposit))) }).await?;
        assert!(matches!(
            sent?,
            LedgerReply::Transferred { fee_cents: 25, .. }
        ));
        assert_eq!(deposited?, LedgerReply::Balance(5_000 - 1_000 - 25 + 500));
        assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
        Ok(())
    }
}
