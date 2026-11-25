//! Payment ledger virtual actor (`LedgerGrain`) and its typed message protocol.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use dreamvm::codec::{Decode, Encode};
use dreamvm::grain::{
    DurabilityMode, GrainCtx, GrainError, GrainOptions, GrainSpec, ReentrancyPolicy,
    ReminderDelivery, ReminderSchedule, decode_grain_bytes, encode_grain_bytes,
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
