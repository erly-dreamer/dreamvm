use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

use erly_etf::Term;
use erly_inspect::cluster::fanout::{
    FleetError, FleetResult, HealthFingerprint, NodeDownReason, PartitionView, SkipReason,
};
use erly_inspect::cluster::{ClusterError, ReplyParseError, TermDescription};
use erly_symbols::{Atom, NodeName};
use proptest::prelude::*;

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
        // The skip reason is part of the public surface; this helper pins a
        // representative variant (`Removed`) so callers that only care about
        // bookkeeping stay terse.
        skipped: skipped
            .into_iter()
            .map(|n| (node(n), SkipReason::Removed))
            .collect(),
    }
}

fn numbered_node(prefix: &str, idx: usize) -> NodeName {
    node(&format!("{prefix}_{idx}@127.0.0.1"))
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
fn fleet_result_empty_is_not_complete() {
    // A vacuously-empty result (no peers in scope at all) is not complete.
    // Completeness demands positive evidence that at least one peer
    // answered cleanly, so a zero-peer survey reports "no data" rather
    // than vacuously satisfying "every peer answered". (The crate makes
    // the nonempty requirement explicit rather than relying on the
    // universal quantifier, which would be vacuously true here.)
    let r: FleetResult<u32> = make_fleet_result(vec![], vec![], vec![]);
    assert!(!r.is_complete());
    assert_eq!(r.success_count(), 0);
    assert_eq!(r.failure_count(), 0);
}

#[test]
fn fleet_result_mixed_buckets() {
    use std::io;

    let io_err: Box<dyn std::error::Error + Send + Sync + 'static> =
        Box::new(io::Error::new(io::ErrorKind::ConnectionReset, "io error"));

    let r: FleetResult<u32> = make_fleet_result(
        vec![("n1@127.0.0.1", 42)],
        vec![("n2@127.0.0.1", FleetError::Adapter(io_err))],
        vec!["n3@127.0.0.1"],
    );
    // Each bucket must independently hold exactly its own peer: the sum
    // alone cannot catch a peer landing in two buckets or in none.
    assert!(!r.is_complete());
    assert_eq!(r.success_count(), 1);
    assert_eq!(r.failure_count(), 1);
    assert_eq!(r.skipped.len(), 1);
    assert_eq!(r.successes[0].0.as_str(), "n1@127.0.0.1");
    assert_eq!(r.failures[0].0.as_str(), "n2@127.0.0.1");
    assert_eq!(r.skipped[0].0.as_str(), "n3@127.0.0.1");
}

proptest! {
    #[test]
    fn fleet_result_is_complete_matches_bucket_invariant(
        success_count in 0usize..6,
        failure_count in 0usize..6,
        skipped_count in 0usize..6,
    ) {
        let successes = (0..success_count)
            .map(|idx| (numbered_node("prop_success", idx), idx))
            .collect();
        let failures = (0..failure_count)
            .map(|idx| (numbered_node("prop_failure", idx), FleetError::Timeout))
            .collect();
        let skipped = (0..skipped_count)
            .map(|idx| (numbered_node("prop_skipped", idx), SkipReason::Removed))
            .collect();
        let result = FleetResult {
            successes,
            failures,
            skipped,
        };

        prop_assert_eq!(
            result.is_complete(),
            success_count > 0 && failure_count == 0 && skipped_count == 0
        );
        prop_assert_eq!(result.success_count(), success_count);
        prop_assert_eq!(result.failure_count(), failure_count);
    }
}

// ---------------------------------------------------------------------------
// FleetError variant construction and Display
// ---------------------------------------------------------------------------

#[test]
fn fleet_error_cluster_display() {
    let e = FleetError::Cluster(ClusterError::InvalidArgument {
        reason: "bad argument",
    });
    let s = e.to_string();
    assert!(s.contains("cluster request error"), "got: {s}");
    assert!(s.contains("bad argument"), "got: {s}");
}

#[test]
fn fleet_error_bad_reply_display() {
    let e = FleetError::BadReply {
        reason: ReplyParseError::UnexpectedShape {
            context: "system_info(process_count)",
            got: TermDescription::Atom("undefined".to_owned()),
        },
    };
    // The display must carry the whole diagnostic chain: the fleet-level
    // classification, the full parse context, and the retained offending
    // value.
    let s = e.to_string();
    assert!(s.contains("reply parse error"), "got: {s}");
    assert!(
        s.contains("system_info(process_count)"),
        "full context must survive flattening, got: {s}"
    );
    assert!(
        s.contains("undefined"),
        "the rejected value description must survive flattening, got: {s}"
    );
}

#[test]
fn fleet_error_bad_rpc_display() {
    let atom = Atom::from_utf8(b"noconnection").expect("valid atom");
    let e = FleetError::BadRpc(Term::Atom(atom));
    let s = e.to_string();
    assert!(s.contains("badrpc"), "got: {s}");
    assert!(s.contains("noconnection"), "got: {s}");
}

#[test]
fn fleet_error_adapter_display() {
    use std::io;

    let io_err: Box<dyn std::error::Error + Send + Sync + 'static> = Box::new(io::Error::new(
        io::ErrorKind::ConnectionReset,
        "connection reset",
    ));
    let e = FleetError::Adapter(io_err);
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
fn fleet_error_node_down_display() {
    let e = FleetError::NodeDown { reason: None };
    let s = e.to_string();
    assert!(s.contains("node down"), "got: {s}");
}

