//! REMOTE group-leader `io:format` SYNCHRONY differential: DREAM 2-daemon
//! cluster vs C BEAM (OTP 29.0.1, mise-pinned).
//!
//! # What this proves (when green)
//!
//! OTP's `io:format` is SYNCHRONOUS: `io.erl::execute_request/3` monitors the
//! io-server, sends `{io_request, self(), Mref, Req}`, and blocks in
//! `receive {io_reply, Mref, R} -> R; {'DOWN',Mref,_,_,_} -> {error,terminated}`.
//! That synchrony holds even when the caller's group_leader lives on ANOTHER
//! node -- the caller still waits for the remote device's reply, and a device
//! `{error, Reason}` reply is RAISED (`o_request/2` -> `erlang:error(conv_reason
//! (Reason), ...)`), not swallowed.
//!
//! DREAM's remote group-leader branch was fire-and-forget: it shipped the
//! io_request and immediately returned `ok` without awaiting the `{io_reply}`.
//! That is the one genuine distributed-I/O BEAM divergence: a process whose GL
//! is remote (a) could proceed/exit before the remote output flushed and (b)
//! swallowed a device error OTP raises.
//!
//! The driver `rgl_io_drv:run/1` runs ON n1; it spawns a custom io_server on the
//! PEER (n2) -- so the server is REMOTE to the worker -- points a worker's
//! group_leader at it, calls `io:format`, and reports two booleans:
//!   - `err`: the device `{error, my_reason}` reply was RAISED (caught). OTP
//!     raises `error:badarg`; fire-and-forget returns `ok` -> not caught.
//!   - `order`: the device's `{rendered, _}` marker (sent BEFORE the reply, so
//!     same-sender FIFO puts it ahead) was already in the worker's mailbox when
//!     `io:format` returned -- i.e. `io:format` BLOCKED on the remote reply.
//!     Fire-and-forget returns before the remote device runs, so the marker has
//!     not arrived.
//!
//! Both are `true` on C BEAM. DREAM must match.
//!
//! # Apples-to-apples invocation
//!
//! Both sides invoke `run/1` THE SAME WAY -- via `rpc:call` from a third
//! "caller" node toward n1 -- so the topology is identical. The OTP oracle
//! spawns n1 + n2 as `peer` nodes and the escript is the caller; DREAM boots
//! n1 + n2 daemons and the `cluster rpc` transient prober is the caller.
//!
//! # Gating / self-skip
//!
//! Self-contained (compiles its own driver ebin, embedded EPMD) and self-skips
//! green when the mise OTP 29.0.1 toolchain or the `dreamvm` binary is absent,
//! or the cluster never forms (a sandboxed-loopback environment).

mod harness;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use harness::cluster_lab::{ClusterLab, NodeSpec};

const DRIVER_MODULE: &str = "rgl_io_drv";

/// The driver, compiled at test time (NOT a committed fixture). `run/1` is
/// invoked via `rpc:call(Caller -> n1, run, [n2])` on BOTH sides.
const DRIVER_SOURCE: &str = r#"-module(rgl_io_drv).
-export([run/1, io_server/0]).

%% A custom io_server. For every io_request it FIRST sends the requester a
%% {rendered, ReplyAs} marker ("the device finished rendering") and THEN replies
%% {io_reply, ReplyAs, {error, my_reason}} -- a device error OTP's io:format
%% RAISES (conv_reason(my_reason) -> badarg). Same-sender FIFO guarantees the
%% marker precedes the reply, so a SYNCHRONOUS caller observes it in its mailbox
%% by the time io:format returns; a fire-and-forget caller does not.
io_server() ->
    receive
        {io_request, From, ReplyAs, _Req} ->
            From ! {rendered, ReplyAs},
            From ! {io_reply, ReplyAs, {error, my_reason}},
            io_server();
        _Other ->
            io_server()
    end.

