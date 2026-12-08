//! One tenant's prepaid API credit wallet, written as a clustered grain.
//!
//! A grain is an actor addressed by a name such as `"tenant-7"`. Any node in
//! the cluster can call it; DREAM starts it on the node that owns that name and
//! routes every call there, so the wallet has exactly one writer.
//!
//! Money must never be spent twice, so the wallet chooses consistency over
//! availability: a node that cannot reach a majority of the cluster refuses
//! wallet calls instead of guessing.

use std::time::Duration;

use dreamvm::codec::{Decode, Encode};
use dreamvm::grain::{
    DurabilityMode, GrainCtx, GrainError, GrainOptions, GrainSpec, PartitionPolicy,
};
use dreamvm::process::NoMessage;

/// How long a node may keep serving wallet calls after it last heard from a
/// majority of the cluster. Short here so the walkthrough sees the effect
/// quickly; production values are usually a few seconds.
pub const WALLET_LEASE: Duration = Duration::from_millis(400);

/// Requests a wallet accepts.
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub enum WalletCall {
    /// Add prepaid credits.
    TopUp { credits: u64 },
    /// Charge credits for API usage, refusing to go below zero.
    Spend { credits: u64 },
    /// Read the balance.
    Balance,
}

/// Replies a wallet sends back.
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub enum WalletReply {
    Balance(u64),
    Charged { balance: u64 },
    Insufficient { balance: u64 },
}

pub struct QuotaWallet;

impl GrainSpec for QuotaWallet {
    const GRAIN_TYPE: &'static str = "quota_wallet";
    const OPTIONS: GrainOptions = GrainOptions::single()
        // Record every committed call, so a crash loses nothing that was
        // acknowledged.
        .durability(DurabilityMode::Journal)
        // Serve calls only while this node holds a majority lease: with 3
        // voters, a node needs to reach itself and at least one other.
        .partition(PartitionPolicy::Consistency {
            lease_ttl: WALLET_LEASE,
        });

    type Key = String;
    type State = u64;
    type Call = WalletCall;
    type Reply = WalletReply;
    type Cast = NoMessage;

    fn initial_state(_tenant: &String) -> u64 {
        0
    }

    async fn handle_call(
        call: WalletCall,
        ctx: &GrainCtx<Self>,
    ) -> Result<WalletReply, GrainError> {
        Ok(ctx.update(|balance| match call {
            WalletCall::TopUp { credits } => {
                *balance += credits;
                WalletReply::Balance(*balance)
            }
            WalletCall::Spend { credits } if credits <= *balance => {
                *balance -= credits;
                WalletReply::Charged { balance: *balance }
            }
            WalletCall::Spend { .. } => WalletReply::Insufficient { balance: *balance },
            WalletCall::Balance => WalletReply::Balance(*balance),
        }))
    }
}