#[test]
fn fleet_error_peer_gone_display() {
    let e = FleetError::PeerGone {
        node: node("gone@127.0.0.1"),
    };
    let s = e.to_string();
    assert!(s.contains("lost by the pool"), "got: {s}");
    assert!(s.contains("gone@127.0.0.1"), "got: {s}");
}

#[test]
fn fleet_error_no_peers_display() {
    let e = FleetError::NoPeers;
    let s = e.to_string();
    assert!(s.contains("no successes"), "got: {s}");
    assert!(s.contains("skipped"), "got: {s}");
}

#[test]
fn fleet_error_peer_gone_is_distinct_from_node_down() {
    // Pool-level churn (`PeerGone`: the pool lost the peer before any
    // outcome could be attributed to its call) is a different failure kind
    // from a dist-layer mid-call disconnect (`NodeDown`, which may carry a
    // `NodeDownReason`). A consumer must be able to tell them apart
    // programmatically: chasing `PeerGone` with per-peer-timeout tuning is
    // the wrong signal. The assertions pin both the variant separation and
    // its observable Display effect.
    let peer_gone = FleetError::PeerGone {
        node: node("churned@127.0.0.1"),
    };
    let node_down = FleetError::NodeDown {
        reason: Some(NodeDownReason::ConnectionClosed),
    };

    assert!(
        matches!(peer_gone, FleetError::PeerGone { .. }),
        "peer churn must surface as PeerGone, not NodeDown"
    );
    assert!(
        !matches!(peer_gone, FleetError::NodeDown { .. }),
        "PeerGone must not be confusable with NodeDown"
    );
    assert!(matches!(node_down, FleetError::NodeDown { .. }));
    assert_ne!(
        peer_gone.to_string(),
        node_down.to_string(),
        "PeerGone and NodeDown must render as distinct failures"
    );
}

// ---------------------------------------------------------------------------
// FleetError typed discrimination
//
// Demonstrates that consumers can classify failures programmatically,
// without string-matching on a flattened message. The retry/fatal split
// below is one example caller policy: the error variants carry the typed
// cause, and whether a cause warrants a retry is the caller's decision
// (e.g. `BadRpc` retains its reason term for exactly that judgment).
// This is the load-bearing resilience guarantee introduced by the typed
// variants (resilience discipline, `CONTRIBUTING.md`: errors are values, source chain
// preserved).
// ---------------------------------------------------------------------------

#[test]
fn fleet_error_typed_discrimination_timeout_vs_bad_rpc() {
    // A consumer deciding whether to retry a failed peer can distinguish
    // a transient timeout from a definitive {badrpc, Reason} without
    // parsing any string. The predicates below are one example caller
    // policy, not a prescription shipped by this crate.
    let timeout_err = FleetError::Timeout;
    let bad_rpc_err = FleetError::BadRpc(Term::Atom(
        Atom::from_utf8(b"noconnection").expect("valid atom"),
    ));

    let is_retryable =
        |e: &FleetError| matches!(e, FleetError::Timeout | FleetError::NodeDown { .. });
    let is_fatal = |e: &FleetError| {
        matches!(
            e,
            FleetError::BadRpc(_) | FleetError::BadReply { .. } | FleetError::Cluster(_)
        )
    };

    assert!(is_retryable(&timeout_err), "Timeout should be retryable");
    assert!(!is_fatal(&timeout_err), "Timeout should not be fatal");

    assert!(
        !is_retryable(&bad_rpc_err),
        "BadRpc should not be retryable"
    );
    assert!(is_fatal(&bad_rpc_err), "BadRpc should be fatal");
}

