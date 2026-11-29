//! An API hit counter that keeps counting on both sides of a network split.
//!
//! Analytics counters can tolerate a short disagreement, but dropping hits
//! during an outage would make dashboards and usage reports wrong. This grain
//! chooses availability: a node cut off from the majority keeps recording hits
//! in a local side copy (a "branch"), and after the network heals DREAM folds
//! each branch back into the main copy with the `MERGE` function below.

use std::collections::BTreeMap;

use dreamvm::codec::{Decode, Encode};
use dreamvm::grain::{
    BranchMeta, DurabilityMode, GrainCtx, GrainError, GrainOptions, GrainSpec, MergeFn,
    PartitionPolicy,
};

/// Hits per ingress node, for example `{"alpha": 3, "beta": 2}`.
pub type HitsByNode = BTreeMap<String, u64>;

/// Requests the counter accepts.
#[derive(Clone, Debug, Encode, Decode, PartialEq, Eq)]
pub enum CounterCall {
    /// Count one API hit that arrived at the named ingress node.
    Hit { ingress: String },
    /// Read the per-node totals.
    Totals,
}

pub struct ApiHitCounter;

impl GrainSpec for ApiHitCounter {
    const GRAIN_TYPE: &'static str = "api_hit_counter";
    const OPTIONS: GrainOptions = GrainOptions::single()
        // Record every committed hit in storage, so reconciling after a split
        // rebuilds the main copy from storage with nothing missing.
        .durability(DurabilityMode::Journal)
        // Keep accepting hits on a minority node instead of refusing them.
        .partition(PartitionPolicy::Availability);

    type Key = String;
    type State = HitsByNode;
    type Call = CounterCall;
    type Reply = HitsByNode;
    type Cast = ();

    /// A branch starts from this empty map, so it holds only the hits
    /// recorded while its node was cut off. Adding each node's branch count
    /// to the main copy therefore counts every hit exactly once.
    const MERGE: Option<MergeFn<HitsByNode>> = Some(add_branch_hits);

    fn initial_state(_endpoint: &String) -> HitsByNode {
        HitsByNode::new()
    }

    async fn handle_call(
        call: CounterCall,
        ctx: &GrainCtx<Self>,
    ) -> Result<HitsByNode, GrainError> {
        Ok(match call {
            CounterCall::Hit { ingress } => ctx.update(|hits| {
                *hits.entry(ingress).or_default() += 1;
                hits.clone()
            }),
            CounterCall::Totals => ctx.state(Clone::clone),
        })
    }
}

/// Folds one branch into the main copy. Counts only ever grow, so the
/// result does not depend on the order in which branches are merged.
fn add_branch_hits(
    main: &mut HitsByNode,
    branch: HitsByNode,
    _meta: &BranchMeta,
) -> Result<(), GrainError> {
    for (node, hits) in branch {
        *main.entry(node).or_default() += hits;
    }
    Ok(())
}
