//! Unit tests for `rizer-cluster-fanout`.
//!
//! No I/O. No `#[ignore]`. These run in every `cargo test` invocation.
//!
//! Coverage:
//! - `FleetResult` bookkeeping invariants (`is_complete`, `success_count`,
//!   `failure_count`).
//! - `FleetError` variant construction and `Display`.
//! - `HealthFingerprint` shape construction.
//! - `PartitionView` consensus-set and disagreement computation against
//!   hand-constructed `views_by_node` maps.

use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

use rizer_cluster_fanout::{FleetError, FleetResult, HealthFingerprint, PartitionView};
use rizer_symbols::NodeName;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn node(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name in test")
}

fn make_fleet_result<T>(
    successes: Vec<(&str, T)>,
    failures: Vec<(&str, FleetError)>,
    skipped: Vec<&str>,
) -> FleetResult<T> {
    FleetResult {
        successes: successes.into_iter().map(|(n, v)| (node(n), v)).collect(),
        failures: failures.into_iter().map(|(n, e)| (node(n), e)).collect(),
        skipped: skipped.into_iter().map(node).collect(),
    }
}

// ---------------------------------------------------------------------------
// FleetResult bookkeeping
// ---------------------------------------------------------------------------

#[test]
fn fleet_result_is_complete_all_success() {
    let r: FleetResult<u32> = make_fleet_result(
        vec![("n1@127.0.0.1", 1), ("n2@127.0.0.1", 2)],
        vec![],
        vec![],
    );
    assert!(r.is_complete());
    assert_eq!(r.success_count(), 2);
    assert_eq!(r.failure_count(), 0);
}

#[test]
fn fleet_result_is_complete_false_with_failure() {
    let r: FleetResult<u32> = make_fleet_result(
        vec![("n1@127.0.0.1", 1)],
        vec![("n2@127.0.0.1", FleetError::Timeout)],
        vec![],
    );
    assert!(!r.is_complete());
    assert_eq!(r.success_count(), 1);
    assert_eq!(r.failure_count(), 1);
}

#[test]
fn fleet_result_is_complete_false_with_skipped() {
    let r: FleetResult<u32> =
        make_fleet_result(vec![("n1@127.0.0.1", 1)], vec![], vec!["n2@127.0.0.1"]);
    assert!(!r.is_complete());
    assert_eq!(r.success_count(), 1);
    assert_eq!(r.failure_count(), 0);
    assert_eq!(r.skipped.len(), 1);
}

#[test]
fn fleet_result_empty_is_complete() {
    let r: FleetResult<u32> = make_fleet_result(vec![], vec![], vec![]);
    assert!(r.is_complete());
    assert_eq!(r.success_count(), 0);
    assert_eq!(r.failure_count(), 0);
}

#[test]
fn fleet_result_mixed_buckets() {
    let r: FleetResult<u32> = make_fleet_result(
        vec![("n1@127.0.0.1", 42)],
        vec![("n2@127.0.0.1", FleetError::Adapter("io error".to_owned()))],
        vec!["n3@127.0.0.1"],
    );
    // Total peer count = 1 + 1 + 1 = 3
    assert!(!r.is_complete());
    assert_eq!(r.success_count() + r.failure_count() + r.skipped.len(), 3);
}

// ---------------------------------------------------------------------------
// FleetError variant construction and Display
// ---------------------------------------------------------------------------

#[test]
fn fleet_error_cluster_display() {
    let e = FleetError::Cluster("bad reply shape".to_owned());
    let s = e.to_string();
    assert!(s.contains("cluster error"), "got: {s}");
    assert!(s.contains("bad reply shape"), "got: {s}");
}

#[test]
fn fleet_error_adapter_display() {
    let e = FleetError::Adapter("connection reset".to_owned());
    let s = e.to_string();
    assert!(s.contains("adapter error"), "got: {s}");
    assert!(s.contains("connection reset"), "got: {s}");
}

#[test]
fn fleet_error_timeout_display() {
    let e = FleetError::Timeout;
    let s = e.to_string();
    assert!(s.contains("timeout"), "got: {s}");
}

#[test]
fn fleet_error_no_peers_display() {
    let e = FleetError::NoPeers;
    let s = e.to_string();
    assert!(s.contains("no peers"), "got: {s}");
}

// ---------------------------------------------------------------------------
// HealthFingerprint shape
// ---------------------------------------------------------------------------

#[test]
fn health_fingerprint_fields() {
    let fp = HealthFingerprint {
        process_count: 1234,
        memory_total: 67_890_000,
        run_queue: 3,
        at: Instant::now(),
    };
    assert_eq!(fp.process_count, 1234);
    assert_eq!(fp.memory_total, 67_890_000);
    assert_eq!(fp.run_queue, 3);
}

// ---------------------------------------------------------------------------
// PartitionView consensus + disagreement
// ---------------------------------------------------------------------------

fn build_partition_view(raw: Vec<(&str, Vec<&str>)>) -> PartitionView {
    let views_by_node: HashMap<NodeName, Vec<NodeName>> = raw
        .iter()
        .map(|(obs, view)| (node(obs), view.iter().map(|n| node(n)).collect()))
        .collect();

    // Compute consensus_set = intersection of all views.
    let mut consensus_set: BTreeSet<NodeName> = views_by_node
        .values()
        .next()
        .map(|v| v.iter().cloned().collect())
        .unwrap_or_default();

    for view in views_by_node.values() {
        let vs: BTreeSet<NodeName> = view.iter().cloned().collect();
        consensus_set = consensus_set.intersection(&vs).cloned().collect();
    }

    // all_views_union
    let mut all_views_union: BTreeSet<NodeName> = BTreeSet::new();
    for view in views_by_node.values() {
        for n in view {
            all_views_union.insert(n.clone());
        }
    }

    // disagreement
    let mut disagreement: Vec<(NodeName, NodeName)> = Vec::new();
    for (observer, view) in &views_by_node {
        let vs: BTreeSet<NodeName> = view.iter().cloned().collect();
        for n in &all_views_union {
            if !vs.contains(n) {
                disagreement.push((n.clone(), observer.clone()));
            }
        }
    }
    disagreement.sort();

    PartitionView {
        views_by_node,
        consensus_set,
        disagreement,
    }
}

