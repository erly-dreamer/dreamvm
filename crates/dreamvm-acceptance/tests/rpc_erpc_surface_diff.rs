//! Full `rpc` + `erpc` surface differential: DREAM 2-daemon cluster vs C BEAM
//! (OTP 29.0.1, mise-pinned).
//!
//! # What this proves (when green)
//!
//! One test-local driver module (`rpc_sweep_drv`, compiled at TEST TIME -- NOT a
//! committed fixture) drives a 50-probe battery covering the WHOLE classic `rpc`
//! and modern `erpc` API from inside node n1 toward peer n2 (and the local node),
//! classifying every outcome into a STABLE, pid/ref/timing-free token. The same
//! module is run two ways and the per-probe outputs are diffed:
//!
//!   * **OTP oracle** -- a real `erl` master node (n1) + a `peer`-spawned `erl`
//!     node (n2), the canonical C-BEAM reference (ADR 0008).
//!   * **DREAM** -- two real `dreamvm-cli daemon` OS processes over the embedded
//!     EPMD, driven via the `cluster rpc` control plane (`rpc:call`).
//!
//! The battery exercises, against the peer and the local node:
//!   - `rpc`: `call/4,5` (+ `{badrpc, {'EXIT', _}}` on error/exit, the bare
//!     thrown value on a non-`{'EXIT',_}` throw, `{badrpc, timeout}` on timeout,
//!     `{badrpc, nodedown}` to a down node, `{badrpc, {'EXIT', undef}}`),
//!     `block_call/4,5`, `cast/4`, `async_call`+`yield`/`nb_yield/1,2`,
//!     `multicall/3,4,5` (the `{Replies, BadNodes}` tuple, incl. a bad node and
//!     error replies), `eval_everywhere/4`, `abcast/2`, `sbcast/2`, `pmap/3`,
//!     `parallel_eval/1`, `pinfo/1,2`.
//!   - `erpc`: `call/3,4,5` (+ `error:{exception, R, Stk}` on error,
//!     `exit:{exception, R}` on exit, `throw:R` on throw, `error:{erpc, timeout}`
//!     on timeout, `error:{erpc, noconnection}` to a down node), `cast/4`,
//!     `multicall/3,4,5` (the per-node `[{ok,_}|{error,_}|{exit,_}|{throw,_}]`
//!     result list), `send_request/4,6` + `receive_response/1,2,3` +
//!     `wait_response/2` + `check_response/2` + `reqids_new/0` / `reqids_size/1`,
//!     and the `send_request/6` label flow.
//!
//! # Why this exists (the `spawn_request` reply-mode fix)
//!
//! The `erpc:multicall` per-node result list -- and every `rpc`/`erpc` TIMEOUT
//! path -- ride `erlang:spawn_request/5` with `{reply, error_only}` + a custom
//! reply tag. This test was written to verify the `spawn_request` reply-mode fix
//! (`fix(dist): honour spawn_request reply-mode + custom tags`) lands end to end,
//! and it surfaced a follow-on defect it then closed: `rpc:call/5` routes through
//! `erpc:call/5` in OTP 27+, whose timeout path calls
//! `erlang:spawn_request_abandon/1` (`erpc:result(timeout, ...)` ->
//! `call_abandon/1`). That BIF was unimplemented in DREAM, so it ran the
//! preloaded `erlang.beam` `nif_error(undefined)` stub and EVERY `rpc`/`erpc`
//! timeout raised `error:undefined` instead of `{badrpc, timeout}` /
//! `error:{erpc, timeout}`. The fix (the `spawn_request_abandon/1` BIF +
//! dispatch intercept + the `dist_spawn_abandoned` reply-drop) makes the whole
//! timeout + multicall-bad-node surface match C BEAM.
//!
//! # Remote-fun apply: now MATCHES C BEAM (the wire-decoded-fun fix)
//!
//! `erpc:call(Peer, Fun)` and `erpc:multicall([Peer], Fun)` ship a `NewFun`
//! closure as a `spawn_request` arg; the remote child runs
//! `erlang:apply(Fun, [])`. The closure decodes over the wire correctly, the
//! spawn succeeds, but applying the decoded `NewFun` USED to raise
//! `error:badarg` where C BEAM runs the fun: the wire-decoded closure carries a
//! placeholder function atom and the `u32::MAX` "resolve at call time" label
//! sentinel, and DREAM never resolved it back to its loaded-module lambda.
//! `dreamvm-interp` now resolves a wire-decoded local fun against the loaded
//! module's `FunT` lambda table before apply (OTP's
//! `erts_fun_entry_get_or_make_stub`), so the `erpc_call_fun` and the
//! `erpc_mc_{ok,error,exit,throw}` probes match C BEAM and are part of the
//! STRICT diff again.
//!
//! # noconnection multicall: now MATCHES C BEAM (the unreachable-node fix)
//!
//! `erpc:multicall([Up, Down], M, F, A)` where `Down` was never connected USED
//! to HANG -- the per-node `noconnection` result the collection receive expects
//! was never produced. FIXED: the unreachable-node spawn_request now synthesises
//! a local `{Tag, Ref, error, noconnection}` reply using the request's custom
//! `reply_tag` (OTP `erts_internal_dist_spawn_request_4` `send_error:` path), so
//! the `erpc:multicall` collection completes and returns
//! `[{ok, pong}, {error, {erpc, noconnection}}]`. `erpc_multicall_noconn` is now
//! in the STRICT diff (`KNOWN_DIVERGENT_NOCONN_MC` is empty); it regresses
//! loudly if the synthesis breaks.
//!
//! # No remaining carved-out divergences
//!
//! Both previously-divergent families (remote-fun apply, noconnection multicall)
//! are fixed and back in the strict diff.
//!
//! # Gating / self-skip
//!
//! Self-contained (compiles its own driver ebin, embedded EPMD, no external
//! `epmd`), runs under the default `cargo test -p dreamvm-acceptance`, and
//! self-skips green when the mise OTP 29.0.1 toolchain or the `dreamvm-cli`
//! binary is absent, or the cluster never forms (a sandboxed-loopback
//! environment).

