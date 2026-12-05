use std::collections::{BTreeSet, HashMap};

use crate::deps::erly_dist_pool_blocking::SkipReason;
use erly_symbols::NodeName;

use crate::cluster::fanout::error::FleetError;

/// Cluster-membership agreement assembled from per-peer observations.
///
/// Built by [`FleetSession::partition_view`](crate::cluster::fanout::FleetSession::partition_view) from each peer's
/// `erlang:nodes(connected)` view. Each peer's view is gathered when its
/// own answer arrives, so the result reflects observations taken at
/// slightly different moments rather than one shared instant.
/// `views_by_node` preserves the raw per-peer
/// `nodes(connected)` output verbatim (so callers see exactly what each peer
/// reported); the derived `consensus_set` and `disagreement` treat every
/// observer as a member of its own view, matching OTP semantics where
/// `erlang:nodes(connected)` lists every visible or hidden peer *except* self.
///
/// The consensus computation runs over the peers that answered
/// (`views_by_node`). Peers that failed to answer or were not in `Up` state
/// are surfaced separately in `unreachable` and `skipped`, so a caller can
/// distinguish "node did not answer" from "node answered with a divergent
/// view." Silently folding non-answering peers into the consensus would
/// compute agreement over a partial subset and hide a partitioned fleet
/// behind a confident-looking `consensus_set`.
#[derive(Debug)]
pub struct PartitionView {
    /// Every peer's membership view, keyed by the observing node. Stored
    /// verbatim: each list excludes the observer itself, matching the raw
    /// OTP contract.
    pub views_by_node: HashMap<NodeName, Vec<NodeName>>,
    /// Intersection of every observer's view *after self-normalisation*: a
    /// node `N` is in `consensus_set` iff every observer either is `N` or
    /// has `N` in its raw view. So a fully-connected three-node cluster
    /// yields `{n1, n2, n3}` despite each raw view list excluding
    /// self.
    pub consensus_set: BTreeSet<NodeName>,
    /// Pairs of `(missing_node, observer)` where `observer`'s self-
    /// normalised view does not include `missing_node`. Observers are
    /// treated as present in their own view, so no `(observer, observer)`
    /// self-pairs ever appear. Sorted by `(missing_node, observer)` for
    /// stable output.
    pub disagreement: Vec<(NodeName, NodeName)>,
    /// Peers that were dispatched to but produced no view: the
    /// `nodes(connected)` call failed (timeout, adapter error, mid-call
    /// disconnect, ...), or the peer's worker command channel was full at
    /// dispatch time so the query never left. With `fan_out_wait_connecting`
    /// enabled this also covers a peer that reached `Up` during the wait
    /// window and then failed. These contribute *nothing* to `consensus_set` or
    /// `disagreement`; a caller inspects this set to tell "node
    /// unreachable" from "node sees a different cluster." Empty when the
    /// view is built via [`PartitionView::compute`] from constructed input.
    pub unreachable: Vec<(NodeName, FleetError)>,
    /// Peers named in the pool but not in `Up` state when the survey
    /// started; the query was never dispatched to them. The carried
    /// `SkipReason` distinguishes `Connecting` / `Reconnecting` / `Failed`
    /// / `Removed`. Empty when the view is built via
    /// [`PartitionView::compute`] from constructed input.
    pub skipped: Vec<(NodeName, SkipReason)>,
}

impl PartitionView {
    /// Compute a `PartitionView` from a raw `views_by_node` map.
    ///
    /// Typically the map is gathered by fanning `erlang:nodes(connected)` across the
    /// fleet via [`FleetSession::partition_view`](crate::cluster::fanout::FleetSession::partition_view),
    /// but any source of per-observer membership views is valid: a tool
    /// building a snapshot from cached telemetry, or a diagnostic exercising
    /// the consensus computation against constructed input.
    ///
    /// The input map is preserved verbatim in `views_by_node`. For the
    /// derived sets, each observer's view is normalised by inserting the
    /// observer itself before computing the intersection (consensus) and
    /// missing-node pairs (disagreement). This matches OTP's
    /// `erlang:nodes(connected)` contract: an observer is a member of its own
    /// cluster, the returned list just omits self. Returns an empty
    /// `PartitionView` (no consensus, no disagreement) when `views_by_node`
    /// is empty.
    ///
    /// `unreachable` and `skipped` are left empty: this constructor takes
    /// only the answering peers' views.
    /// [`FleetSession::partition_view`](crate::cluster::fanout::FleetSession::partition_view)
    /// uses [`PartitionView::compute_with_outcomes`] to carry the failed
    /// and skipped peers alongside the consensus.
    pub fn compute(views_by_node: HashMap<NodeName, Vec<NodeName>>) -> Self {
        Self::compute_with_outcomes(views_by_node, Vec::new(), Vec::new())
    }

    /// Compute a `PartitionView` from the answering peers' views plus the
    /// peers that failed to answer (`unreachable`) and the peers that were
    /// not dispatched to (`skipped`).
    ///
    /// `views_by_node` drives the consensus / disagreement computation
    /// exactly as in [`PartitionView::compute`]; `unreachable` and `skipped`
    /// are carried verbatim so a caller can tell a non-answering peer from
    /// a divergent one. A partition diagnostic that ignored the
    /// non-answering peers would compute a falsely-confident consensus over a
    /// partial subset.
    pub fn compute_with_outcomes(
        views_by_node: HashMap<NodeName, Vec<NodeName>>,
        unreachable: Vec<(NodeName, FleetError)>,
        skipped: Vec<(NodeName, SkipReason)>,
    ) -> Self {
        if views_by_node.is_empty() {
            return Self {
                views_by_node,
                consensus_set: BTreeSet::new(),
                disagreement: Vec::new(),
                unreachable,
                skipped,
            };
        }

        // Self-normalised per-observer views: each observer is treated as
        // present in its own view (`erlang:nodes(connected)` omits self by OTP
        // contract).
        let normalised: HashMap<&NodeName, BTreeSet<&NodeName>> = views_by_node
            .iter()
            .map(|(observer, view)| {
                let mut set: BTreeSet<&NodeName> = view.iter().collect();
                set.insert(observer);
                (observer, set)
            })
            .collect();

        // consensus_set = intersection of all normalised views.
        let mut iter = normalised.values();
        let mut consensus_refs: BTreeSet<&NodeName> =
            iter.next().cloned().expect("non-empty map: checked above");
        for view in iter {
            consensus_refs.retain(|node| view.contains(node));
        }
        let consensus_set = consensus_refs.into_iter().cloned().collect();

        // all_views_union: every node that appears in any normalised view.
        let all_views_union: BTreeSet<&NodeName> = normalised
            .values()
            .flat_map(|view| view.iter().copied())
            .collect();

        // disagreement: for each (observer, normalised view), for each n in
        // all_views_union absent from view, push (n, observer). Self-pairs
        // cannot occur because each normalised view contains its observer.
        let mut disagreement: Vec<(NodeName, NodeName)> = Vec::new();
        for (observer, view) in &normalised {
            for &n in &all_views_union {
                if !view.contains(n) {
                    disagreement.push((n.clone(), (*observer).clone()));
                }
            }
        }
        disagreement.sort();

        Self {
            views_by_node,
            consensus_set,
            disagreement,
            unreachable,
            skipped,
        }
    }
}