%% Invoked via rpc:call(Caller -> n1, run, [Peer=n2]). Spawns the io_server on
%% the PEER (so it is REMOTE to the worker), points a worker's group_leader at
%% it, and reports the err/order probes as a `|`-joined token string.
run(Peer) ->
    Parent = self(),
    Server = rpc:call(Peer, erlang, spawn, [?MODULE, io_server, []]),
    true = is_pid(Server),
    _W = spawn(fun() ->
        true = group_leader(Server, self()),
        Caught = try io:format("hello~n", []) of
                     ok -> false
                 catch _:_ -> true end,
        %% Did the device's pre-reply marker land before io:format returned?
        Order = receive {rendered, _} -> true after 0 -> false end,
        Parent ! {probe, Caught, Order}
    end),
    receive
        {probe, C, O} ->
            string:join(["err=" ++ b(C), "order=" ++ b(O)], "|")
    after 15000 ->
        "err=timeout|order=timeout"
    end.

b(true) -> "true";
b(false) -> "false".
"#;

// ---------------------------------------------------------------------------
// Toolchain discovery (self-skip).
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_bin(otp_root: &Path) -> Option<PathBuf> {
    let p = otp_root.join("bin/erlc");
    p.is_file().then_some(p)
}

fn erl_bin(otp_root: &Path) -> Option<PathBuf> {
    let p = otp_root.join("bin/erl");
    p.is_file().then_some(p)
}

// ---------------------------------------------------------------------------
// Throwaway temp dir (driver source + compiled ebin + oracle escript).
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-rglio-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create rglio temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn build_driver_ebin(dir: &Path, erlc: &Path) -> Option<PathBuf> {
    let src = dir.join(format!("{DRIVER_MODULE}.erl"));
    std::fs::write(&src, DRIVER_SOURCE).expect("write driver .erl");
    let ebin = dir.join("ebin");
    std::fs::create_dir_all(&ebin).expect("create driver ebin");

    let out = Command::new(erlc)
        .arg("-o")
        .arg(&ebin)
        .arg(&src)
        .output()
        .ok()?;
    if !out.status.success() {
        eprintln!(
            "SKIP remote_group_leader_io_sync_diff: erlc failed to compile the driver: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    if !ebin.join(format!("{DRIVER_MODULE}.beam")).is_file() {
        eprintln!("SKIP remote_group_leader_io_sync_diff: erlc produced no .beam");
        return None;
    }
    Some(ebin)
}

/// OTP oracle: the escript node is the CALLER; it spawns n1 + n2 `peer` nodes,
/// connects them, then `rpc:call(N1, run, [N2])`. Returns the parsed `key ->
/// bool-string` map, or `None` if peers could not boot (sandbox).
fn otp_oracle(dir: &Path, erl: &Path, ebin: &Path) -> Option<BTreeMap<String, String>> {
    let escript = dir.join("oracle.escript");
    let body = format!(
        r#"#!/usr/bin/env escript
%%! -name rglio_caller@127.0.0.1 -setcookie rglio -pa {ebin}
main(_) ->
    P1 = peer:start(#{{name => rglio_n1, host => "127.0.0.1", longnames => true,
                       args => ["-setcookie", "rglio", "-pa", "{ebin}"]}}),
    P2 = peer:start(#{{name => rglio_n2, host => "127.0.0.1", longnames => true,
                       args => ["-setcookie", "rglio", "-pa", "{ebin}"]}}),
    case {{P1, P2}} of
        {{{{ok, Pr1, N1}}, {{ok, Pr2, N2}}}} ->
            true = erpc:call(N1, net_kernel, connect_node, [N2]),
            Out = rpc:call(N1, {DRIVER_MODULE}, run, [N2]),
            io:format("~s~n", [Out]),
            peer:stop(Pr1), peer:stop(Pr2),
            halt(0);
        Err ->
            io:format(standard_error, "oracle peer:start failed: ~p~n", [Err]),
            halt(2)
    end.