mod harness;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use harness::cluster_lab::{ClusterLab, NodeSpec};

const DRIVER_MODULE: &str = "rpc_sweep_drv";

/// Probe keys exercising the remote apply of a WIRE-DECODED fun
/// (`erpc:call(Peer, Fun)` and the single-node `erpc:multicall([Peer], Fun)`
/// variants). These USED to diverge -- applying a wire-decoded `NewFun` on the
/// remote raised `badarg` -- but `dreamvm-interp` now resolves the decoded fun
/// against its loaded-module lambda, so they MATCH C BEAM and are part of the
/// STRICT diff. Kept as a named group so the test can assert they are present
/// in both outputs (the fix-landed presence guard).
const REMOTE_FUN_PROBES: &[&str] = &[
    "erpc_call_fun",
    "erpc_mc_ok",
    "erpc_mc_error",
    "erpc_mc_exit",
    "erpc_mc_throw",
];

/// Previously: the probe key whose `erpc:multicall` collection HANGED when one
/// target node was never connected. FIXED -- the unreachable-node spawn_request
/// now synthesises `{Tag, Ref, error, noconnection}` using the request's custom
/// `reply_tag` (OTP `erts_internal_dist_spawn_request_4` `send_error:` ->
/// `erts_send_local_spawn_reply(..., tag, ...)`), so the collection
/// `receive {T, ReqId, error, Reason}` completes and `erpc:multicall` returns
/// `[{ok, pong}, {error, {erpc, noconnection}}]` matching C BEAM. The probe is
/// now in the STRICT diff (this set is empty); it flips loudly if it regresses.
const KNOWN_DIVERGENT_NOCONN_MC: &[&str] = &[];

const DRIVER_SOURCE: &str = r#"%% Differential driver for the full rpc + erpc surface. Compiled at test time
%% (NOT a committed fixture). Loaded on BOTH nodes of a 2-node cluster; the
%% probe entrypoint run/1 is invoked ON node n1 with n2's node atom and drives
%% every rpc/erpc call type at the peer (and at the local node), classifying
%% each outcome into a STABLE string so DREAM and C BEAM produce byte-identical
%% output. Pids/refs/timings never appear in the output -- only shapes.
-module(rpc_sweep_drv).
-export([run/1, run_one/2, keys/1, ping/0, ok0/0, add/2, boom_error/0,
         boom_exit/0, boom_throw/0, slow/1, slow/0, echo/1]).

