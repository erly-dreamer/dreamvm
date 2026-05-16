//! Real-OTP integration tests for `rizer-net-kernel-live`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-net-kernel-live --test realotp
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

use rizer_net_kernel_live::{NetKernelLive, NetKernelLiveError, NetTicktime, StartedKind};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, PollStep, poll_until};

fn connect_to_fixture(fixture: &OtpFixture) -> NetKernelLive {
    let local = fixture.local_identity("nkclient");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    NetKernelLive::connect(&local, &peer, fixture.cookie(), &opts).expect("NetKernelLive::connect")
}

/// End-to-end test: `nodename` / `get_state` / `get_net_ticktime` against a
/// real OTP node.
///
/// Uses an ephemeral `erl` node from `rizer-otp-harness::OtpFixture`. The
/// fixture node is started with `-sname`, so distribution is `static` and
/// `shortnames`.
#[test]
#[ignore = "intermittent fresh-connection NodeDown race under \
            workspace-parallel test load. poll_until cannot reconnect a \
            dead live, so a sustained NodeDown burst eats the full budget. \
            Removing the gate needs OtpFixture to expose a \
            'fresh-connection that retries through NodeDown' helper so the \
            test gets a usable live by the time the body runs."]
fn net_kernel_live_against_real_otp() {
    let spec = OtpNodeSpec::new("nktest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // -- nodename() -> atom matching the fixture peer node name --
    // Poll to handle the transient boot races where the dist channel is up
    // but the net_kernel gen_server is not yet accepting calls.
    // Three known transients map to NotYet: UnexpectedReply (gen_server
    // not registered yet), NodeDown (fresh-connection race -- the peer
    // closes the connection before the first reply lands), and RpcTimeout
    // (a still-booting peer that doesn't reply within the per-call budget
    // under workspace-parallel test load).
    let peer_name = fixture.peer_node_name();
    // 15s budget: poll_until cannot reconnect from a dead live, so a
    // sustained NodeDown burst (rare but observed under workspace-parallel
    // load) eats the full budget. Generous timeout is the cheapest fix
    // until OtpFixture exposes a "fresh-connection that retries through
    // NodeDown" helper.
    let name = poll_until(
        || match live.nodename() {
            Ok(n) => PollStep::Found(n),
            Err(NetKernelLiveError::UnexpectedReply { .. })
            | Err(NetKernelLiveError::NodeDown { .. })
            | Err(NetKernelLiveError::RpcTimeout { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("nodename error: {e:?}")),
        },
        Duration::from_secs(15),
    )
    .unwrap_or_else(|msg| panic!("nodename: {msg}"));

    eprintln!("nodename: {}", name.as_str());
    assert_eq!(
        name.as_str(),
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

    live.close();
}