#[test]
fn partition_view_healthy_three_nodes() {
    // All three nodes agree on the same two peers.
    // OTP semantics: `erlang:nodes()` returns *other* nodes, not self.
    // So n1 sees [n2, n3]; n2 sees [n1, n3]; n3 sees [n1, n2].
    let pv = build_partition_view(vec![
        ("n1@127.0.0.1", vec!["n2@127.0.0.1", "n3@127.0.0.1"]),
        ("n2@127.0.0.1", vec!["n1@127.0.0.1", "n3@127.0.0.1"]),
        ("n3@127.0.0.1", vec!["n1@127.0.0.1", "n2@127.0.0.1"]),
    ]);

    // union = {n1, n2, n3}.
    // consensus = intersection of [n2,n3] ∩ [n1,n3] ∩ [n1,n2] = {} (no node
    // appears in all three views -- each node sees the others but not itself).
    assert_eq!(
        pv.consensus_set.len(),
        0,
        "intersection of complementary views is empty"
    );

    // disagreement: each observer doesn't see itself. Since n1 is in the union
    // (n2 and n3 report seeing n1) but n1's own view doesn't include n1 ->
    // (n1, n1). Same for n2 and n3. Three "self-disagreement" entries.
    assert_eq!(
        pv.disagreement.len(),
        3,
        "each node disagrees about itself: {:?}",
        pv.disagreement
    );
    // Each missing_node == observer (self-disagreement).
    for (missing, observer) in &pv.disagreement {
        assert_eq!(missing, observer, "expected self-disagreement pairs");
    }
}

#[test]
fn partition_view_split_brain() {
    // n1 sees n2 but not n3; n2 sees n1 but not n3; n3 sees nobody.
    let pv = build_partition_view(vec![
        ("n1@127.0.0.1", vec!["n2@127.0.0.1"]),
        ("n2@127.0.0.1", vec!["n1@127.0.0.1"]),
        ("n3@127.0.0.1", vec![]),
    ]);

    // union = {n1, n2} (n3 appears in no view).
    // n1 doesn't see n1 itself -> (n1, n1); n2 doesn't see n2 -> (n2, n2).
    // n3 sees neither n1 nor n2 -> (n1, n3) and (n2, n3).
    // Total: 4 disagreement entries.
    assert_eq!(
        pv.disagreement.len(),
        4,
        "expected 4 disagreements (self-pairs + n3 misses both): {:?}",
        pv.disagreement
    );

    // n3 should appear as observer for n1 and n2.
    let n3 = node("n3@127.0.0.1");
    let n3_as_observer: Vec<&(NodeName, NodeName)> = pv
        .disagreement
        .iter()
        .filter(|(_, obs)| obs == &n3)
        .collect();
    assert_eq!(
        n3_as_observer.len(),
        2,
        "n3 should disagree about n1 and n2: {:?}",
        pv.disagreement
    );
}

#[test]
fn partition_view_single_node() {
    // Only one Up peer; it sees nobody.
    let pv = build_partition_view(vec![("n1@127.0.0.1", vec![])]);
    assert_eq!(pv.consensus_set.len(), 0);
    assert!(pv.disagreement.is_empty());
    assert_eq!(pv.views_by_node.len(), 1);
}

#[test]
fn partition_view_asymmetric_split() {
    // n1 sees [n2, n3]; n2 sees [n1]; n3 sees [n1].
    // n2 and n3 do not see each other.
    let pv = build_partition_view(vec![
        ("n1@127.0.0.1", vec!["n2@127.0.0.1", "n3@127.0.0.1"]),
        ("n2@127.0.0.1", vec!["n1@127.0.0.1"]),
        ("n3@127.0.0.1", vec!["n1@127.0.0.1"]),
    ]);

    // union = {n1, n2, n3}.
    // Self-disagreements: n1 doesn't see n1 -> (n1, n1);
    //                     n2 doesn't see n2 -> (n2, n2);
    //                     n3 doesn't see n3 -> (n3, n3).
    // Cross-disagreements: n2 misses n3 -> (n3, n2);
    //                      n3 misses n2 -> (n2, n3).
    // Total: 5.
    assert_eq!(
        pv.disagreement.len(),
        5,
        "expected 5 disagreements: {:?}",
        pv.disagreement
    );

    // n3 is missing from n2's view: (n3, n2) pair should be present.
    let n3 = node("n3@127.0.0.1");
    let n2 = node("n2@127.0.0.1");
    assert!(
        pv.disagreement
            .iter()
            .any(|(missing, obs)| missing == &n3 && obs == &n2),
        "n3 should be missing from n2's view: {:?}",
        pv.disagreement
    );
    // n2 is missing from n3's view: (n2, n3) pair should be present.
    assert!(
        pv.disagreement
            .iter()
            .any(|(missing, obs)| missing == &n2 && obs == &n3),
        "n2 should be missing from n3's view: {:?}",
        pv.disagreement
    );
}