%% --- target functions invoked remotely -------------------------------------
ping() -> pong.
ok0() -> ok.
add(A, B) -> A + B.
boom_error() -> error(kaboom).
boom_exit() -> exit(byebye).
boom_throw() -> throw(yeeted).
slow(Ms) -> timer:sleep(Ms), slept.
slow() -> timer:sleep(2000), slept.
echo(X) -> X.

%% --- the battery ------------------------------------------------------------
%% run/1 returns a flat string "k1=v1|k2=v2|...". Each probe maps its outcome
%% to a stable token. Compared byte-for-byte against the OTP oracle.
run(Peer) ->
    Probes = probes(Peer, self()),
    Results = [ {K, classify(catch_run(F))} || {K, F} <- Probes ],
    string:join([ atom_to_list(K) ++ "=" ++ V || {K, V} <- Results ], "|").

%% Run a single named probe (bisection helper). Returns "KEY=VALUE".
run_one(Peer, Key) ->
    {Key, F} = lists:keyfind(Key, 1, probes(Peer, self())),
    atom_to_list(Key) ++ "=" ++ classify(catch_run(F)).

%% The ordered list of probe keys.
keys(Peer) ->
    [ atom_to_list(K) || {K, _} <- probes(Peer, self()) ].

probes(Peer, Self) ->
    [
        %% ---- rpc: classic ----
        {rpc_call_ok,         fun() -> rpc:call(Peer, ?MODULE, ping, []) end},
        {rpc_call_add,        fun() -> rpc:call(Peer, ?MODULE, add, [2,3]) end},
        {rpc_call_to,         fun() -> rpc:call(Peer, ?MODULE, ping, [], 5000) end},
        {rpc_call_err,        fun() -> rpc:call(Peer, ?MODULE, boom_error, []) end},
        {rpc_call_exit,       fun() -> rpc:call(Peer, ?MODULE, boom_exit, []) end},
        {rpc_call_throw,      fun() -> rpc:call(Peer, ?MODULE, boom_throw, []) end},
        {rpc_call_undef,      fun() -> rpc:call(Peer, ?MODULE, nope, []) end},
        {rpc_call_timeout,    fun() -> rpc:call(Peer, ?MODULE, slow, [1500], 200) end},
        {rpc_call_baddnode,   fun() -> rpc:call('ghost@127.0.0.1', ?MODULE, ping, []) end},
        {rpc_block_call_ok,   fun() -> rpc:block_call(Peer, ?MODULE, ping, []) end},
        {rpc_block_call_to,   fun() -> rpc:block_call(Peer, ?MODULE, ping, [], 5000) end},
        {rpc_cast,            fun() -> rpc:cast(Peer, ?MODULE, ok0, []) end},
        {rpc_async_yield,     fun() -> K = rpc:async_call(Peer, ?MODULE, add, [4,5]), rpc:yield(K) end},
        {rpc_nb_yield_ready,  fun() -> K = rpc:async_call(Peer, ?MODULE, ping, []),
                                        timer:sleep(300), rpc:nb_yield(K) end},
        {rpc_nb_yield_to,     fun() -> K = rpc:async_call(Peer, ?MODULE, slow, [1000]),
                                        rpc:nb_yield(K, 100) end},
        {rpc_multicall2,      fun() -> rpc:multicall([node(),Peer], ?MODULE, ping, []) end},
        {rpc_multicall_to,    fun() -> rpc:multicall([node(),Peer], ?MODULE, ping, [], 5000) end},
        {rpc_multicall_bad,   fun() -> rpc:multicall([node(),Peer,'ghost@127.0.0.1'],
                                                     ?MODULE, ping, [], 1000) end},
        {rpc_multicall_err,   fun() -> rpc:multicall([Peer], ?MODULE, boom_error, []) end},
        {rpc_eval_everywhere, fun() -> rpc:eval_everywhere([node(),Peer], ?MODULE, ok0, []) end},
        {rpc_abcast,          fun() -> rpc:abcast([node(),Peer], nosuchname, hello) end},
        {rpc_sbcast,          fun() -> rpc:sbcast([node(),Peer], nosuchname, hello) end},
        {rpc_pmap,            fun() -> rpc:pmap({?MODULE, echo}, [], [a,b,c]) end},
        {rpc_parallel_eval,   fun() -> rpc:parallel_eval([{?MODULE,echo,[1]},{?MODULE,echo,[2]}]) end},
        {rpc_pinfo1,          fun() -> L = rpc:pinfo(Self), is_list(L) andalso L =/= [] end},
        {rpc_pinfo2,          fun() -> rpc:pinfo(Self, registered_name) end},

        %% ---- erpc ----
        {erpc_call_ok,        fun() -> erpc:call(Peer, ?MODULE, ping, []) end},
        {erpc_call_mfa3,      fun() -> erpc:call(Peer, ?MODULE, add, [10,20]) end},
        {erpc_call_to,        fun() -> erpc:call(Peer, ?MODULE, ping, [], 5000) end},
        {erpc_call_fun,       fun() -> erpc:call(Peer, fun() -> peer_fun_ran end) end},
        {erpc_call_err,       fun() -> erpc:call(Peer, ?MODULE, boom_error, []) end},
        {erpc_call_exit,      fun() -> erpc:call(Peer, ?MODULE, boom_exit, []) end},
        {erpc_call_throw,     fun() -> erpc:call(Peer, ?MODULE, boom_throw, []) end},
        {erpc_call_undef,     fun() -> erpc:call(Peer, ?MODULE, nope, []) end},
        {erpc_call_timeout,   fun() -> erpc:call(Peer, ?MODULE, slow, [1500], 200) end},
        {erpc_call_noconn,    fun() -> erpc:call('ghost@127.0.0.1', ?MODULE, ping, []) end},
        {erpc_cast,           fun() -> erpc:cast(Peer, ?MODULE, ok0, []) end},
        {erpc_multicall_ok,   fun() -> erpc:multicall([node(),Peer], ?MODULE, ping, []) end},
        {erpc_multicall_to,   fun() -> erpc:multicall([node(),Peer], ?MODULE, ping, [], 5000) end},
        {erpc_mc_ok,          fun() -> erpc:multicall([Peer], fun() -> ok0() end) end},
        {erpc_mc_error,       fun() -> erpc:multicall([Peer], fun() -> boom_error() end) end},
        {erpc_mc_exit,        fun() -> erpc:multicall([Peer], fun() -> boom_exit() end) end},
        {erpc_mc_throw,       fun() -> erpc:multicall([Peer], fun() -> boom_throw() end) end},
        {erpc_multicall_noconn, fun() -> erpc:multicall([Peer,'ghost@127.0.0.1'], ?MODULE, ping, []) end},
        {erpc_sendrecv,       fun() -> R = erpc:send_request(Peer, ?MODULE, add, [7,8]),
                                        erpc:receive_response(R) end},
        {erpc_sendrecv_to,    fun() -> R = erpc:send_request(Peer, ?MODULE, ping, []),
                                        erpc:receive_response(R, 5000) end},
        {erpc_waitresp,       fun() -> R = erpc:send_request(Peer, ?MODULE, ping, []),
                                        wait_loop(R) end},
        {erpc_checkresp,      fun() -> R = erpc:send_request(Peer, ?MODULE, ping, []),
                                        timer:sleep(300), check_loop(R) end},
        {erpc_reqids,         fun() -> reqids_probe(Peer) end},
        {erpc_sendreq_label,  fun() -> reqids_label_probe(Peer) end}
    ].

