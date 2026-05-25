//! Real-OTP integration tests for `rizer-net-kernel-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-net-kernel-blocking --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done:
//! - `nodename()` matches the fixture peer node name.
//! - `get_state()` reports `started` as `Static` (nodes started with `-sname`
//!   use the static supervisor path; `net_sup` is the supervisor value --
//!   `net_kernel.erl` lines 1323-1325).
//! - `get_net_ticktime()` returns `Seconds(n)` with `n > 0` (the default
//!   OTP net tick time is 60 seconds, but we accept any positive value to
//!   tolerate custom configurations).

use std::time::Duration;

use rizer_net_kernel_blocking::{
    AllowedNodes, NetKernelClient, NetKernelClientError, NetTicktime, NodeName, StartedKind,
};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};

fn connect_to_fixture(fixture: &OtpFixture) -> NetKernelClient {
    fixture
        .connect_live_with_retry(
            "nkclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| NetKernelClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.nodename() {
                Ok(NodeName::Named(_)) => SentinelStep::Ready,
                // Ignored means net_kernel gen_server is momentarily unavailable;
                // treat as transient during startup.
                Ok(NodeName::Ignored) => SentinelStep::Transient,
                Err(NetKernelClientError::UnexpectedReply { .. })
                | Err(NetKernelClientError::NodeDown { .. })
                | Err(NetKernelClientError::RpcTimeout { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("nodename sentinel: {e:?}")),
            },
        )
        .expect("warmed NetKernelClient within 10s")
}

/// End-to-end test: `nodename` / `get_state` / `get_net_ticktime` against a
/// real OTP node.
///
/// Uses an ephemeral `erl` node from `rizer-otp-harness::OtpFixture`. The
/// fixture node is started with `-sname`, so distribution is `static` and
/// `shortnames`.
#[test]
fn net_kernel_live_against_real_otp() {
    let spec = OtpNodeSpec::new("nktest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    // `connect_to_fixture` retries through the fresh-connection NodeDown
    // race and round-trips one `nodename()` sentinel before returning.
    let mut live = connect_to_fixture(&fixture);

    let peer_name = fixture.peer_node_name();
    let name = live.nodename().expect("nodename()");

    let name_atom = match name {
        NodeName::Named(a) => a,
        NodeName::Ignored => panic!(
            "nodename() returned Ignored for a running fixture node; \
             the net_kernel gen_server should be available"
        ),
    };
    eprintln!("nodename: {}", name_atom.as_str());
    assert_eq!(
        name_atom.as_str(),
        peer_name.as_str(),
        "nodename should match the fixture peer node name"
    );

    // -- get_state() -> started = Static --
    // The fixture node is started with `-sname`, so it uses the `net_sup`
    // supervisor path, which maps to `StartedKind::Static`.
    let state = live.get_state().expect("get_state");
    eprintln!("get_state: {state:?}");
    assert_ne!(
        state.started,
        StartedKind::No,
        "get_state.started should not be No for a distributed node"
    );
    // Fixture nodes are always started with -sname, so we expect Static.
    assert_eq!(
        state.started,
        StartedKind::Static,
        "get_state.started should be Static for a -sname node; got {:?}",
        state.started
    );
    assert!(
        state.name.is_some(),
        "get_state.name should be present when started is Static"
    );

    // -- get_net_ticktime() -> Seconds(n) with n > 0 --
    let ticktime = live.get_net_ticktime().expect("get_net_ticktime");
    eprintln!("get_net_ticktime: {ticktime:?}");
    match ticktime {
        NetTicktime::Seconds(n) => {
            assert!(
                n > 0,
                "net tick time should be a positive number of seconds; got {n}"
            );
            eprintln!("net tick time: {n}s");
        }
        other => panic!(
            "expected Seconds(_) from get_net_ticktime; got {other:?}. \
             The fixture node has distribution running so `ignored` is not expected."
        ),
    }

    // -- allowed() -> Open or Restricted (distribution is running) --
    // A freshly started fixture node has no allow/1 restriction set, so it
    // should return Open. We accept Restricted as well in case the fixture
    // environment has a default restriction.
    let allowed = live.allowed().expect("allowed()");
    eprintln!("allowed: {allowed:?}");
    assert!(
        !matches!(allowed, AllowedNodes::Ignored),
        "allowed() returned Ignored for a running fixture node; \
         the net_kernel gen_server should be available"
    );

    live.close();
}
