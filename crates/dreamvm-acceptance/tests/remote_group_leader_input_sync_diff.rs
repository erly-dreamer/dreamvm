//! REMOTE group-leader INPUT (`io:get_line`) SYNCHRONY differential: DREAM
//! 2-daemon cluster vs C BEAM (OTP 29.0.1, mise-pinned).
//!
//! # What this proves (when green)
//!
//! OTP's input requests are SYNCHRONOUS: `io.erl::execute_request/3` monitors
//! the io-server, sends `{io_request, self(), Mref, {get_line, ...}}`, and blocks
//! in `receive {io_reply, Mref, R} -> R; {'DOWN',...} -> {error,terminated} end`.
//! That synchrony holds even when the caller's group_leader lives on ANOTHER
//! node -- the caller ROUTES the request to the remote device and waits for its
//! reply Data (a charlist / binary / `eof` / `{error, Reason}`), returned
//! VERBATIM (input is `request`, not `o_request`: an `{error,_}` reply is a
//! VALUE, never raised).
//!
//! DREAM's remote group-leader INPUT branch was fire-and-forget the other way:
//! it returned `eof` IMMEDIATELY without asking the remote GL. That is wrong
//! whenever the remote GL HAS input -- a custom remote io_server (or an `-remsh`
//! terminal) that replies with data: OTP returns the data, DREAM returned `eof`.
//! This is the input twin of the remote-`io:format` output divergence.
//!
//! The driver `rgl_in_drv:run/1` runs ON n1; for each probe it spawns a custom
//! io_server on the PEER (n2) -- so the server is REMOTE to the worker -- points
//! a worker's group_leader at it, calls `io:get_line("")`, and reports what came
//! back. Three probes exercise the three reply shapes a remote GL can produce:
//!   - `data`: the server replies `{io_reply, Ref, "lineone"}`. OTP returns the
//!     charlist `"lineone"`; fire-and-forget returns `eof` (never asked).
//!   - `eof`:  the server replies `{io_reply, Ref, eof}`. Both return `eof` --
//!     but OTP's comes FROM the routed remote reply, DREAM's old path
//!     short-circuited (this probe matches either way; it pins the eof
//!     passthrough so the fix does not regress the genuine-eof case).
//!   - `err`:  the server replies `{io_reply, Ref, {error, my_reason}}`. OTP
//!     returns the tuple `{error, my_reason}` as a VALUE (input does not raise);
//!     fire-and-forget returns `eof`.
//!
//! On C BEAM: `data=str_lineone`, `eof=eof`, `err=err_my_reason`. DREAM must
//! match. The old DREAM gives `eof` for all three (`data`/`err` diverge).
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

const DRIVER_MODULE: &str = "rgl_in_drv";

/// The driver, compiled at test time (NOT a committed fixture). `run/1` is
/// invoked via `rpc:call(Caller -> n1, run, [n2])` on BOTH sides.
const DRIVER_SOURCE: &str = r#"-module(rgl_in_drv).
-export([run/1, io_server/1]).

%% A custom io_server parameterised by the fixed reply it hands back for every
%% input io_request. A real terminal device would read from a tty here; the
%% point of the differential is the ROUTING + await, so a synthetic reply is
%% exactly the observable a remote GL produces.
io_server(Reply) ->
    receive
        {io_request, From, ReplyAs, _Req} ->
            From ! {io_reply, ReplyAs, Reply},
            io_server(Reply);
        _Other ->
            io_server(Reply)
    end.

%% Invoked via rpc:call(Caller -> n1, run, [Peer=n2]). Runs three probes, each
%% spawning a fresh io_server on the PEER (so it is REMOTE to the worker),
%% pointing a worker's group_leader at it, calling io:get_line/1, and reporting
%% the result as a `|`-joined token string.
run(Peer) ->
    Data = probe(Peer, "lineone"),
    Eof  = probe(Peer, eof),
    Err  = probe(Peer, {error, my_reason}),
    string:join(["data=" ++ fmt(Data),
                 "eof=" ++ fmt(Eof),
                 "err=" ++ fmt(Err)], "|").