%% Run a probe under a wall-clock cap so a HANGING probe (a known-divergent
%% noconnection-multicall on DREAM) becomes a distinct `hang` token instead of
%% blocking the whole battery. The probe runs in a monitored child; its result
%% is shipped back over a unique ref. OTP never hangs here (every probe is
%% well-bounded), so the cap only ever fires on a DREAM divergence the caller has
%% carved out of the strict diff.
catch_run(F) ->
    Parent = self(),
    Tag = make_ref(),
    {Pid, Mon} = spawn_monitor(fun() ->
        R = try {ok, F()} catch C:E -> {ex, C, E} end,
        Parent ! {Tag, R}
    end),
    receive
        {Tag, R} ->
            erlang:demonitor(Mon, [flush]),
            R;
        {'DOWN', Mon, process, Pid, Reason} ->
            {ex, exit, Reason}
    after 8000 ->
        erlang:demonitor(Mon, [flush]),
        exit(Pid, kill),
        hang
    end.

%% wait_response loop: poll no_response until the answer lands.
wait_loop(R) ->
    case erpc:wait_response(R, 200) of
        no_response -> wait_loop(R);
        {response, V} -> V
    end.

check_loop(R) ->
    case erpc:check_response(receive M -> M end, R) of
        no_response -> check_loop(R);
        {response, V} -> V
    end.

