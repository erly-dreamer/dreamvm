#![cfg(feature = "otp-harness")]

//! Real-OTP integration tests for `OtpFixture::start_cluster`.
//!
//! Self-skips via `OtpFixture::start_cluster` returning `None` when
//! `epmd` / `erl` are absent. Run directly:
//!   cargo test -p dreamvm-test-support --features otp-harness --test start_cluster
//!
//! Test coverage:
//!
//! - Two-node cluster: nodes[0] and nodes[1] each see the other in
//!   `erlang:nodes()`.
//! - Three-node cluster: every node sees both other nodes in
//!   `erlang:nodes()`.

use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{OtpClusterSpec, OtpFixture, OtpNodeSpec};
use erly_dist::rpc::{LocalCaller, Rpc, Status};
use erly_etf::Term;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Call `erlang:nodes()` on `fixture` and return the list of visible
/// node name strings. Panics on RPC failure or unexpected reply shape.
fn erlang_nodes(fixture: &OtpFixture) -> Vec<String> {
    let identity = fixture.local_identity("cluster_test_probe");
    let peer = fixture.peer_node_name();
    let mut opts = fixture.connect_options();
    opts.connect_timeout = Duration::from_secs(5);

    let mut conn = erly_dist::blocking::connect(&identity, &peer, fixture.cookie(), &opts)
        .expect("dist connect for erlang:nodes()");
    let caller = LocalCaller::try_from(&identity).expect("nonzero creation from local_identity");
    let mut rpc = Rpc::new(caller, false);

    // erlang:nodes() with no arguments.
    let (pending_id, msg) = rpc.call(Atom::known("erlang"), Atom::known("nodes"), Term::Nil);
    erly_dist::blocking::DistConnection::send(&mut conn, msg).expect("send erlang:nodes() RPC");

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let now = Instant::now();
        assert!(now < deadline, "erlang:nodes() RPC timed out");
        let remaining = deadline.saturating_duration_since(now);
        let events = conn
            .poll(remaining.min(Duration::from_millis(200)))
            .expect("poll");
        for ev in events {
            rpc.on_event(ev);
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return parse_nodes_list(&reply),
            Status::Pending => continue,
            Status::Unknown => panic!("connection dropped before erlang:nodes() reply"),
        }
    }
}

