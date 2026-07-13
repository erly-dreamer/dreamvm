//! Socket-alternative `peer:start_link/1` connection mode
//! (`peer:start_link(#{connection => 0})`).
//!
//! A `dreamvm` node must be able to start a peer child over the TCP
//! *alternative connection* -- `peer:start_link(#{connection => 0, ...})` --
//! distinct from both default-distribution (covered by
//! `peer_boot_concurrency_diff`) and `standard_io`. With `connection => 0` the
//! origin opens a listen socket on an ephemeral port, the child re-execs the
//! `dreamvm` binary with `-user peer -origin <Ip> <Port>` and connects BACK over a
//! plain TCP socket. The control channel is the socket, NOT Erlang distribution,
//! so the child node does NOT join the origin's `nodes()`.
//!
//! # The bug this guards (`inet_db:register_socket/2` on a DREAM socket)
//!
//! The origin accepts the child's TCP connection via the raw inet path
//! (`prim_inet:async_accept/2` -> `{inet_async, LSock, Ref, {ok, CliSocket}}`),
//! then `peer.erl:710` runs `true = inet_db:register_socket(CliSocket,
//! inet_tcp)`. OTP's only `register_socket/2` clause guards `is_port(Socket)`
//! (`inet_db.erl:849`), but a DREAM socket is a `Resource`, so the bytecode
//! `function_clause`s and the origin's peer gen_server terminates -- the
//! `peer:start_link` call fails where OTP returns `{ok, Pid, Node}`. DREAM
//! shadows `inet_db:register_socket/2` to accept its socket shape (same class of
//! fix as `inet:getifaddrs/0` / `inet:monitor/1`, which `function_clause` on a
//! DREAM socket Resource for the same `is_port` reason).
//!
//! # What this proves (when green)
//!
//! One `dreamvm` daemon (the origin) runs a test-compiled driver that calls
//! `peer:start_link(#{connection => 0, ...})` and reports the outcome: the call
//! returns `{ok, Pid, Node}` with `is_pid(Pid)` true, and the child is NOT in
//! the origin's `nodes()` (the alternative-connection contract). For a child
//! with no `name` option peer leaves it non-distributed, so `Node` is
//! `nonode@nohost` -- exactly what OTP 29.0.1 returns for the same call
//! (verified directly: `{ok, <pid>, nonode@nohost}`, `is_pid` true,
//! `lists:member(Node, nodes())` false).
//!
//! # Self-skip convention
//!
//! Same as the other ClusterLab differentials: self-skips green when the mise
//! OTP toolchain or the `dreamvm` binary is absent, or when the origin daemon
//! never answers `cluster ping` (a sandboxed-loopback box where the daemon /
//! socket cannot form). A wrong result on a box where the daemon DOES come up
//! fails loud.
//!
//! Run single-threaded (binds a listen socket + a shared embedded EPMD):
//!   cargo test -p dreamvm-acceptance --test peer_socket_alt_connection_diff \
//!       -- --test-threads=1

mod harness;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::cluster_lab::{COOKIE, ClusterLab, NodeSpec, compile_fixture};

/// The driver module run ON the origin node. `run/0` starts a `connection => 0`
/// peer child, holds the `peer:start_link` link in a SEPARATE long-lived process
/// (so the child survives this short-lived rpc process exiting), and returns a
/// flat, timing-free token string describing the outcome:
///
///   "started=<node>|is_pid=true|in_nodes=false"   -- the success path
///   "started=none|reason=<...>"                    -- start_link failed/timed out
fn driver_source() -> String {
    // The cookie is baked into the source as a quoted string literal so the peer
    // child's `-setcookie` argv entry is a proper string. (For `connection => 0`
    // with no `name` the child is non-distributed and the cookie is unused, but
    // we mirror the documented option shape.)
    format!(
        r#"-module(peer_alt_drv).
-export([run/0]).

run() ->
    Parent = self(),
    _Holder = spawn(fun() -> hold(Parent) end),
    receive
        {{peer_started, Pid, Node}} ->
            "started=" ++ atom_to_list(Node) ++
                "|is_pid=" ++ atom_to_list(is_pid(Pid)) ++
                "|in_nodes=" ++ atom_to_list(lists:member(Node, nodes()));
        {{peer_failed, Reason}} ->
            "started=none|reason=" ++
                lists:flatten(io_lib:format("~0p", [Reason]))
    after 25000 ->
        "started=none|reason=no_reply"
    end.

hold(Parent) ->
    try peer:start_link(#{{connection => 0,
                          args => ["-setcookie", "{cookie}"]}}) of
        {{ok, Pid, Node}} ->
            Parent ! {{peer_started, Pid, Node}},
            receive _ -> ok end;
        Other ->
            Parent ! {{peer_failed, Other}}
    catch
        Class:Err -> Parent ! {{peer_failed, {{Class, Err}}}}
    end.
