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

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

/// One successful `NAMES_REQ` listing: each registered short name with its
/// distribution port.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Registry(BTreeMap<String, u16>);

impl Registry {
    /// Whether `short_name` is registered.
    pub fn contains(&self, short_name: &str) -> bool {
        self.0.contains_key(short_name)
    }

    /// The registered distribution port of `short_name`.
    pub fn port(&self, short_name: &str) -> Option<u16> {
        self.0.get(short_name).copied()
    }
}

/// `port` is the harness's private EPMD port. The daemons register with a
/// private EPMD on an ephemeral port, so the client must target that port
/// rather than the well-known 4369. `Err` means no listing was obtained, which
/// is not the same as an empty registry.
fn registered(port: u16) -> Result<Registry, String> {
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
            Registry(
                response
                    .entries
                    .into_iter()
                    .map(|entry| (entry.name, entry.port))
                    .collect(),
            )
        })
        .map_err(|e| format!("EPMD names request on port {port} failed: {e}"))
}

/// The short name of a `name@host` node (the part before `@`).
pub fn short_name(node: &str) -> &str {
    node.split('@').next().unwrap_or(node)
}

/// Poll until every short name in `expected` is registered, or the deadline
/// elapses. Returns the last successful listing (empty when none was obtained;
/// the caller asserts on it for a useful diff on failure).
pub fn wait_all_registered(expected: &[&str], port: u16, timeout: Duration) -> Registry {
    let want: Vec<&str> = expected.iter().map(|n| short_name(n)).collect();
    let deadline = Instant::now() + timeout;
    let mut last = Registry::default();
    loop {
        if let Ok(have) = registered(port) {
            if want.iter().all(|n| have.contains(n)) {
                return have;
            }
            last = have;
        }
        if Instant::now() >= deadline {
            return last;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Poll until a successful listing no longer holds `gone`, or the deadline
/// elapses. Returns the last successful listing.
///
/// # Panics
///
/// Panics when the deadline passes without any successful listing: an
/// unobtainable registry says nothing about whether `gone` retired.
pub fn wait_unregistered(gone: &str, port: u16, timeout: Duration) -> Registry {
    let target = short_name(gone);
    let deadline = Instant::now() + timeout;
    let mut last_listing: Option<Registry> = None;
    let mut last_error = String::new();
    loop {
        match registered(port) {
            Ok(have) if !have.contains(target) => return have,
            Ok(have) => last_listing = Some(have),
            Err(e) => last_error = e,
        }
        if Instant::now() >= deadline {
            return last_listing
                .unwrap_or_else(|| panic!("EPMD registry was never listed: {last_error}"));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}