#[test]
fn fleet_error_typed_discrimination_cluster_vs_node_down() {
    // ClusterError (encode failure) is a different failure kind from
    // NodeDown (connection lost mid-call); both were collapsed into
    // FleetError::Cluster(String) before this fix.
    let cluster_err = FleetError::Cluster(ClusterError::InvalidArgument {
        reason: "spawn not negotiated",
    });
    let node_down_err = FleetError::NodeDown { reason: None };

    assert!(
        matches!(cluster_err, FleetError::Cluster(_)),
        "encode error should be Cluster"
    );
    assert!(
        matches!(node_down_err, FleetError::NodeDown { .. }),
        "disconnect mid-call should be NodeDown, not Cluster"
    );
}

#[test]
fn fleet_error_typed_discrimination_bad_reply_inner() {
    // Consumers can inspect the inner ReplyParseError to decide how to
    // handle a malformed reply (e.g., surface context for diagnostics).
    let e = FleetError::BadReply {
        reason: ReplyParseError::UnexpectedShape {
            context: "system_info(process_count)",
            got: TermDescription::Nil,
        },
    };

    match &e {
        FleetError::BadReply {
            reason:
                ReplyParseError::UnexpectedShape {
                    context,
                    got: TermDescription::Nil,
                },
        } => {
            assert_eq!(*context, "system_info(process_count)");
        }
        other => panic!("expected BadReply(UnexpectedShape(Nil)), got: {other:?}"),
    }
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
    PartitionView::compute(views_by_node)
}

#[test]
fn partition_view_healthy_three_nodes() {
    // All three nodes agree on the same two peers.
    // OTP semantics: `erlang:nodes()` returns *other* visible nodes, not
    // self (documented in `erts/preloaded/src/erlang.erl` as equivalent to
    // `nodes(visible)`; the preloaded entry is a NIF stub).
    // So n1 sees [n2, n3]; n2 sees [n1, n3]; n3 sees [n1, n2].
    // `PartitionView::compute` normalises each observer's view by inserting
    // the observer into its own view before computing the derived sets, so a
    // fully-connected cluster yields full consensus and zero disagreement.
    let pv = build_partition_view(vec![
        ("n1@127.0.0.1", vec!["n2@127.0.0.1", "n3@127.0.0.1"]),
        ("n2@127.0.0.1", vec!["n1@127.0.0.1", "n3@127.0.0.1"]),
        ("n3@127.0.0.1", vec!["n1@127.0.0.1", "n2@127.0.0.1"]),
    ]);

    // After self-normalisation each observer's effective view is {n1, n2, n3};
    // intersection = {n1, n2, n3}; disagreement empty.
    let n1 = node("n1@127.0.0.1");
    let n2 = node("n2@127.0.0.1");
    let n3 = node("n3@127.0.0.1");
    let expected: std::collections::BTreeSet<NodeName> = [n1, n2, n3].into_iter().collect();
    assert_eq!(
        pv.consensus_set, expected,
        "fully-connected cluster should yield full consensus: {:?}",
        pv.consensus_set
    );
    assert!(
        pv.disagreement.is_empty(),
        "fully-connected cluster should have no disagreement: {:?}",
        pv.disagreement
    );
    // Raw views_by_node retains the unnormalised `nodes()` output: each
    // observer's list still excludes self.
    assert_eq!(pv.views_by_node.len(), 3);
}

#[test]
fn partition_view_split_brain() {
    // n1 sees n2 but not n3; n2 sees n1 but not n3; n3 sees nobody.
    // After self-normalisation: n1's view = {n1, n2}; n2's view = {n1, n2};
    // n3's view = {n3}.
    let pv = build_partition_view(vec![
        ("n1@127.0.0.1", vec!["n2@127.0.0.1"]),
        ("n2@127.0.0.1", vec!["n1@127.0.0.1"]),
        ("n3@127.0.0.1", vec![]),
    ]);

    // union of normalised views = {n1, n2, n3}.
    // consensus = {n1,n2} ∩ {n1,n2} ∩ {n3} = {}.
    // Cross-disagreement pairs (no self-pairs after normalisation):
    //   n1 missing n3 -> (n3, n1)
    //   n2 missing n3 -> (n3, n2)
    //   n3 missing n1 -> (n1, n3)
    //   n3 missing n2 -> (n2, n3)
    assert!(
        pv.consensus_set.is_empty(),
        "split-brain consensus should be empty: {:?}",
        pv.consensus_set
    );
    assert_eq!(
        pv.disagreement.len(),
        4,
        "expected 4 cross-node disagreements, no self-pairs: {:?}",
        pv.disagreement
    );
    // No self-disagreement pairs after self-normalisation.
    for (missing, observer) in &pv.disagreement {
        assert_ne!(
            missing, observer,
            "self-normalisation should eliminate self-pairs: {:?}",
            pv.disagreement
        );
    }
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
    // Only one Up peer; it sees nobody (no other peers connected).
    // After self-normalisation its view = {n1}; consensus = {n1};
    // no disagreement.
    let pv = build_partition_view(vec![("n1@127.0.0.1", vec![])]);
    let n1 = node("n1@127.0.0.1");
    let expected: std::collections::BTreeSet<NodeName> = [n1].into_iter().collect();
    assert_eq!(pv.consensus_set, expected);
    assert!(pv.disagreement.is_empty());
    assert_eq!(pv.views_by_node.len(), 1);
}

