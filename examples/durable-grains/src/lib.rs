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

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use dreamvm::codec::{Decode, Encode};
use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
use dreamvm::grain::{
    DurabilityMode, FsWalGrainStore, GrainCtx, GrainError, GrainOptions, GrainSpec,
    GrainStorageAdapter, ReentrancyPolicy, ReminderDelivery, ReminderSchedule, RequestId,
    decode_grain_bytes, encode_grain_bytes,
};

fn audit_ledger_map() -> &'static Mutex<HashMap<String, usize>> {
    static MAP: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Reset recorded external audit side-effect executions for `account_id`.
pub fn reset_audit_side_effects_for(account_id: &str) {
    audit_ledger_map()
        .lock()
        .expect("audit ledger lock")
        .remove(account_id);
}

/// Count how many times the external audit gateway executed for `account_id`.
#[must_use]
pub fn audit_side_effects_for(account_id: &str) -> usize {
    audit_ledger_map()
        .lock()
        .expect("audit ledger lock")
        .get(account_id)
        .copied()
        .unwrap_or(0)
}

/// Legacy `schema = 1` persisted state migrated automatically via [`LedgerGrain::upcast`].
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub struct LedgerStateV1 {
    pub owner: String,
    pub balance_cents: i64,
}

/// Legacy `schema = 1` journal call migrated via [`LedgerGrain::upcast_entry`].
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub enum LedgerCallV1 {
    Deposit(i64),
}

/// Current `schema = 2` durable state owned by [`LedgerGrain`].
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub struct LedgerState {
    pub owner: String,
    pub balance_cents: i64,
    pub vip_fee_waiver: bool,
    pub transfers_completed: u64,
    pub settlement_notices: Vec<String>,
    pub last_audit_receipt: Option<String>,
}

/// Typed protocol accepted by [`LedgerGrain`].
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub enum LedgerCall {
    Deposit {
        cents: i64,
        memo: String,
    },
    TransferTo {
        recipient: String,
        amount_cents: i64,
        settlement_due_ms: u64,
    },
    CreditFromTransfer {
        sender: String,
        amount_cents: i64,
    },
    VerifySenderStanding,
    Inspect,
}

/// Typed replies returned by [`LedgerGrain`].
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub enum LedgerReply {
    Balance(i64),
    Standing {
        vip_fee_waiver: bool,
    },
    Settled {
        alice_balance: i64,
        bob_balance: i64,
        fee_cents: i64,
        receipt: String,
    },
    InsufficientFunds {
        available_cents: i64,
    },
    Snapshot(LedgerState),
}

/// Single-activation, journaled payment ledger virtual actor.
pub struct LedgerGrain;

impl GrainSpec for LedgerGrain {
    const GRAIN_TYPE: &'static str = "payment_ledger";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Journal)
        .reentrancy(ReentrancyPolicy::CallChain)
        .idle_timeout(Some(Duration::from_secs(60)))
        .schema(2);

    type Key = String;
    type State = LedgerState;
    type Call = LedgerCall;
    type Reply = LedgerReply;
    type Cast = ();

    fn initial_state(key: &String) -> Self::State {
        LedgerState {
            owner: key.clone(),
            balance_cents: 0,
            vip_fee_waiver: false,
            transfers_completed: 0,
            settlement_notices: Vec::new(),
            last_audit_receipt: None,
        }
    }

    fn upcast(from_schema: u32, raw_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        match from_schema {
            1 => {
                let v1: LedgerStateV1 = decode_grain_bytes(raw_bytes)?;
                encode_grain_bytes(&LedgerState {
                    owner: v1.owner,
                    balance_cents: v1.balance_cents,
                    vip_fee_waiver: v1.balance_cents >= 50_000,
                    transfers_completed: 0,
                    settlement_notices: Vec::new(),
                    last_audit_receipt: None,
                })
            }
            _ => Err(GrainError::MissingUpcast {
                from_schema,
                target_schema: Self::OPTIONS.schema,
            }),
        }
    }

    fn upcast_entry(from_schema: u32, entry_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        match from_schema {
            1 => {
                let LedgerCallV1::Deposit(cents) = decode_grain_bytes::<LedgerCallV1>(entry_bytes)?;
                encode_grain_bytes(&LedgerCall::Deposit {
                    cents,
                    memo: "migrated-v1-deposit".into(),
                })
            }
            _ => Err(GrainError::MissingJournalUpcast {
                from_schema,
                target_schema: Self::OPTIONS.schema,
            }),
        }
    }

