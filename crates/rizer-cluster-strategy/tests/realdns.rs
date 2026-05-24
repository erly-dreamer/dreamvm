//! Real-DNS integration test for `rizer-cluster-strategy`.
//!
//! Uses the system resolver: `localhost` for the happy path (stable across
//! hosts) and `test.invalid` (reserved per RFC 2606, never resolvable) for
//! the Resolution error path.

use rizer_cluster_strategy::{DiscoveryError, DiscoveryStrategy, DnsQuery, DnsStrategy};

#[test]
fn dns_strategy_resolves_localhost() {
    let mut s = DnsStrategy::new(
        DnsQuery::AHost {
            hostname: "localhost".into(),
        },
        "app",
        "",
    );
    let update = s.poll().expect("resolve localhost");
    assert!(
        !update.added.is_empty(),
        "localhost should resolve to at least one address; got {update:?}"
    );
    assert!(update.removed.is_empty());

    // Every constructed name should have prefix "app" and a loopback host.
    for node in &update.added {
        assert_eq!(node.name(), "app");
        let host = node.host();
        // ipv4 loopback "127.0.0.1" or ipv6 loopback "::1".
        assert!(
            host.starts_with("127.") || host == "::1",
            "expected loopback host, got {host:?}"
        );
    }

    // A second poll with no change yields an empty diff.
    let second = s.poll().expect("second poll");
    assert!(second.is_empty(), "second poll diff: {second:?}");
}

/// Querying a reserved hostname (`test.invalid`, RFC 2606) must surface
/// `DiscoveryError::Resolution` with an `io::Error` source.
///
/// `.invalid` is reserved by the IANA for testing; no conformant resolver
/// returns addresses for it. The test asserts the error shape rather than
/// relying on `#[should_panic]` so that a conformant-but-unexpected positive
/// resolution would surface as a clear assertion failure rather than a pass.
#[test]
fn dns_strategy_unresolvable_host_returns_resolution_error() {
    let mut s = DnsStrategy::new(
        DnsQuery::AHost {
            hostname: "test.invalid".into(),
        },
        "app",
        "",
    );
    let err = s.poll().expect_err("test.invalid must not resolve");
    let DiscoveryError::Resolution { target, source } = err else {
        panic!("expected Resolution error, got {err:?}");
    };
    assert_eq!(
        target, "test.invalid",
        "target must match the queried hostname"
    );
    // The underlying source is an io::Error from the system resolver.
    assert!(
        source.downcast_ref::<std::io::Error>().is_some(),
        "expected io::Error source, got: {source:?}"
    );
}
