//! One customer's payment ledger, written as a durable grain.
//!
//! A grain is an actor addressed by a name such as `"acct-alice"`. DREAM
//! starts it on the first call, runs its calls one at a time, writes every
//! committed call to a write-ahead log (WAL) on disk, and puts it to sleep
//! when it goes quiet. The next call wakes it with the same state.

use std::time::Duration;

use dreamvm::codec::{Decode, Encode};
use dreamvm::grain::{
    DurabilityMode, GrainCtx, GrainError, GrainOptions, GrainSpec, ReentrancyPolicy,
    ReminderDelivery, ReminderSchedule,
};
use dreamvm::process::NoMessage;

use crate::{audit_gateway, schema_migration};

/// Fee charged on each outgoing transfer unless the sender is a VIP.
pub const TRANSFER_FEE_CENTS: i64 = 25;
/// Balance at which an account earns a permanent VIP fee waiver.
pub const VIP_BALANCE_CENTS: i64 = 50_000;

/// What the WAL remembers about one account (schema version 2).
#[derive(Clone, Debug, Default, Encode, Decode, PartialEq, Eq)]
pub struct LedgerState {
    pub balance_cents: i64,
    pub vip_fee_waiver: bool,
    pub transfers_sent: u64,
    pub last_receipt: Option<String>,
    pub settlement_notices: Vec<String>,
}

/// Requests an account accepts.
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub enum LedgerCall {
    Deposit {
        cents: i64,
    },
    TransferTo {
        recipient: String,
        cents: i64,
        settle_at_ms: u64,
    },
    ReceiveTransfer {
        transfer_id: String,
        sender: String,
        cents: i64,
        settle_at_ms: u64,
    },
    FeeWaiver,
    Inspect,
}

/// Replies an account sends back.
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub enum LedgerReply {
    Balance(i64),
    FeeWaiver(bool),
    Received {
        fee_cents: i64,
        receipt: String,
    },
    Transferred {
        balance_cents: i64,
        fee_cents: i64,
        receipt: String,
    },
    InsufficientFunds {
        balance_cents: i64,
    },
    State(LedgerState),
}

pub struct LedgerGrain;

impl GrainSpec for LedgerGrain {
    const GRAIN_TYPE: &'static str = "payment_ledger";
    const OPTIONS: GrainOptions = GrainOptions::single()
        // Record each call in the WAL so a crash loses nothing that committed.
        .durability(DurabilityMode::Journal)
        // Let an account that is waiting on another account take calls that
        // belong to the same transfer (Alice -> Bob -> Alice).
        .reentrancy(ReentrancyPolicy::CallChain)
        // Put the account to sleep after 30 seconds without calls.
        .idle_timeout(Some(Duration::from_secs(30)))
        .schema(2);

    type Key = String;
    type State = LedgerState;
    type Call = LedgerCall;
    type Reply = LedgerReply;
    type Cast = NoMessage;

    fn initial_state(_account: &String) -> LedgerState {
        LedgerState::default()
    }

    async fn handle_call(
        call: LedgerCall,
        ctx: &GrainCtx<Self>,
    ) -> Result<LedgerReply, GrainError> {
        match call {
            LedgerCall::Deposit { cents } => Ok(ctx.update(|s| {
                s.balance_cents += cents;
                s.vip_fee_waiver |= s.balance_cents >= VIP_BALANCE_CENTS;
                LedgerReply::Balance(s.balance_cents)
            })),
            LedgerCall::FeeWaiver => Ok(ctx.state(|s| LedgerReply::FeeWaiver(s.vip_fee_waiver))),
            LedgerCall::ReceiveTransfer {
                transfer_id,
                sender,
                cents,
                settle_at_ms,
            } => receive_transfer(ctx, transfer_id, sender, cents, settle_at_ms).await,
            LedgerCall::TransferTo {
                recipient,
                cents,
                settle_at_ms,
            } => transfer(ctx, recipient, cents, settle_at_ms).await,
            LedgerCall::Inspect => Ok(LedgerReply::State(ctx.state(Clone::clone))),
        }
    }

