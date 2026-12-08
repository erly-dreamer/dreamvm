//! Reading accounts written by an older release.
//!
//! Version 1 of the ledger stored only a balance and accepted only deposits.
//! Its WAL records are still on disk after the upgrade. When an old account
//! wakes, DREAM sees that its records carry `schema = 1` and passes each one
//! through these functions to turn it into the current version 2 shape.

use dreamvm::codec::{Decode, Encode};
use dreamvm::grain::storage::{decode_grain_bytes, encode_grain_bytes};
use dreamvm::grain::{DurabilityMode, GrainCtx, GrainError, GrainOptions, GrainSpec};
use dreamvm::process::NoMessage;

use crate::ledger_grain::{LedgerCall, LedgerState, VIP_BALANCE_CENTS};

/// Account state as version 1 stored it.
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub struct LedgerStateV1 {
    pub balance_cents: i64,
}

/// The only request version 1 knew.
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub enum LedgerCallV1 {
    Deposit(i64),
}

/// Upgrade a stored account snapshot from `from_schema` to the next version.
pub fn upcast_state(from_schema: u32, bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
    match from_schema {
        1 => {
            let old: LedgerStateV1 = decode_grain_bytes(bytes)?;
            encode_grain_bytes(&LedgerState {
                balance_cents: old.balance_cents,
                vip_fee_waiver: old.balance_cents >= VIP_BALANCE_CENTS,
                ..LedgerState::default()
            })
        }
        _ => Err(GrainError::MissingUpcast {
            from_schema,
            target_schema: 2,
        }),
    }
}

/// Upgrade one logged request from `from_schema` to the next version, so it
/// can be replayed by the current `handle_call`.
pub fn upcast_call(from_schema: u32, bytes: &[u8]) -> Result<Vec<u8>, GrainError> {
    match from_schema {
        1 => {
            let LedgerCallV1::Deposit(cents) = decode_grain_bytes(bytes)?;
            encode_grain_bytes(&LedgerCall::Deposit { cents })
        }
        _ => Err(GrainError::MissingJournalUpcast {
            from_schema,
            target_schema: 2,
        }),
    }
}

/// The ledger as version 1 shipped it. Step 5 uses it to write an old WAL.
pub struct LedgerGrainV1;

impl GrainSpec for LedgerGrainV1 {
    const GRAIN_TYPE: &'static str = "payment_ledger";
    const OPTIONS: GrainOptions = GrainOptions::single()
        .durability(DurabilityMode::Journal)
        .schema(1);

    type Key = String;
    type State = LedgerStateV1;
    type Call = LedgerCallV1;
    type Reply = i64;
    type Cast = NoMessage;

    fn initial_state(_account: &String) -> LedgerStateV1 {
        LedgerStateV1 { balance_cents: 0 }
    }

    async fn handle_call(call: LedgerCallV1, ctx: &GrainCtx<Self>) -> Result<i64, GrainError> {
        let LedgerCallV1::Deposit(cents) = call;
        Ok(ctx.update(|s| {
            s.balance_cents += cents;
            s.balance_cents
        }))
    }
}
