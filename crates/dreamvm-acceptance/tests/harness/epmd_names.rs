//! Query the private EPMD's registered-node set over the EPMD wire protocol.
//!
//! `NAMES_REQ` returns one entry per registered node. This is the cluster-
//! formation oracle: after the three daemons boot, all three short names must
//! appear, each with its dist port. After a `kill -9`, the dead node's
//! registration drops (the daemon's abrupt death closes its EPMD connection;
//! EPMD reaps the registration), so it disappears from the response.
//!
//! The harness uses erly's blocking EPMD client rather than hand-rolling the
//! request or spawning an `epmd` executable for every poll.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

/// `port` is the harness's private EPMD port. The daemons register with a
/// private EPMD on an ephemeral port, so the client must target that port
/// rather than the well-known 4369.
fn registered_short_names(port: u16) -> BTreeSet<String> {
    let opts = erly_epmd::blocking::ConnectOptions {
        port,
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_millis(500),
        read_timeout: Duration::from_millis(500),
        write_timeout: Duration::from_millis(500),
        ..Default::default()
    };
    erly_epmd::blocking::names("127.0.0.1", &opts)
        .map(|response| {
            response
                .entries
                .into_iter()
                .map(|entry| entry.name)
                .collect()
        })
        .unwrap_or_default()
}

/// The short name of a `name@host` node (the part before `@`).
pub fn short_name(node: &str) -> &str {
    node.split('@').next().unwrap_or(node)
}

/// Poll until every short name in `expected` is registered, or the deadline
/// elapses. Returns the final observed set (the caller asserts on it for a
/// useful diff on failure).
pub fn wait_all_registered(expected: &[&str], port: u16, timeout: Duration) -> BTreeSet<String> {
    let want: BTreeSet<String> = expected.iter().map(|n| short_name(n).to_string()).collect();
    let deadline = Instant::now() + timeout;
    loop {
        let have = registered_short_names(port);
        if want.is_subset(&have) {
            return have;
        }
        if Instant::now() >= deadline {
            return have;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Poll until `gone` is no longer registered, or the deadline elapses. Returns
/// the final observed set.
pub fn wait_unregistered(gone: &str, port: u16, timeout: Duration) -> BTreeSet<String> {
    let target = short_name(gone).to_string();
    let deadline = Instant::now() + timeout;
    loop {
        let have = registered_short_names(port);
        if !have.contains(&target) {
            return have;
        }
        if Instant::now() >= deadline {
            return have;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}
