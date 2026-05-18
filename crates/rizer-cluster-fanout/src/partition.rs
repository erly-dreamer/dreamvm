use std::collections::{BTreeSet, HashMap};

use rizer_symbols::NodeName;

/// Point-in-time snapshot of cluster-membership agreement.
///
/// Built by [`FleetSession::partition_view`] from each peer's
/// `erlang:nodes()` view. The `consensus_set` is the intersection of every
/// peer's view; `disagreement` lists `(missing_node, observer)` pairs where
/// `observer` does not see `missing_node` in its view.
#[derive(Debug)]
pub struct PartitionView {
    /// Every peer's `nodes()` view, keyed by the observing node.
    pub views_by_node: HashMap<NodeName, Vec<NodeName>>,
    /// Intersection of all views: nodes that every peer agrees are connected.
    pub consensus_set: BTreeSet<NodeName>,
    /// Pairs of `(missing_node, observer)` where `observer`'s view does not
    /// include `missing_node`. Sorted by `(missing_node, observer)` for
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
    /// `consensus_set` is the intersection of all views; `disagreement` is
    /// the sorted list of `(missing_node, observer)` pairs where `observer`
    /// does not see `missing_node` in its local view. Returns an empty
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

        // consensus_set = intersection of all views.
        let mut consensus_set: BTreeSet<NodeName> = views_by_node
            .values()
            .next()
            .map(|v| v.iter().cloned().collect())
            .unwrap_or_default();

        for view in views_by_node.values() {
            let view_set: BTreeSet<NodeName> = view.iter().cloned().collect();
            consensus_set = consensus_set.intersection(&view_set).cloned().collect();
        }

        // all_views_union: every node that appears in any view.
        let mut all_views_union: BTreeSet<NodeName> = BTreeSet::new();
        for view in views_by_node.values() {
            for n in view {
                all_views_union.insert(n.clone());
            }
        }

        // disagreement: for each (observer, view), for each n in all_views_union
        // that is absent from view, push (n, observer).
        let mut disagreement: Vec<(NodeName, NodeName)> = Vec::new();
        for (observer, view) in &views_by_node {
            let view_set: BTreeSet<NodeName> = view.iter().cloned().collect();
            for n in &all_views_union {
                if !view_set.contains(n) {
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
