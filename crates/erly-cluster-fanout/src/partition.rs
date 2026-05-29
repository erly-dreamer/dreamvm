use std::collections::{BTreeSet, HashMap};

use erly_symbols::NodeName;

/// Point-in-time snapshot of cluster-membership agreement.
///
/// Built by [`FleetSession::partition_view`](crate::FleetSession::partition_view) from each peer's
/// `erlang:nodes()` view. `views_by_node` preserves the raw per-peer
/// `nodes()` output verbatim (so consumers see exactly what each peer
/// reported); the derived `consensus_set` and `disagreement` treat every
/// observer as a member of its own view, matching OTP semantics where
/// `erlang:nodes()` lists every visible peer *except* self
/// (erlang.erl: `nodes() -> nodes(visible)`).
#[derive(Debug)]
pub struct PartitionView {
    /// Every peer's `nodes()` view, keyed by the observing node. Stored
    /// verbatim: each list excludes the observer itself, matching the raw
    /// OTP contract.
    pub views_by_node: HashMap<NodeName, Vec<NodeName>>,
    /// Intersection of every observer's view *after self-normalisation*: a
    /// node `N` is in `consensus_set` iff every observer either is `N` or
    /// has `N` in its raw view. So a fully-connected three-node cluster
    /// yields `{n1, n2, n3}` despite each raw `nodes()` list excluding
    /// self.
    pub consensus_set: BTreeSet<NodeName>,
    /// Pairs of `(missing_node, observer)` where `observer`'s self-
    /// normalised view does not include `missing_node`. Observers are
    /// treated as present in their own view, so no `(observer, observer)`
    /// self-pairs ever appear. Sorted by `(missing_node, observer)` for
    /// stable output.
    pub disagreement: Vec<(NodeName, NodeName)>,
}

impl PartitionView {
    /// Compute a `PartitionView` from a raw `views_by_node` map.
    ///
    /// Typically the map is gathered by fanning `erlang:nodes()` across the
    /// fleet via [`FleetSession::partition_view`](crate::FleetSession::partition_view),
    /// but any source of per-observer membership views is valid -- e.g. a
    /// tool building a snapshot from cached telemetry, or a diagnostic
    /// exercising the consensus computation against constructed input.
    ///
    /// The input map is preserved verbatim in `views_by_node`. For the
    /// derived sets, each observer's view is normalised by inserting the
    /// observer itself before computing the intersection (consensus) and
    /// missing-node pairs (disagreement). This matches OTP's
    /// `erlang:nodes()` contract: an observer is a member of its own
    /// cluster, the `nodes()` list just omits self. Returns an empty
    /// `PartitionView` (no consensus, no disagreement) when `views_by_node`
    /// is empty.
    pub fn compute(views_by_node: HashMap<NodeName, Vec<NodeName>>) -> Self {
        if views_by_node.is_empty() {
            return Self {
                views_by_node,
                consensus_set: BTreeSet::new(),
                disagreement: Vec::new(),
            };
        }

        // Self-normalised per-observer views: each observer is treated as
        // present in its own view (`erlang:nodes()` omits self by OTP
        // contract).
        let normalised: HashMap<NodeName, BTreeSet<NodeName>> = views_by_node
            .iter()
            .map(|(observer, view)| {
                let mut set: BTreeSet<NodeName> = view.iter().cloned().collect();
                set.insert(observer.clone());
                (observer.clone(), set)
            })
            .collect();

        // consensus_set = intersection of all normalised views.
        let mut iter = normalised.values();
        let mut consensus_set: BTreeSet<NodeName> =
            iter.next().cloned().expect("non-empty map: checked above");
        for view in iter {
            consensus_set = consensus_set.intersection(view).cloned().collect();
        }

        // all_views_union: every node that appears in any normalised view.
        let mut all_views_union: BTreeSet<NodeName> = BTreeSet::new();
        for view in normalised.values() {
            for n in view {
                all_views_union.insert(n.clone());
            }
        }

        // disagreement: for each (observer, normalised view), for each n in
        // all_views_union absent from view, push (n, observer). Self-pairs
        // cannot occur because each normalised view contains its observer.
        let mut disagreement: Vec<(NodeName, NodeName)> = Vec::new();
        for (observer, view) in &normalised {
            for n in &all_views_union {
                if !view.contains(n) {
                    disagreement.push((n.clone(), observer.clone()));
                }
            }
        }
        disagreement.sort();

        Self {
            views_by_node,
            consensus_set,
            disagreement,
        }
    }
}
