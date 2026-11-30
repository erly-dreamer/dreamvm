//! Real-OTP integration tests for `OtpFixture::start_cluster`.
//!
//! Skips only when `epmd` / `erl` are absent; a cluster that fails to boot
//! with both present fails the test. Run directly:
//!   cargo test -p dreamvm-test-support --features otp-harness --test start_cluster
//!
//! Test coverage:
//!
//! - Two-node cluster: nodes[0] and nodes[1] each see the other in
//!   `erlang:nodes()`.
//! - Three-node cluster: every node sees both other nodes in
//!   `erlang:nodes()`.

#![cfg(feature = "otp-harness")]

mod support;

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

/// Parse an `erlang:nodes()` reply: a proper list of node-name atoms.
/// Panics on any other shape so a malformed reply never reads as a
/// shorter or empty membership.
fn parse_nodes_list(reply: &Term) -> Vec<String> {
    match reply {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } => {
            assert!(
                matches!(**tail, Term::Nil),
                "erlang:nodes() must be a proper list; got tail {tail:?}"
            );
            elements
                .iter()
                .map(|el| match el {
                    Term::Atom(a) => a.as_str().to_string(),
                    other => panic!("erlang:nodes() element must be an atom; got {other:?}"),
                })
                .collect()
        }
        other => panic!("erlang:nodes() must reply with a list; got {other:?}"),
    }
}

/// Assert `nodes[index]` sees exactly the other members of `nodes`,
/// each once.
fn assert_sees_exactly_the_others(nodes: &[OtpFixture], index: usize) {
    let mut seen = erlang_nodes(&nodes[index]);
    seen.sort();
    let mut expected: Vec<String> = nodes
        .iter()
        .enumerate()
        .filter(|(j, _)| *j != index)
        .map(|(_, n)| n.node_name().to_string())
        .collect();
    expected.sort();
    assert_eq!(
        seen,
        expected,
        "nodes[{index}] ({}) must see exactly the other nodes in erlang:nodes()",
        nodes[index].node_name(),
    );
}

// ---------------------------------------------------------------------------
// Two-node cluster test
// ---------------------------------------------------------------------------

#[test]
fn two_node_cluster_each_sees_the_other() {
    let spec = OtpClusterSpec::new(2);
    let Some(cluster) = support::started_or_skip(OtpFixture::start_cluster(&spec), "start_cluster")
    else {
        return;
    };

    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 2);

    assert_sees_exactly_the_others(nodes, 0);
    assert_sees_exactly_the_others(nodes, 1);
}

// ---------------------------------------------------------------------------
// Three-node cluster test
// ---------------------------------------------------------------------------

#[test]
fn three_node_cluster_full_mesh() {
    let spec = OtpClusterSpec::new(3);
    let Some(cluster) = support::started_or_skip(OtpFixture::start_cluster(&spec), "start_cluster")
    else {
        return;
    };

    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 3);

    // Each node must see exactly the other two.
    for i in 0..3 {
        assert_sees_exactly_the_others(nodes, i);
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

    let Some(cluster) = support::started_or_skip(OtpFixture::start_cluster(&spec), "start_cluster")
    else {
        return;
    };

    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 3);

    // Names from each spec land on the booted nodes.
    assert_eq!(nodes[0].node_name(), "hetero_alpha@127.0.0.1");
    assert_eq!(nodes[1].node_name(), "hetero_beta@127.0.0.1");
    assert_eq!(nodes[2].node_name(), "hetero_gamma@127.0.0.1");

    // Full mesh: each node sees exactly the other two via erlang:nodes().
    for i in 0..3 {
        assert_sees_exactly_the_others(nodes, i);
    }
}

/// Boundary: a 1-node cluster is degenerate but valid -- spin up one
/// node, no mesh to verify (erlang:nodes() returns empty), drop cleanly.
#[test]
fn from_specs_one_node_cluster() {
    let spec = OtpClusterSpec::from_specs(vec![OtpNodeSpec::new("solo")]);
    assert_eq!(spec.size(), 1);

    let Some(cluster) = support::started_or_skip(OtpFixture::start_cluster(&spec), "start_cluster")
    else {
        return;
    };

    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].node_name(), "solo@127.0.0.1");

    // A single-node cluster has no peers; erlang:nodes() returns [].
    assert_sees_exactly_the_others(nodes, 0);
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

    let Some(cluster) = support::started_or_skip(OtpFixture::start_cluster(&spec), "start_cluster")
    else {
        return;
    };

    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 7);

    // Sanity: node[0] sees exactly the other six in erlang:nodes(). The
    // cluster's own mesh-verification phase already polled this on every
    // node; this is an end-to-end check after the fixture returns.
    assert_sees_exactly_the_others(nodes, 0);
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

    let Some(cluster) = support::started_or_skip(OtpFixture::start_cluster(&spec), "start_cluster")
    else {
        return;
    };
    let nodes = cluster.nodes();
    assert_eq!(nodes.len(), 2);

    let path = charlist_to_string(&code_which(&nodes[0], "erly_companion"));
    assert!(
        path.ends_with("/erly_companion.beam"),
        "nodes[0] asked for the companion library; code:which/1 must \
         answer with the staged .beam path; got: {path}"
    );
    match &code_which(&nodes[1], "erly_companion") {
        Term::Atom(a) if a.as_str() == "non_existing" => {}
        other => panic!(
            "nodes[1] did not ask for the companion library; \
             code:which/1 must answer `non_existing`, got: {other:?}"
        ),
    }
}

/// Decode a proper list of code points (an Erlang string) into a `String`.
fn charlist_to_string(term: &Term) -> String {
    let Term::List { elements, tail } = term else {
        panic!("expected a charlist, got {term:?}");
    };
    assert!(
        matches!(**tail, Term::Nil),
        "charlist must be a proper list; got tail {tail:?}"
    );
    elements
        .iter()
        .map(|el| match el {
            Term::SmallInteger(b) => char::from(*b),
            Term::Integer(c) => u32::try_from(*c)
                .ok()
                .and_then(char::from_u32)
                .unwrap_or_else(|| panic!("invalid code point {c}")),
            other => panic!("charlist element must be an integer; got {other:?}"),
        })
        .collect()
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
