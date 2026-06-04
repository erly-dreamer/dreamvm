//! Real-OTP integration tests for `OtpFixture::start_cluster`.
//!
//! Self-skips via `OtpFixture::start_cluster` returning `None` when
//! `epmd` / `erl` are absent. Run directly:
//!   cargo test -p erly-otp-harness --test start_cluster
//!
//! Test coverage:
//!
//! - Two-node cluster: nodes[0] and nodes[1] each see the other in
//!   `erlang:nodes()`.
//! - Three-node cluster: every node sees both other nodes in
//!   `erlang:nodes()`.

use std::time::{Duration, Instant};

use erly_etf::Term;
use erly_otp_harness::{OtpClusterSpec, OtpFixture};
use erly_rpc::{LocalCaller, Rpc, Status};
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

/// Call `erlang:nodes()` on `fixture` and return the list of visible
/// node name strings. Panics on RPC failure or unexpected reply shape.
fn erlang_nodes(fixture: &OtpFixture) -> Vec<String> {
    let identity = fixture.local_identity("cluster_test_probe");
    let peer = fixture.peer_node_name();
    let mut opts = fixture.connect_options();
    opts.connect_timeout = Duration::from_secs(5);

    let mut conn = erly_erldist_blocking::connect(&identity, &peer, fixture.cookie(), &opts)
        .expect("dist connect for erlang:nodes()");
    let caller = LocalCaller::try_from(&identity).expect("nonzero creation from local_identity");
    let mut rpc = Rpc::new(caller, false);

    // erlang:nodes() with no arguments.
    let (pending_id, msg) = rpc.call(atom("erlang"), atom("nodes"), Term::Nil);
    erly_erldist_blocking::DistConnection::send(&mut conn, msg).expect("send erlang:nodes() RPC");

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let now = Instant::now();
        assert!(now < deadline, "erlang:nodes() RPC timed out");
        let remaining = deadline.saturating_duration_since(now);
        let events = conn
            .poll(remaining.min(Duration::from_millis(200)))
            .expect("poll");
        for ev in &events {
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
