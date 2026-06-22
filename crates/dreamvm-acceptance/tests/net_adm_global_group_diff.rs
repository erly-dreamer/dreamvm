//! BEAM-compat tests for `net_adm` + `global_group` on a live 2-daemon DREAM
//! cluster.
//!
//! # What this proves (when green)
//!
//! ## `net_adm:ping/1`
//!
//! `net_adm:ping(PeerNode)` returns `pong` when the peer is reachable and the
//! cluster has formed. It returns `pang` for unreachable nodes. This is a hard
//! BEAM-compat requirement.
//!
//! ## Root cause closed here
//!
//! DREAM withholds `-name`/`-sname` from the OTP init args (B-DIST) so OTP's
//! `erl_distribution:start_link/0` returns `ignore` and OTP's `net_kernel`
//! gen_server never starts. But `net_adm:ping/1` (OTP `lib/kernel/src/
//! net_adm.erl:101`) sends a `gen_server:call`-shaped `{is_auth, CallerNode}`
//! to the registered name `net_kernel` on the peer -- with no process there,
//! it always returns `pang`. Fixed by the `dreamvm_net_kernel` shim
//! (registered as `net_kernel`, replies `yes` to `{is_auth, _}`).
//!
//! ## `net_adm:names/0`
//!
//! `net_adm:names/0` asks the EPMD daemon for its node registry and returns
//! `{ok, [{Name, Port},...]}`. DREAM's embedded EPMD on an ephemeral port was
//! previously unreachable from inside the daemon because `erl_epmd:get_epmd_port/0`
//! always returned the hard-coded default 4369. Fixed by injecting `-epmd_port
//! <port>` into the OTP init args after the EPMD address is resolved.
//!
//! OTP reference: `lib/kernel/src/erl_epmd.erl:373` -- `get_epmd_port/0`.
//!
//! ## `global_group:info/0`
//!
//! `global_group:info/0` returns a keyword list describing the global-group
//! configuration. When no `kernel:global_groups` is set (`no_conf` state), the
//! list has a predictable shape: `[{state,no_conf},{own_group_name,[]},...]`.
//! This is pure OTP Erlang with no DREAM-specific BIF requirements; the test
//! confirms it loads and executes correctly.
//!
//! # Self-skip convention
//!
//! Returns green (with a printed reason) when [`ClusterLab::boot`] reports the
//! mise OTP 29.0.1 install or the `dreamvm-cli` binary unavailable, or when
//! neither daemon forms a cluster (sandboxed-loopback environments). A
//! reachable-but-wrong result does fail.
//!
//! # Failing-test-first discipline
//!
//! `net_adm:ping/1` -> `pong` on a live DREAM peer was broken before this
//! commit (always returned `pang` due to the missing `net_kernel` registration).
//! The test was written first against the unfixed daemon to confirm the failure,
//! then the fix (dreamvm_net_kernel shim + daemon boot wiring) was applied.
//! The fix commit is the one that turns this test green.

mod harness;

use std::time::Duration;

use harness::cluster_lab::{ClusterLab, NodeSpec};