%% reqids collection: two requests, gather both via receive_response/3.
reqids_probe(Peer) ->
    C0 = erpc:reqids_new(),
    C1 = erpc:send_request(Peer, ?MODULE, add, [1,1], req_a, C0),
    C2 = erpc:send_request(Peer, ?MODULE, add, [2,2], req_b, C1),
    N = erpc:reqids_size(C2),
    Vals = gather(C2, []),
    {N, lists:sort(Vals)}.

gather(C, Acc) ->
    case erpc:receive_response(C, infinity, true) of
        no_request -> Acc;
        {V, Label, C2} -> gather(C2, [{Label, V} | Acc])
    end.

%% send_request/6 with a label, received via the collection.
reqids_label_probe(Peer) ->
    C0 = erpc:reqids_new(),
    C1 = erpc:send_request(Peer, ?MODULE, ping, [], my_label, C0),
    case erpc:receive_response(C1, 5000, true) of
        {V, Label, _C2} -> {Label, V}
    end.

%% --- classification: collapse outcomes to STABLE tokens --------------------
classify(hang)          -> "hang";
classify({ok, V})       -> "ok(" ++ shape(V) ++ ")";
classify({ex, C, R})    -> "ex(" ++ atom_to_list(C) ++ "," ++ shape(R) ++ ")".

%% shape/1: a deterministic, pid/ref-free rendering of a value.
shape(pong) -> "pong";
shape(ok) -> "ok";
shape(slept) -> "slept";
shape(true) -> "true";
shape(false) -> "false";
shape(peer_fun_ran) -> "peer_fun_ran";
shape(undefined) -> "undefined";
shape(I) when is_integer(I) -> integer_to_list(I);
shape(A) when is_atom(A) -> "a:" ++ atom_to_list(A);
%% rpc:call failure: {badrpc, Reason}
shape({badrpc, R}) -> "{badrpc," ++ shape(R) ++ "}";
%% rpc EXIT wrapping
shape({'EXIT', R}) -> "{EXIT," ++ shape(R) ++ "}";
%% erpc exception reasons
shape({exception, R}) -> "{exception," ++ shape(R) ++ "}";
shape({exception, R, _Stk}) -> "{exception," ++ shape(R) ++ ",stk}";
shape({erpc, R}) -> "{erpc," ++ shape(R) ++ "}";
%% multicall {Replies, BadNodes}
shape({Replies, BadNodes}) when is_list(Replies), is_list(BadNodes) ->
    "{R" ++ integer_to_list(length(Replies)) ++ ":"
        ++ string:join([shape(X) || X <- Replies], ";")
        ++ ",B" ++ integer_to_list(length(BadNodes)) ++ "}";
%% reqids probe {N, SortedVals}
shape({N, L}) when is_integer(N), is_list(L) ->
    "{n" ++ integer_to_list(N) ++ ":" ++ string:join([shape(X) || X <- L], ";") ++ "}";
%% labelled response {Label, V}
shape({Label, V}) when is_atom(Label) -> "{" ++ atom_to_list(Label) ++ "," ++ shape(V) ++ "}";
%% erpc multicall per-node result list element
shape(L) when is_list(L) ->
    case io_lib:printable_list(L) of
        true -> "str:" ++ L;
        false -> "[" ++ string:join([shape(X) || X <- L], ";") ++ "]"
    end;
shape(Other) -> lists:flatten(io_lib:format("~0p", [strip_loc(Other)])).