/// Parse an `erlang:nodes()` reply (a list of atoms, each the full
/// node name as a string like `cluster_n0@127.0.0.1`) into a
/// `Vec<String>`.
fn parse_nodes_list(reply: &Term) -> Vec<String> {
    let mut result = Vec::new();
    let mut cur = reply;
    loop {
        match cur {
            Term::List { elements, tail } => {
                for el in elements {
                    if let Term::Atom(a) = el {
                        result.push(a.as_str().to_string());
                    }
                }
                cur = tail;
            }
            Term::Nil => break,
            _ => break,
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Two-node cluster test
// ---------------------------------------------------------------------------

#[test]
fn two_node_cluster_each_sees_the_other() {
    let spec = OtpClusterSpec::new(2);
    let cluster = match OtpFixture::start_cluster(&spec) {
        Some(c) => c,
        None => return, // toolchain unavailable; skip gracefully.
    };

    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 2);

    // nodes[0] must see nodes[1].
    let n0_sees = erlang_nodes(&nodes[0]);
    let n1_name = nodes[1].node_name().to_string();
    assert!(
        n0_sees.contains(&n1_name),
        "nodes[0] ({}) should see nodes[1] ({}) in erlang:nodes(); got: {:?}",
        nodes[0].node_name(),
        n1_name,
        n0_sees,
    );

    // nodes[1] must see nodes[0].
    let n1_sees = erlang_nodes(&nodes[1]);
    let n0_name = nodes[0].node_name().to_string();
    assert!(
        n1_sees.contains(&n0_name),
        "nodes[1] ({}) should see nodes[0] ({}) in erlang:nodes(); got: {:?}",
        nodes[1].node_name(),
        n0_name,
        n1_sees,
    );
}

// ---------------------------------------------------------------------------
// Three-node cluster test
// ---------------------------------------------------------------------------

#[test]
fn three_node_cluster_full_mesh() {
    let spec = OtpClusterSpec::new(3);
    let cluster = match OtpFixture::start_cluster(&spec) {
        Some(c) => c,
        None => return, // toolchain unavailable; skip gracefully.
    };

    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 3);

    // Each node must see the other two.
    for i in 0..3 {
        let seen = erlang_nodes(&nodes[i]);
        for j in 0..3 {
            if i == j {
                continue;
            }
            let expected = nodes[j].node_name().to_string();
            assert!(
                seen.contains(&expected),
                "nodes[{i}] ({}) should see nodes[{j}] ({}) in erlang:nodes(); got: {:?}",
                nodes[i].node_name(),
                expected,
                seen,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// from_specs (v2): heterogeneous per-node specs
// ---------------------------------------------------------------------------

/// `from_specs` with three explicit `OtpNodeSpec`s -- bespoke node names,
/// shared cookie (so they can mesh), default eval. Asserts the cluster
/// boots and the supplied per-node names land on the booted nodes.
#[test]
fn from_specs_heterogeneous_three_node_cluster() {
    let s0 = OtpNodeSpec::new("hetero_alpha");
    let s1 = OtpNodeSpec::new("hetero_beta");
    let s2 = OtpNodeSpec::new("hetero_gamma");
    let spec = OtpClusterSpec::from_specs(vec![s0, s1, s2]);
    assert_eq!(spec.size(), 3);

    let cluster = match OtpFixture::start_cluster(&spec) {
        Some(c) => c,
        None => return,
    };

    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 3);

    // Names from each spec land on the booted nodes.
    assert_eq!(nodes[0].node_name(), "hetero_alpha@127.0.0.1");
    assert_eq!(nodes[1].node_name(), "hetero_beta@127.0.0.1");
    assert_eq!(nodes[2].node_name(), "hetero_gamma@127.0.0.1");

    // Full mesh: each node sees the other two via erlang:nodes().
    for i in 0..3 {
        let seen = erlang_nodes(&nodes[i]);
        for j in 0..3 {
            if i == j {
                continue;
            }
            let expected = nodes[j].node_name().to_string();
            assert!(
                seen.contains(&expected),
                "nodes[{i}] ({}) should see nodes[{j}] ({}); got: {:?}",
                nodes[i].node_name(),
                expected,
                seen,
            );
        }
    }
}

/// Boundary: a 1-node cluster is degenerate but valid -- spin up one
/// node, no mesh to verify (erlang:nodes() returns empty), drop cleanly.
#[test]
fn from_specs_one_node_cluster() {
    let spec = OtpClusterSpec::from_specs(vec![OtpNodeSpec::new("solo")]);
    assert_eq!(spec.size(), 1);

    let cluster = match OtpFixture::start_cluster(&spec) {
        Some(c) => c,
        None => return,
    };

    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].node_name(), "solo@127.0.0.1");

    // A single-node cluster has no peers; erlang:nodes() returns [].
    let seen = erlang_nodes(&nodes[0]);
    assert!(
        seen.is_empty(),
        "single-node cluster: erlang:nodes() must be empty; got: {seen:?}"
    );
}

/// Boundary: a cluster size above the pre-v2 cap (5) -- exercises the
/// MAX_CLUSTER_SIZE=10 lift. The full mesh has 7*6=42 connect calls
/// (hub-and-spoke + cross-connect), so verify the framework holds up
/// then check mesh visibility on a sample of nodes.
#[test]
fn from_specs_seven_node_cluster_above_v1_cap() {
    let specs: Vec<OtpNodeSpec> = (0..7)
        .map(|i| OtpNodeSpec::new(format!("seven_n{i}")))
        .collect();
    let spec = OtpClusterSpec::from_specs(specs);
    assert_eq!(spec.size(), 7);

    let cluster = match OtpFixture::start_cluster(&spec) {
        Some(c) => c,
        None => return,
    };

    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 7);

    // Sanity: node[0] sees the other six in erlang:nodes(). The cluster's
    // own mesh-verification phase already polled this on every node; this
    // assertion is an end-to-end sanity check after the fixture returns.
    let seen = erlang_nodes(&nodes[0]);
    for (j, node) in nodes.iter().enumerate().skip(1) {
        let expected = node.node_name().to_string();
        assert!(
            seen.contains(&expected),
            "node[0] should see node[{j}] ({expected}); got: {seen:?}"
        );
    }
}

/// `from_specs` promises each node boots from its own spec verbatim.
/// Prove it on a field whose effect is observable from the outside:
/// `with_companion_library` stages `erly_companion.beam` into a
/// per-node tempdir and threads it as `-pa`, so `code:which/1` answers
/// with a charlist path on the node that asked for it and the atom
/// `non_existing` on the node that did not.
///
/// The cluster path used to build its `erl` command inline, dropping
/// every per-node field except `cookie`, `eval`, and `net_ticktime` --
/// under which this test sees `non_existing` on both nodes.
#[test]
fn from_specs_honours_per_node_companion_library() {
    let spec = OtpClusterSpec::from_specs(vec![
        OtpNodeSpec::new("percomp_with").with_companion_library(),
        OtpNodeSpec::new("percomp_without"),
    ]);

    let cluster = match OtpFixture::start_cluster(&spec) {
        Some(c) => c,
        None => return,
    };
    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 2);

    assert!(
        matches!(code_which(&nodes[0], "erly_companion"), Term::List { .. }),
        "nodes[0] asked for the companion library; code:which/1 must \
         answer with the staged .beam path"
    );
    match &code_which(&nodes[1], "erly_companion") {
        Term::Atom(a) if a.as_str() == "non_existing" => {}
        other => panic!(
            "nodes[1] did not ask for the companion library; \
             code:which/1 must answer `non_existing`, got: {other:?}"
        ),
    }
}

/// Call `code:which(Module)` on `fixture` and return the raw reply.
fn code_which(fixture: &OtpFixture, module: &str) -> Term {
    let identity = fixture.local_identity("cluster_which_probe");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();

    let mut conn = erly_dist::blocking::connect(&identity, &peer, fixture.cookie(), &opts)
        .expect("dist connect for code:which/1");
    let caller = LocalCaller::try_from(&identity).expect("nonzero creation from local_identity");
    let mut rpc = Rpc::new(caller, false);

    let (pending_id, msg) = rpc.call(
        Atom::known("code"),
        Atom::known("which"),
        Term::List {
            elements: vec![Term::Atom(
                Atom::from_utf8(module.as_bytes()).expect("module name is a valid atom"),
            )],
            tail: Box::new(Term::Nil),
        },
    );
    erly_dist::blocking::DistConnection::send(&mut conn, msg).expect("send code:which/1 RPC");

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let now = Instant::now();
        assert!(now < deadline, "code:which/1 RPC timed out");
        let remaining = deadline.saturating_duration_since(now);
        let events = conn
            .poll(remaining.min(Duration::from_millis(200)))
            .expect("poll");
        for ev in events {
            rpc.on_event(ev);
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return reply,
            Status::Pending => continue,
            Status::Unknown => panic!("connection dropped before code:which/1 reply"),
        }
    }
}