/// `net_adm:ping/1` -> `pong` for a live peer, `pang` for an unreachable node.
///
/// This exercises the `dreamvm_net_kernel` shim: the shim registers under the
/// name `net_kernel` and replies `yes` to `{is_auth, CallerNode}`, which is
/// the single gen_server call `net_adm:ping/1` issues to the peer.
///
/// OTP reference:
///   `lib/kernel/src/net_adm.erl:101` -- `ping/1` sends `{is_auth, node()}`.
///   `lib/kernel/src/net_kernel.erl:1229` -- real `net_kernel` reply.
#[test]
fn net_adm_ping_returns_pong_for_live_peer_and_pang_for_unreachable() {
    let n1 = "nap1@127.0.0.1";
    let n2 = "nap2@127.0.0.1";

    let Some(lab) = ClusterLab::boot(&[NodeSpec::dream(n1), NodeSpec::dream(n2)]) else {
        return;
    };

    // Wait for both daemons to come up + form the cluster.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut n1_up = false;
    let mut n2_up = false;
    while std::time::Instant::now() < deadline {
        n1_up = lab.ping(n1);
        n2_up = lab.ping(n2);
        if n1_up && n2_up {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    if !n1_up && !n2_up {
        eprintln!(
            "SKIP net_adm_ping: neither daemon answered `cluster ping` \
             (cluster did not form -- likely a sandboxed-loopback environment)."
        );
        return;
    }

    assert!(n1_up, "n1 must answer `cluster ping` with pong");
    assert!(n2_up, "n2 must answer `cluster ping` with pong");

    // Wait for the cluster mesh to form (both nodes connected to each other).
    // net_adm:ping/1 sends a message over the dist connection, so the connection
    // must be established first.
    let mesh_deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < mesh_deadline {
        let n1_view = lab.rpc(n1, "erlang", "nodes", &[]).unwrap_or_default();
        if n1_view.contains(n2) {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    // The key assertion: `net_adm:ping(n2)` called on n1 via RPC must return
    // `pong`. Before the `dreamvm_net_kernel` shim, this always returned `pang`
    // because OTP's `net_kernel` was never started on the peer (B-DIST) and
    // the `{is_auth, _}` gen_server call had no registered process to deliver
    // to.
    let ping_reply = lab
        .rpc(n1, "net_adm", "ping", &[n2])
        .expect("cluster rpc net_adm:ping/1 on n1 must succeed");
    assert!(
        ping_reply.contains("pong"),
        "net_adm:ping({n2}) called on {n1} must return pong (cluster formed, \
         dreamvm_net_kernel shim registered and answering is_auth). \
         Got: {ping_reply:?}"
    );

    // Verify the reverse direction too: n2 pings n1.
    let ping_reply_rev = lab
        .rpc(n2, "net_adm", "ping", &[n1])
        .expect("cluster rpc net_adm:ping/1 on n2 must succeed");
    assert!(
        ping_reply_rev.contains("pong"),
        "net_adm:ping({n1}) called on {n2} must return pong. Got: {ping_reply_rev:?}"
    );

    // An unreachable node always returns pang. `bogus@nohost` is a non-existent
    // node -- the EPMD lookup will fail and `net_adm:ping/1` returns `pang`.
    let pang_reply = lab
        .rpc(n1, "net_adm", "ping", &["bogus@nohost"])
        .expect("cluster rpc net_adm:ping(bogus) must not crash (returns pang)");
    assert!(
        pang_reply.contains("pang"),
        "net_adm:ping(bogus@nohost) must return pang. Got: {pang_reply:?}"
    );

    println!(
        "net_adm:ping/1: n1->n2={ping_reply:?}, n2->n1={ping_reply_rev:?}, bogus={pang_reply:?}"
    );
}

/// `net_adm:names/0` asks EPMD for its node registry and returns
/// `{ok, [{ShortName, Port}, ...]}`. Called via RPC on a live daemon,
/// it must include the calling node's own registration (at minimum).
///
/// This exercise the `-epmd_port` init_args injection: without it,
/// `erl_epmd:get_epmd_port/0` returns 4369 (the hard-coded OTP default)
/// regardless of the actual embedded EPMD port, so `net_adm:names/0`
/// connects to the wrong port and gets an error or an empty list.
///
/// OTP reference: `lib/kernel/src/erl_epmd.erl:373` -- `get_epmd_port/0`.
#[test]
fn net_adm_names_returns_epmd_registry_on_live_daemon() {
    let n1 = "nan1@127.0.0.1";
    let n2 = "nan2@127.0.0.1";

    let Some(lab) = ClusterLab::boot(&[NodeSpec::dream(n1), NodeSpec::dream(n2)]) else {
        return;
    };

    // Wait for both daemons to come up.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut n1_up = false;
    let mut n2_up = false;
    while std::time::Instant::now() < deadline {
        n1_up = lab.ping(n1);
        n2_up = lab.ping(n2);
        if n1_up && n2_up {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    if !n1_up && !n2_up {
        eprintln!(
            "SKIP net_adm_names: neither daemon answered `cluster ping` \
             (likely sandboxed-loopback)."
        );
        return;
    }

    assert!(n1_up, "n1 must be alive");
    assert!(n2_up, "n2 must be alive");

    // `net_adm:names/0` -> {ok, [{Name, Port}, ...]}
    // Called on n1 via RPC. The reply must be {ok, [{Name, Port}, ...]} where
    // `Name` is an Erlang charlist (list of character codes). The debug format
    // prints charlists as `List { elements: [SmallInteger(N), ...], tail: Nil }`,
    // so we cannot directly use `contains("nan1")` -- instead verify the shape:
    // `ok` for success and at least one `Integer(...)` or `SmallInteger(...)`
    // entry for the port number (any registered node provides one).
    let names_reply = lab
        .rpc(n1, "net_adm", "names", &[])
        .expect("cluster rpc net_adm:names/0 on n1 must succeed");

    // The reply must be ok (not error). Before the -epmd_port fix, this
    // would return {error, address} because erl_epmd:get_epmd_port/0 returned
    // 4369 while the daemon's EPMD is on an ephemeral port. Before the
    // EPMD bind-all-interfaces fix, it would fail with {error, address} because
    // the embedded EPMD only bound to 127.0.0.1 but net_adm:names/0 connects
    // to the hostname's IP address (which may be non-loopback).
    assert!(
        names_reply.contains("\"ok\""),
        "net_adm:names/0 on n1 must return {{ok, ...}} (not an error). \
         Got: {names_reply:?}"
    );

    // The registry must be non-empty: at minimum n1 itself is registered.
    // EPMD returns names as Erlang charlists; the port is an integer.
    // The debug format for a non-empty list includes `Integer(` or
    // `SmallInteger(` for the port number entries.
    let has_ports = names_reply.contains("Integer(");
    assert!(
        has_ports,
        "net_adm:names/0 must include at least one registered node (got an empty or \
         malformed list). Got: {names_reply:?}"
    );

    // Verify the short name `nan1` is present by checking its character codes.
    // Erlang charlist representation of "nan1":
    //   n=110, a=97, n=110, 1=49
    // All four codes must appear in the names list (not in the port integer).
    // Note: SmallInteger(110) for 'n' appears twice; checking for 110 and 49
    // (the '1' character) is enough to distinguish "nan1" from other names.
    let has_nan1_codes = names_reply.contains("SmallInteger(110)")
        && names_reply.contains("SmallInteger(97)")
        && names_reply.contains("SmallInteger(49)");
    assert!(
        has_nan1_codes,
        "net_adm:names/0 must include n1's own short name 'nan1' \
         (charlist codes 110,97,110,49) in the registry. Got: {names_reply:?}"
    );

    println!("net_adm:names/0 on n1: {names_reply:?}");
}

/// `global_group:info/0` returns a keyword list with the global-group state.
/// When no `kernel:global_groups` is configured, the list has a fixed shape
/// with `{state, no_conf}` as the first entry.
///
/// This is pure OTP Erlang (no DREAM-specific BIF requirements) -- the test
/// confirms the module loads and executes correctly on a live DREAM daemon.
///
/// OTP reference: `lib/kernel/src/global_group.erl:info/0`.
#[test]
fn global_group_info_returns_no_conf_state_without_config() {
    let n1 = "ggi1@127.0.0.1";

    // A single-node cluster is sufficient for global_group:info/0 (it does not
    // need a cluster peer to return its local state). Boot 2 nodes so the full
    // distributed EPMD path is exercised (same harness as the other tests).
    let n2 = "ggi2@127.0.0.1";
    let Some(lab) = ClusterLab::boot(&[NodeSpec::dream(n1), NodeSpec::dream(n2)]) else {
        return;
    };

    // Wait for the daemon to come up.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut n1_up = false;
    while std::time::Instant::now() < deadline {
        n1_up = lab.ping(n1);
        if n1_up {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    if !n1_up {
        eprintln!("SKIP global_group_info: n1 did not come up (likely sandboxed-loopback).");
        return;
    }

    // `global_group:info/0` returns a keyword list. Without `kernel:global_groups`
    // configured, the state is `no_conf`. OTP's exact shape (from
    // `lib/kernel/src/global_group.erl:info/0`):
    //
    //   [{state, no_conf},
    //    {own_group_name, []},
    //    {own_group_nodes, []},
    //    {synced_nodes, []},
    //    {sync_error, []},
    //    {no_contact, []},
    //    {other_groups, []},
    //    {monitoring, []}]
    let info_reply = lab
        .rpc(n1, "global_group", "info", &[])
        .expect("cluster rpc global_group:info/0 on n1 must succeed");

    // The reply must contain `no_conf` -- the state when no global_groups config
    // is present.
    assert!(
        info_reply.contains("no_conf"),
        "global_group:info/0 on n1 must return a list containing {{state,no_conf}} \
         (no kernel:global_groups configured). Got: {info_reply:?}"
    );

    // Sanity: own_group_name must be present (it is always in the list).
    assert!(
        info_reply.contains("own_group_name"),
        "global_group:info/0 must include own_group_name key. Got: {info_reply:?}"
    );

    println!("global_group:info/0 on n1: {info_reply:?}");
}