    async fn on_reminder(
        reminder: ReminderDelivery,
        ctx: &GrainCtx<Self>,
    ) -> Result<(), GrainError> {
        // Step 4: a durable reminder woke this account at settlement time.
        let receipt = String::from_utf8_lossy(&reminder.payload).into_owned();
        ctx.update(|s| s.settlement_notices.push(format!("settled {receipt}")));
        Ok(())
    }

    fn upcast(from_schema: u32, state_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        schema_migration::upcast_state(from_schema, state_bytes)
    }

    fn upcast_entry(from_schema: u32, call_bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
        schema_migration::upcast_call(from_schema, call_bytes)
    }
}

async fn transfer(
    ctx: &GrainCtx<LedgerGrain>,
    recipient: String,
    cents: i64,
    settle_at_ms: u64,
) -> Result<LedgerReply, GrainError> {
    let (balance_cents, transfer_number) = ctx.state(|s| (s.balance_cents, s.transfers_sent + 1));
    if balance_cents < cents + TRANSFER_FEE_CENTS {
        return Ok(LedgerReply::InsufficientFunds { balance_cents });
    }

    // State is only borrowed inside `ctx.state` and `ctx.update`, so nothing
    // is held across this `.await` while the recipient calls back.
    let sender = ctx.id().clone();
    let transfer_id = format!("{sender}-transfer-{transfer_number}");
    let credit = LedgerCall::ReceiveTransfer {
        transfer_id,
        sender,
        cents,
        settle_at_ms,
    };
    let LedgerReply::Received { fee_cents, receipt } =
        ctx.grain::<LedgerGrain>(&recipient).call(credit).await?
    else {
        unreachable!("ReceiveTransfer always replies with Received");
    };

    Ok(ctx.update(|s| {
        s.balance_cents -= cents + fee_cents;
        s.transfers_sent += 1;
        s.last_receipt = Some(receipt.clone());
        LedgerReply::Transferred {
            balance_cents: s.balance_cents,
            fee_cents,
            receipt,
        }
    }))
}

async fn receive_transfer(
    ctx: &GrainCtx<LedgerGrain>,
    transfer_id: String,
    sender: String,
    cents: i64,
    settle_at_ms: u64,
) -> Result<LedgerReply, GrainError> {
    // Step 2: the recipient asks the sender for its VIP status. The sender is
    // still waiting for this reply, and `CallChain` lets the question in
    // because it belongs to the same transfer.
    let waiver = ctx
        .grain::<LedgerGrain>(&sender)
        .call(LedgerCall::FeeWaiver)
        .await?;
    let fee_cents = if waiver == LedgerReply::FeeWaiver(true) {
        0
    } else {
        TRANSFER_FEE_CENTS
    };

    // `ctx.effect` runs the outside call and records its result in the WAL.
    // When the account is rebuilt from the WAL, the recorded receipt is
    // returned and the gateway is not called again. A crash between the call
    // and the record makes the rebuild call again; the transfer id is the
    // gateway's idempotency key, so that repeat returns the first receipt.
    let receipt = ctx
        .effect(|| Ok(audit_gateway::report_transfer(&transfer_id, cents)))
        .await?;

    // A reminder is stored in the WAL too, so it fires even if the account is
    // asleep when settlement time arrives.
    let settlement = ReminderSchedule::OneShot {
        due_epoch_ms: settle_at_ms,
    };
    ctx.schedule_reminder("settlement", settlement, receipt.clone().into_bytes())
        .await?;

    ctx.update(|s| {
        s.balance_cents += cents;
        s.last_receipt = Some(receipt.clone());
    });
    Ok(LedgerReply::Received { fee_cents, receipt })
}