#[test]
fn partition_view_asymmetric_split() {
    // n1 sees [n2, n3]; n2 sees [n1]; n3 sees [n1].
    // n2 and n3 do not see each other.
    // After self-normalisation:
    //   n1's view = {n1, n2, n3}
    //   n2's view = {n1, n2}
    //   n3's view = {n1, n3}
    let pv = build_partition_view(vec![
        ("n1@127.0.0.1", vec!["n2@127.0.0.1", "n3@127.0.0.1"]),
        ("n2@127.0.0.1", vec!["n1@127.0.0.1"]),
        ("n3@127.0.0.1", vec!["n1@127.0.0.1"]),
    ]);

    // consensus = {n1,n2,n3} ∩ {n1,n2} ∩ {n1,n3} = {n1}.
    // Cross-disagreement (no self-pairs):
    //   n2 misses n3 -> (n3, n2)
    //   n3 misses n2 -> (n2, n3)
    let n1 = node("n1@127.0.0.1");
    let n2 = node("n2@127.0.0.1");
    let n3 = node("n3@127.0.0.1");
    let expected: std::collections::BTreeSet<NodeName> = [n1].into_iter().collect();
    assert_eq!(
        pv.consensus_set, expected,
        "only n1 should be in consensus: {:?}",
        pv.consensus_set
    );
    assert_eq!(
        pv.disagreement.len(),
        2,
        "expected 2 cross-node disagreements: {:?}",
        pv.disagreement
    );
    for (missing, observer) in &pv.disagreement {
        assert_ne!(
            missing, observer,
            "self-normalisation should eliminate self-pairs: {:?}",
            pv.disagreement
        );
    }
    // n3 is missing from n2's view: (n3, n2) pair should be present.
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

#[test]
fn partition_view_asymmetric() {
    // n1 sees [n2], n2 sees []. Post-normalisation: n1's view = {n1, n2};
    // n2's view = {n2}. Union = {n1, n2}; consensus = {n2}; disagreement:
    // n2 missing n1 -> (n1, n2). No self-pairs.
    let pv = build_partition_view(vec![
        ("n1@127.0.0.1", vec!["n2@127.0.0.1"]),
        ("n2@127.0.0.1", vec![]),
    ]);

    let n1 = node("n1@127.0.0.1");
    let n2 = node("n2@127.0.0.1");
    let expected: std::collections::BTreeSet<NodeName> = [n2.clone()].into_iter().collect();
    assert_eq!(
        pv.consensus_set, expected,
        "only n2 (visible to both observers post-normalisation) should be in \
         consensus: {:?}",
        pv.consensus_set
    );
    assert_eq!(
        pv.disagreement,
        vec![(n1, n2)],
        "expected exactly one cross-node pair, no self-pairs: {:?}",
        pv.disagreement
    );
}

#[test]
fn partition_view_empty() {
    // Empty input: empty consensus, empty disagreement. Sanity.
    let pv = build_partition_view(vec![]);
    assert!(pv.consensus_set.is_empty());
    assert!(pv.disagreement.is_empty());
    assert!(pv.views_by_node.is_empty());
    // `compute` (constructed-input path) carries no unreachable / skipped.
    assert!(pv.unreachable.is_empty());
    assert!(pv.skipped.is_empty());
}

proptest! {
    #[test]
    fn partition_view_preserves_normalised_membership_invariants(
        row_count in 1usize..=5,
        masks in prop::collection::vec(prop::collection::vec(any::<bool>(), 5), 1..=5),
    ) {
        let node_count = row_count.min(masks.len());
        let nodes: Vec<NodeName> = (0..node_count)
            .map(|idx| numbered_node("prop_view", idx))
            .collect();

        let mut raw_views = HashMap::new();
        for observer_idx in 0..node_count {
            let observer = nodes[observer_idx].clone();
            let view = masks[observer_idx]
                .iter()
                .take(node_count)
                .enumerate()
                .filter_map(|(target_idx, include)| {
                    if *include && target_idx != observer_idx {
                        Some(nodes[target_idx].clone())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            raw_views.insert(observer, view);
        }

        let view = PartitionView::compute(raw_views.clone());
        let normalised: HashMap<NodeName, BTreeSet<NodeName>> = raw_views
            .iter()
            .map(|(observer, peers)| {
                let mut set: BTreeSet<NodeName> = peers.iter().cloned().collect();
                set.insert(observer.clone());
                (observer.clone(), set)
            })
            .collect();

        // consensus_set must be the exact intersection of all normalised
        // views, not merely a subset of it: an empty or partial consensus
        // would otherwise satisfy the membership checks while hiding a
        // partitioned fleet behind a confident-looking result.
        let expected_consensus: BTreeSet<&NodeName> = normalised
            .values()
            .flat_map(|peers| peers.iter())
            .filter(|node| normalised.values().all(|peers| peers.contains(*node)))
            .collect();
        let returned_consensus: BTreeSet<&NodeName> = view.consensus_set.iter().collect();
        prop_assert_eq!(
            returned_consensus,
            expected_consensus,
            "consensus_set must equal the intersection of every normalised view"
        );

        // disagreement must be exactly the sorted (missing, observer) pair
        // list over the union of all normalised views: exact comparison
        // rejects missing pairs, repeated pairs, and out-of-domain
        // identities, and pins the documented sort order.
        let union: BTreeSet<&NodeName> = normalised
            .values()
            .flat_map(|peers| peers.iter())
            .collect();
        let mut expected_disagreement: Vec<(NodeName, NodeName)> = Vec::new();
        for (observer, peers) in &normalised {
            for missing in &union {
                if !peers.contains(*missing) {
                    expected_disagreement.push(((*missing).clone(), observer.clone()));
                }
            }
        }
        expected_disagreement.sort();
        prop_assert_eq!(
            view.disagreement,
            expected_disagreement,
            "disagreement must be exactly the sorted absent-pair list over the view union"
        );
    }
}

#[test]
fn partition_view_compute_carries_no_outcomes() {
    // `PartitionView::compute` is the constructed-input constructor: it knows
    // only the answering peers' views, so `unreachable` and `skipped` are
    // empty. The live `partition_view` path uses `compute_with_outcomes`.
    let pv = build_partition_view(vec![
        ("n1@127.0.0.1", vec!["n2@127.0.0.1"]),
        ("n2@127.0.0.1", vec!["n1@127.0.0.1"]),
    ]);
    assert!(pv.unreachable.is_empty());
    assert!(pv.skipped.is_empty());
}

#[test]
fn partition_view_with_outcomes_preserves_unreachable_and_skipped() {
    // The consensus computation runs over the answering peers; the peers that
    // failed to answer (`unreachable`) and were not dispatched to (`skipped`)
    // are carried verbatim, NOT folded into the consensus: a consumer can
    // tell "node did not answer" from "node sees a different cluster."
    // Reverting to `compute(views_only)` would drop both sets and present a
    // falsely-confident consensus.
    let n1 = node("n1@127.0.0.1");
    let n2 = node("n2@127.0.0.1");
    let unreachable_node = node("n3@127.0.0.1");
    let skipped_node = node("n4@127.0.0.1");

    let mut views: HashMap<NodeName, Vec<NodeName>> = HashMap::new();
    views.insert(n1.clone(), vec![n2.clone()]);
    views.insert(n2.clone(), vec![n1.clone()]);

    let pv = PartitionView::compute_with_outcomes(
        views,
        vec![(unreachable_node.clone(), FleetError::Timeout)],
        vec![(skipped_node.clone(), SkipReason::Removed)],
    );

    // Consensus is over the two answering peers only.
    let expected: std::collections::BTreeSet<NodeName> =
        [n1.clone(), n2.clone()].into_iter().collect();
    assert_eq!(pv.consensus_set, expected);

    // The non-answering peer is surfaced, not silently dropped.
    assert_eq!(pv.unreachable.len(), 1);
    assert_eq!(pv.unreachable[0].0, unreachable_node);
    assert!(matches!(pv.unreachable[0].1, FleetError::Timeout));
    // n3 (unreachable) never reached the consensus computation.
    assert!(!pv.consensus_set.contains(&unreachable_node));

    // The skipped peer is surfaced with its reason preserved.
    assert_eq!(pv.skipped.len(), 1);
    assert_eq!(pv.skipped[0].0, skipped_node);
    assert!(matches!(pv.skipped[0].1, SkipReason::Removed));
    assert!(!pv.consensus_set.contains(&skipped_node));
}
