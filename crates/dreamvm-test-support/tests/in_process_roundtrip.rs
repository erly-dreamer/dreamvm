//! The in-process EPMD daemon answers the real EPMD protocol -- no external
//! OTP `epmd` binary.
//!
//! These tests prove that a node registered against [`EpmdGuard`]'s in-process
//! daemon (via the same `erly_epmd::tokio::EpmdClient` path DREAM nodes use)
//! resolves through both `NAMES_REQ` and `PORT_PLEASE2_REQ` with the fields C
//! `epmd` defines (name, port, and the header's daemon listen port). C `epmd`
//! is the reference contract (`epmd_srv.c:615-635` for unregister-on-close);
//! a live C `epmd` comparator is not part of this file. Dropping the
//! registration handle closes its TCP socket and triggers the daemon's
//! unregister-on-close.

#![cfg(feature = "epmd")]

use dreamvm_test_support::epmd::EpmdGuard;
use erly_epmd::tokio::{PortResponse, RegisterRequest};

#[tokio::test]
async fn names_and_port_please_resolve_a_registered_node() {
    let guard = EpmdGuard::start();
    let client = guard.client();

    // No nodes registered yet: NAMES_RESP is empty, and the daemon echoes its
    // own (in-process, ephemeral) listen port in the header.
    let before = client.names().await.expect("NAMES_REQ before register");
    assert_eq!(
        before.epmd_port,
        u32::from(guard.addr().port()),
        "NAMES_RESP header must echo the in-process daemon's bound port",
    );
    assert!(
        before.entries.is_empty(),
        "no nodes should be registered before we register one, got {:?}",
        before.entries,
    );

    // Register a DREAM-style node listening on a representative dist port.
    let dist_port: u16 = 51_234;
    let request = RegisterRequest::new("inproc_node".to_owned(), dist_port);
    let registration = client
        .register(&request)
        .await
        .expect("ALIVE2_REQ register against in-process daemon");

    // NAMES_REQ now lists exactly the node we registered.
    let names = client.names().await.expect("NAMES_REQ after register");
    assert_eq!(
        names.entries.len(),
        1,
        "exactly one node registered, got {:?}",
        names.entries,
    );
    let entry = &names.entries[0];
    assert_eq!(entry.name, "inproc_node");
    assert_eq!(entry.port, dist_port);

    // PORT_PLEASE2_REQ resolves the node's dist port.
    match client
        .port_please("inproc_node")
        .await
        .expect("PORT_PLEASE2_REQ for a registered node")
    {
        PortResponse::Found(reg) => {
            assert_eq!(reg.name, "inproc_node");
            assert_eq!(reg.port, dist_port);
        }
        PortResponse::NotFound { result } => {
            panic!("registered node should resolve, got NotFound(result={result})")
        }
    }

    // Dropping the registration closes the socket; the daemon unregisters the
    // node (epmd_srv.c:615-635), so a fresh PORT_PLEASE2_REQ now misses.
    drop(registration);
    // The unregister happens on the daemon's connection-closed path; give the
    // accept loop a moment to observe the EOF. Keep the last lookup outcome so
    // the timeout diagnostic distinguishes a still-registered node from a
    // failing lookup.
    let mut last_lookup = None;
    for _ in 0..50 {
        let outcome = client.port_please("inproc_node").await;
        if matches!(outcome, Ok(PortResponse::NotFound { .. })) {
            return;
        }
        last_lookup = Some(outcome);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!(
        "node was not unregistered after its registration socket closed; \
         last lookup: {:?}",
        last_lookup
    );
}

#[tokio::test]
async fn each_guard_binds_an_independent_ephemeral_port() {
    let a = EpmdGuard::start();
    let b = EpmdGuard::start();
    assert_ne!(
        a.addr().port(),
        b.addr().port(),
        "concurrent guards must own distinct ephemeral ports",
    );
}