"#,
        cookie = COOKIE
    )
}

/// Decode a `cluster rpc`-rendered charlist (a `List` of `SmallInteger`s) back
/// to its string. The driver's `run/0` returns an Erlang string (charlist); the
/// `cluster rpc` verb prints the reply with the `erly_etf::Term` Debug
/// formatter, so a charlist renders as `List { elements: [SmallInteger(NN), ...
/// }`. Pull the integers and map to chars. (Same shape as the rpc/erpc surface
/// + peer-boot differentials' decoders.)
fn decode_charlist(rendered: &str) -> Option<String> {
    if !rendered.contains("List {") {
        return None;
    }
    let mut out = String::new();
    let mut found = false;
    for cap in rendered.split("SmallInteger(").skip(1) {
        if let Some(end) = cap.find(')')
            && let Ok(n) = cap[..end].parse::<u32>()
            && let Some(c) = char::from_u32(n)
        {
            out.push(c);
            found = true;
        }
    }
    found.then_some(out)
}

#[test]
fn socket_alt_peer_start_link_returns_ok_pid_node_not_in_cluster() {
    let origin = "peeraltorigin@127.0.0.1";

    // Materialise + compile the driver into a per-test ebin.
    let workdir = std::env::temp_dir().join(format!("peer_alt_drv_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&workdir);
    let src = workdir.join("peer_alt_drv.erl");
    if std::fs::write(&src, driver_source()).is_err() {
        eprintln!("SKIP peer_socket_alt_connection_diff: could not write the driver source.");
        return;
    }
    let ebin = workdir.join("ebin");
    let Some(ebin) = compile_fixture(&src, &ebin) else {
        return; // compile_fixture printed the skip reason (no mise erlc).
    };
    let extra: Vec<PathBuf> = vec![ebin];

    // One origin daemon. `export_epmd_env` so the re-execed peer child inherits
    // the cluster's ephemeral shared EPMD (the child re-execs the `dreamvm` binary
    // with peer's own argv; even though the alt-connection child is
    // non-distributed, the origin daemon itself needs the shared EPMD to be
    // reachable for `cluster ping`/`rpc`).
    let Some(lab) =
        ClusterLab::boot(&[NodeSpec::dream(origin).extra_ebins(extra).export_epmd_env()])
    else {
        return; // boot() printed the skip reason.
    };

    // Wait for the origin to answer `cluster ping`.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut up = false;
    while Instant::now() < deadline {
        up = lab.ping(origin);
        if up {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !up {
        eprintln!(
            "SKIP peer_socket_alt_connection_diff: origin daemon never answered \
             `cluster ping` (cluster did not come up -- likely a sandboxed-loopback \
             environment)."
        );
        return;
    }

    // Drive the origin: call peer:start_link(#{connection => 0, ...}) and report
    // the outcome. A pre-fix daemon `function_clause`s in
    // `inet_db:register_socket/2` when the child's TCP connection is accepted,
    // the origin's peer gen_server terminates, peer's `wait_boot` fires, and the
    // driver reports `started=none`.
    let rendered = lab
        .rpc(origin, "peer_alt_drv", "run", &[])
        .expect("cluster rpc peer_alt_drv:run/0 on the origin must answer");
    let outcome = decode_charlist(&rendered).unwrap_or(rendered.clone());

    println!("peer_socket_alt_connection_diff: origin reported {outcome:?}");

    assert!(
        outcome.contains("started=nonode@nohost"),
        "socket-alternative peer:start_link(#{{connection => 0}}) must return \
         {{ok, Pid, Node}} with Node = nonode@nohost (the child is \
         non-distributed); origin reported {outcome:?} (pre-fix: \
         inet_db:register_socket/2 function_clauses on the accepted DREAM \
         socket and start_link fails)"
    );
    assert!(
        outcome.contains("is_pid=true"),
        "socket-alternative peer:start_link must return a pid as the second \
         element; origin reported {outcome:?}"
    );
    assert!(
        outcome.contains("in_nodes=false"),
        "the alternative-connection child must NOT join the origin's nodes() \
         (the control channel is a TCP socket, not Erlang distribution); origin \
         reported {outcome:?}"
    );
}