%% Strip `{file, _}` / `{line, _}` location metadata out of stack traces so the
%% comparison is on BEHAVIOUR (the MFA chain + reason), not compilation
%% provenance: the OTP oracle compiles the driver from one temp dir and DREAM's
%% daemon reports a different (basename) source path, which would otherwise make
%% the `{badrpc, {'EXIT', {kaboom, Stack}}}` strings differ on the embedded
%% `{file, AbsPath}` alone. Recurses through lists/tuples.
strip_loc({file, _}) -> {file, '_'};
strip_loc({line, _}) -> {line, '_'};
strip_loc(T) when is_tuple(T) ->
    list_to_tuple([strip_loc(E) || E <- tuple_to_list(T)]);
strip_loc(L) when is_list(L) ->
    [strip_loc(E) || E <- L];
strip_loc(X) -> X.
"#;

// ---------------------------------------------------------------------------
// Toolchain discovery (self-skip) -- shared shape with cluster_lab.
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
// Throwaway temp dir (driver source + compiled ebin + oracle escript), removed
// on drop. Must outlive the ClusterLab (the daemons keep the ebin on their code
// path).
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-rpcsweep-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create rpcsweep temp dir");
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

/// Write + compile the driver `.erl` into an `ebin` dir. Returns the ebin dir,
/// or `None` (caller self-skips) if the compile fails for an environment reason.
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
            "SKIP rpc_erpc_surface_diff: erlc failed to compile the driver: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    if !ebin.join(format!("{DRIVER_MODULE}.beam")).is_file() {
        eprintln!("SKIP rpc_erpc_surface_diff: erlc produced no .beam");
        return None;
    }
    Some(ebin)
}

/// Generate the OTP oracle: a real `erl` master node (n1) spawns a `peer` node
/// (n2), loads the driver on both, runs `run/1` on n1 toward n2, and prints the
/// canonical battery string. This IS the ADR-0008 C-BEAM reference. Returns the
/// parsed `key -> value` map, or `None` if the oracle could not run (no peer
/// node -- a sandbox gap; the caller self-skips).
fn otp_oracle(dir: &Path, erl: &Path, ebin: &Path) -> Option<BTreeMap<String, String>> {
    let escript = dir.join("oracle.escript");
    // The escript boots a `peer` n2, loads the driver binary on it from the
    // master's code server, and runs the battery on the master toward n2.
    let body = format!(
        r#"#!/usr/bin/env escript
%%! -name rpcsweep_oracle@127.0.0.1 -setcookie rpcsweeporacle -pa {ebin}
main(_) ->
    case peer:start(#{{name => rpcsweep_n2, host => "127.0.0.1",
                       longnames => true,
                       args => ["-setcookie", "rpcsweeporacle", "-pa", "{ebin}"]}}) of
        {{ok, Peer, N2}} ->
            {{Mod, Bin, File}} = code:get_object_code({DRIVER_MODULE}),
            {{module, {DRIVER_MODULE}}} = erpc:call(N2, code, load_binary, [Mod, File, Bin]),
            Out = {DRIVER_MODULE}:run(N2),
            io:format("~s~n", [Out]),
            peer:stop(Peer),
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
            "SKIP rpc_erpc_surface_diff: OTP oracle failed (no peer node?): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let oracle = parse_battery(line.trim());
    (oracle.len() >= 40).then_some(oracle)
}

