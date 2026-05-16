//! Real-DNS integration test for `rizer-cluster-strategy`.
//!
//! Uses the system resolver against `localhost` -- the loopback resolution
//! is stable across hosts and exercises the resolver code path without
//! needing a controlled DNS server.

use rizer_cluster_strategy::{DiscoveryStrategy, DnsQuery, DnsStrategy};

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