probe(Peer, Reply) ->
    Parent = self(),
    Server = rpc:call(Peer, erlang, spawn, [?MODULE, io_server, [Reply]]),
    true = is_pid(Server),
    _W = spawn(fun() ->
        true = group_leader(Server, self()),
        R = io:get_line(""),
        Parent ! {probe, R}
    end),
    receive
        {probe, R} -> R
    after 15000 ->
        timeout
    end.

fmt(eof) -> "eof";
fmt(timeout) -> "timeout";
fmt({error, R}) when is_atom(R) -> "err_" ++ atom_to_list(R);
fmt(L) when is_list(L) -> "str_" ++ L;
fmt(Other) -> lists:flatten(io_lib:format("~p", [Other])).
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
            "dreamvm-rglin-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create rglin temp dir");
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
            "SKIP remote_group_leader_input_sync_diff: erlc failed to compile the driver: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    if !ebin.join(format!("{DRIVER_MODULE}.beam")).is_file() {
        eprintln!("SKIP remote_group_leader_input_sync_diff: erlc produced no .beam");
        return None;
    }
    Some(ebin)
}

/// OTP oracle: the escript node is the CALLER; it spawns n1 + n2 `peer` nodes,
/// connects them, then `rpc:call(N1, run, [N2])`. Returns the parsed `key ->
/// token-string` map, or `None` if peers could not boot (sandbox).
fn otp_oracle(dir: &Path, erl: &Path, ebin: &Path) -> Option<BTreeMap<String, String>> {
    let escript = dir.join("oracle.escript");
    let body = format!(
        r#"#!/usr/bin/env escript
%%! -name rglin_caller@127.0.0.1 -setcookie rglin -pa {ebin}
main(_) ->
    P1 = peer:start(#{{name => rglin_n1, host => "127.0.0.1", longnames => true,
                       args => ["-setcookie", "rglin", "-pa", "{ebin}"]}}),
    P2 = peer:start(#{{name => rglin_n2, host => "127.0.0.1", longnames => true,
                       args => ["-setcookie", "rglin", "-pa", "{ebin}"]}}),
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
            "SKIP remote_group_leader_input_sync_diff: OTP oracle failed (no peer node?): {}",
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
    (oracle.len() == 3).then_some(oracle)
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
fn remote_group_leader_input_is_synchronous_like_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP remote_group_leader_input_sync_diff: mise OTP 29.0.1 not installed.");
        return;
    };
    let (Some(erlc), Some(erl)) = (erlc_bin(&otp_root), erl_bin(&otp_root)) else {
        eprintln!("SKIP remote_group_leader_input_sync_diff: erlc/erl not found in the OTP root.");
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
    // C BEAM routes input to the remote group leader and returns its reply Data.
    let expected = [
        ("data", "str_lineone"),
        ("eof", "eof"),
        ("err", "err_my_reason"),
    ];
    for (k, want) in expected {
        assert_eq!(
            oracle.get(k).map(String::as_str),
            Some(want),
            "OTP oracle expected {k}={want} (synchronous remote io:get_line); got {:?}",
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
            "SKIP remote_group_leader_input_sync_diff: the 2-daemon cluster never formed / answered \
             RPC (likely a sandboxed-loopback environment)."
        );
        return;
    }

    // 3. Drive run/1 on DREAM n1 toward n2 via the `cluster rpc` prober.
    let rendered = lab
        .rpc(n1, DRIVER_MODULE, "run", &[n2])
        .expect("rgl_in_drv:run/1 on n1 must round-trip over the cluster rpc control plane");
    let dream_str = decode_charlist(&rendered)
        .unwrap_or_else(|| panic!("DREAM run/1 reply was not a decodable charlist: {rendered}"));
    let dream = parse_battery(&dream_str);

    // 4. Every probe must match C BEAM.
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
        "remote group-leader io:get_line diverged from C BEAM on {} probe(s):\n{}\n\
         (a remote input request must be ROUTED to the remote GL and BLOCK on its reply Data)",
        mismatches.len(),
        mismatches.join("\n")
    );

    println!(
        "remote group-leader io:get_line: 3/3 probes match C BEAM (OTP 29.0.1) -- \
         data (charlist routed back), eof (genuine remote eof), err ({{error,_}} returned as value)."
    );
}