"#,
        ebin = ebin.display(),
    );
    std::fs::write(&escript, body).expect("write oracle escript");

    let escript_bin = erl.parent()?.join("escript");
    let out = Command::new(&escript_bin).arg(&escript).output().ok()?;
    if !out.status.success() {
        eprintln!(
            "SKIP remote_group_leader_io_sync_diff: OTP oracle failed (no peer node?): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("");
    let oracle = parse_battery(line);
    (oracle.len() == 2).then_some(oracle)
}

fn parse_battery(s: &str) -> BTreeMap<String, String> {
    s.split('|')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// Decode a `cluster rpc`-rendered charlist (a `List` of `SmallInteger`s) back
/// to its string. `run/1` returns an Erlang string; the `cluster rpc` verb
/// prints the reply with the `erly_etf::Term` Debug formatter.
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

// ---------------------------------------------------------------------------
// The differential
// ---------------------------------------------------------------------------

#[test]
#[ignore = "acceptance-tier: spawns an OTP peer + a 2-daemon DREAM cluster (~15s); flakes under full-workspace parallel load. Run via `cargo test -- --ignored` / `just acceptance`."]
fn remote_group_leader_io_format_is_synchronous_like_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP remote_group_leader_io_sync_diff: mise OTP 29.0.1 not installed.");
        return;
    };
    let (Some(erlc), Some(erl)) = (erlc_bin(&otp_root), erl_bin(&otp_root)) else {
        eprintln!("SKIP remote_group_leader_io_sync_diff: erlc/erl not found in the OTP root.");
        return;
    };

    let dir = TempDir::new("cluster");
    let Some(driver_ebin) = build_driver_ebin(dir.path(), &erlc) else {
        return;
    };

    // 1. The OTP oracle (the C-BEAM reference).
    let Some(oracle) = otp_oracle(dir.path(), &erl, &driver_ebin) else {
        return;
    };
    // C BEAM's io:format is synchronous even to a remote group leader, so it
    // raises the device error and observes the device's pre-reply marker.
    for k in ["err", "order"] {
        assert_eq!(
            oracle.get(k).map(String::as_str),
            Some("true"),
            "OTP oracle expected {k}=true (synchronous remote io:format); got {:?}",
            oracle.get(k)
        );
    }

    // 2. The DREAM cluster: two real daemons loading the same driver ebin.
    let n1 = "n1@127.0.0.1";
    let n2 = "n2@127.0.0.1";
    let specs = [
        NodeSpec::dream(n1)
            .start_apps(["kernel", "stdlib"])
            .extra_ebins([driver_ebin.clone()]),
        NodeSpec::dream(n2)
            .start_apps(["kernel", "stdlib"])
            .extra_ebins([driver_ebin]),
    ];

    let Some(lab) = ClusterLab::boot(&specs) else {
        return;
    };

    // Wait for the mesh to form and the driver to load on both.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut formed = false;
    while Instant::now() < deadline {
        let mesh = lab
            .rpc(n1, "erlang", "nodes", &[])
            .map(|v| v.contains(n2))
            .unwrap_or(false);
        let p2 = lab.rpc(n2, "erlang", "node", &[]);
        if mesh && p2.is_ok() {
            formed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !formed {
        eprintln!(
            "SKIP remote_group_leader_io_sync_diff: the 2-daemon cluster never formed / answered \
             RPC (likely a sandboxed-loopback environment)."
        );
        return;
    }

    // 3. Drive run/1 on DREAM n1 toward n2 via the `cluster rpc` prober.
    let rendered = lab
        .rpc(n1, DRIVER_MODULE, "run", &[n2])
        .expect("rgl_io_drv:run/1 on n1 must round-trip over the cluster rpc control plane");
    let dream_str = decode_charlist(&rendered)
        .unwrap_or_else(|| panic!("DREAM run/1 reply was not a decodable charlist: {rendered}"));
    let dream = parse_battery(&dream_str);

    // 4. Every probe must match C BEAM (all `true`).
    let mut mismatches: Vec<String> = Vec::new();
    for (key, want) in &oracle {
        match dream.get(key) {
            Some(got) if got == want => {}
            Some(got) => mismatches.push(format!("  {key}: OTP={want:?}  DREAM={got:?}")),
            None => mismatches.push(format!("  {key}: OTP={want:?}  DREAM=<absent>")),
        }
    }

    assert!(
        mismatches.is_empty(),
        "remote group-leader io:format diverged from C BEAM on {} probe(s):\n{}\n\
         (a remote io:format must BLOCK on the device reply and RAISE a device error)",
        mismatches.len(),
        mismatches.join("\n")
    );

    println!(
        "remote group-leader io:format: 2/2 probes match C BEAM (OTP 29.0.1) -- \
         err (device error raised) + order (blocked on the remote reply)."
    );
}