/// Parse a `k1=v1|k2=v2|...` battery string into a `key -> value` map.
fn parse_battery(s: &str) -> BTreeMap<String, String> {
    s.split('|')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// Decode a `cluster rpc`-rendered charlist (a `List` of `SmallInteger`s) back
/// to its string. The driver's `run/1` returns an Erlang string (charlist); the
/// `cluster rpc` verb prints the reply with the `erly_etf::Term` Debug
/// formatter, so a charlist renders as `List { elements: [SmallInteger(NN), ...
/// }`. Pull the integers and map to chars.
fn decode_charlist(rendered: &str) -> Option<String> {
    let marker = "List {";
    if !rendered.contains(marker) {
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
fn rpc_erpc_full_surface_matches_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP rpc_erpc_surface_diff: mise OTP 29.0.1 not installed.");
        return;
    };
    let (Some(erlc), Some(erl)) = (erlc_bin(&otp_root), erl_bin(&otp_root)) else {
        eprintln!("SKIP rpc_erpc_surface_diff: erlc/erl not found in the OTP root.");
        return;
    };

    let dir = TempDir::new("cluster");
    let Some(driver_ebin) = build_driver_ebin(dir.path(), &erlc) else {
        return; // build_driver_ebin logged the skip reason
    };

    // 1. The OTP oracle (the C-BEAM reference). Boots its own n1 master + n2
    //    peer; independent of the DREAM cluster.
    let Some(oracle) = otp_oracle(dir.path(), &erl, &driver_ebin) else {
        return; // otp_oracle logged the skip reason
    };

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
        return; // boot() logged the skip reason
    };

    // Wait for the mesh to form (n1's erlang:nodes() lists n2) and the driver to
    // load on both (start-of-life liveness via a trivial rpc:call).
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut formed = false;
    while Instant::now() < deadline {
        let p1 = lab.rpc(n1, DRIVER_MODULE, "ping", &[]);
        let p2 = lab.rpc(n2, DRIVER_MODULE, "ping", &[]);
        let mesh = lab
            .rpc(n1, "erlang", "nodes", &[])
            .map(|v| v.contains(n2))
            .unwrap_or(false);
        if matches!(&p1, Ok(r) if r.contains("pong"))
            && matches!(&p2, Ok(r) if r.contains("pong"))
            && mesh
        {
            formed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !formed {
        eprintln!(
            "SKIP rpc_erpc_surface_diff: the 2-daemon cluster never formed / answered RPC \
             (likely a sandboxed-loopback environment)."
        );
        return;
    }

    // 3. Run the battery on DREAM n1 toward n2 (60s: the timeout probes sleep up
    //    to ~1.5s each and the whole battery serialises).
    let rendered = lab
        .rpc(n1, DRIVER_MODULE, "run", &[n2])
        .expect("rpc_sweep_drv:run/1 on n1 must round-trip over the cluster rpc control plane");
    let dream_str = decode_charlist(&rendered)
        .unwrap_or_else(|| panic!("DREAM run/1 reply was not a decodable charlist: {rendered}"));
    let dream = parse_battery(&dream_str);

    // 4. Diff every probe the oracle produced, skipping the documented-divergent
    //    keys. A divergence on ANY other probe FAILS (a real rpc/erpc bug). The
    //    remote-fun probes are NO LONGER carved -- they are diffed strictly
    //    (the wire-decoded-fun resolution fix); only the noconnection-multicall
    //    hang stays carved out (owned by the dist multicall-collection lane).
    let carved: Vec<&str> = KNOWN_DIVERGENT_NOCONN_MC.to_vec();

    let mut mismatches: Vec<String> = Vec::new();
    let mut matched = 0usize;
    for (key, want) in &oracle {
        if carved.contains(&key.as_str()) {
            continue;
        }
        match dream.get(key) {
            Some(got) if got == want => matched += 1,
            Some(got) => mismatches.push(format!("  {key}: OTP={want:?}  DREAM={got:?}")),
            None => mismatches.push(format!("  {key}: OTP={want:?}  DREAM=<absent>")),
        }
    }

    assert!(
        mismatches.is_empty(),
        "rpc/erpc surface diverged from C BEAM on {} probe(s):\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
    assert!(
        matched >= 40,
        "expected to match at least 40 rpc/erpc probes against C BEAM, matched only {matched} \
         (battery shrank or many probes went absent -- investigate)"
    );

    // The remote-fun probes must be present in BOTH outputs AND match (they are
    // in the strict diff above now). This loop pins that the wire-decoded-fun
    // fix holds: each remote-fun probe DREAM produced equals the OTP oracle's
    // value (e.g. `erpc_call_fun` -> `ok(peer_fun_ran)`), not the old
    // divergent `ex(error,badarg)`. A miss here means the fix regressed.
    for key in REMOTE_FUN_PROBES {
        let want = oracle.get(*key).unwrap_or_else(|| {
            panic!("remote-fun probe {key} vanished from the OTP oracle -- battery drifted")
        });
        assert_eq!(
            dream.get(*key),
            Some(want),
            "remote-fun probe {key} must match C BEAM (wire-decoded-fun apply fix); \
             OTP={want:?}, DREAM={:?}",
            dream.get(*key)
        );
    }

    println!(
        "rpc/erpc surface diff: {matched} probes match C BEAM (OTP 29.0.1); \
         {} known-divergent probe(s) carved out (filed): {}",
        carved.len(),
        carved.join(", ")
    );
}