    async fn on_reminder(
        reminder: ReminderDelivery,
        ctx: &GrainCtx<Self>,
    ) -> Result<(), GrainError> {
        let note = String::from_utf8_lossy(&reminder.payload).into_owned();
        ctx.update(|s| {
            s.settlement_notices
                .push(format!("{}:{note}", reminder.name))
        });
        Ok(())
    }

    async fn handle_call(req: Self::Call, ctx: &GrainCtx<Self>) -> Result<Self::Reply, GrainError> {
        match req {
            LedgerCall::Deposit { cents, memo: _ } => Ok(ctx.update(|s| {
                s.balance_cents += cents;
                if s.balance_cents >= 50_000 {
                    s.vip_fee_waiver = true;
                }
                LedgerReply::Balance(s.balance_cents)
            })),

            LedgerCall::VerifySenderStanding => Ok(ctx.state(|s| LedgerReply::Standing {
                vip_fee_waiver: s.vip_fee_waiver,
            })),

            LedgerCall::CreditFromTransfer {
                sender,
                amount_cents,
            } => {
                // Reentrant `CallChain` callback (`sender -> recipient -> sender`):
                // query the suspended sender grain on the same causal `ChainId` without deadlocking!
                let standing = ctx
                    .call_grain::<LedgerGrain, _>(&sender, LedgerCall::VerifySenderStanding)
                    .await?;
                let fee_cents = match standing {
                    LedgerReply::Standing {
                        vip_fee_waiver: true,
                    } => 0,
                    _ => 25,
                };
                let bob_balance = ctx.update(|s| {
                    s.balance_cents += amount_cents;
                    s.balance_cents
                });
                Ok(LedgerReply::Settled {
                    alice_balance: 0,
                    bob_balance,
                    fee_cents,
                    receipt: String::new(),
                })
            }

            LedgerCall::TransferTo {
                recipient,
                amount_cents,
                settlement_due_ms,
            } => {
                const MAX_FEE_CENTS: i64 = 25;
                let reserved = ctx.update(|s| {
                    if s.balance_cents >= amount_cents + MAX_FEE_CENTS {
                        s.balance_cents -= amount_cents + MAX_FEE_CENTS;
                        Ok(())
                    } else {
                        Err(s.balance_cents)
                    }
                });
                if let Err(available_cents) = reserved {
                    return Ok(LedgerReply::InsufficientFunds { available_cents });
                }

                // `&mut LedgerState` borrow ended before `.await`, so reentrant `VerifySenderStanding`
                // callbacks on this `ChainId` safely read `ctx.state(...)` while suspended.
                let sender_id = ctx.id().clone();
                let credit_reply = ctx
                    .call_grain::<LedgerGrain, _>(
                        &recipient,
                        LedgerCall::CreditFromTransfer {
                            sender: sender_id.clone(),
                            amount_cents,
                        },
                    )
                    .await?;

                let (bob_balance, fee_cents) = match credit_reply {
                    LedgerReply::Settled {
                        bob_balance,
                        fee_cents,
                        ..
                    } => (bob_balance, fee_cents),
                    other => {
                        return Err(GrainError::HandoffFailed(format!(
                            "unexpected recipient reply: {other:?}"
                        )));
                    }
                };

                // Record external audit side effect in `EffectCompletion`. On crash recovery,
                // DREAM returns the logged receipt string without re-running this closure!
                let receipt: String = ctx.effect(|| {
                    *audit_ledger_map()
                        .lock()
                        .expect("audit ledger lock")
                        .entry(sender_id.clone())
                        .or_insert(0) += 1;
                    Ok(format!("RCPT-{sender_id}-{recipient}-{amount_cents}"))
                })?;

                // Schedule a durable one-shot settlement reminder persisted in `FsWalGrainStore`.
                let _reminder_id = ctx.schedule_reminder(
                    "settlement_statement",
                    ReminderSchedule::OneShot {
                        due_epoch_ms: settlement_due_ms,
                    },
                    receipt.as_bytes().to_vec(),
                )?;

                let refund_cents = MAX_FEE_CENTS - fee_cents;
                let alice_balance = ctx.update(|s| {
                    s.balance_cents += refund_cents;
                    s.transfers_completed += 1;
                    s.last_audit_receipt = Some(receipt.clone());
                    s.balance_cents
                });

                Ok(LedgerReply::Settled {
                    alice_balance,
                    bob_balance,
                    fee_cents,
                    receipt,
                })
            }

            LedgerCall::Inspect => Ok(LedgerReply::Snapshot(ctx.state(Clone::clone))),
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm::grain::{
        GrainKey, JournalRecord, JournalTurnKind, SnapshotPayloadKind, SnapshotRecord,
    };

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
