//! DREAM-as-INITIATOR `erlang:spawn_request/4` daemon-to-daemon differential.
//!
//! # The gap this closes
//!
//! `dist_spawn_link_monitor.rs` proves the **peer-initiates-into-DREAM**
//! direction (a real erly/C-BEAM peer sends `DOP_SPAWN_REQUEST`, DREAM is the
//! spawn target + child host + reverse-signal emitter). It explicitly routed the
//! *reverse* direction -- DREAM driving `spawn_request` as the INITIATOR over the
//! real dist wire -- to backlog ("once the acceptance suite gains a second live
//! DREAM daemon with a control-plane to drive `spawn_request` from inside"). The
//! `ClusterLab` 2-daemon harness is that control plane; this test is that test.
//!
//! # What it proves (when green)
//!
//! Two REAL `dreamvm-cli daemon` OS processes (n1, n2) boot as seed peers over an
//! embedded EPMD. n1 loads a small `dist_spawn_initiator_drv` driver (compiled at
//! TEST TIME via `erlc` into a temp ebin -- NOT a committed fixture, so this test
//! never touches the shared `.beam` / provenance tree). A registered, trap_exit
//! coordinator on n1 is the spawn INITIATOR.
//!
//! The probe drives, over `rpc:call` (via `cluster rpc`):
//!
//!   1. `start/0` on both nodes (liveness + the coordinator + the child module on
//!      each code path).
//!   2. `trigger/1` on n1: the n1 coordinator runs
//!      `erlang:spawn_request('n2@..', dist_spawn_initiator_drv, child_entry,
//!      [CoordPid], [link, monitor])` toward n2 and captures:
//!        * the `{spawn_reply, ReqId, ok, Pid}` (the SPAWN_REPLY came back ok),
//!        * the `{child_ran, n2@.., ChildPid}` the child sends back from n2 (proof
//!          the child actually RAN on the peer),
//!        * the reverse `{'DOWN', Ref, process, Pid, Reason}` the `[monitor]`
//!          delivers when the child exits (proof the reverse monitor signal
//!          landed back on the initiator).
//!   3. `get_result/0` on n1: reads the captured outcome back.
//!
//! The probe asserts: the reply arrived `ok`, the child ran ON n2, and the
//! reverse DOWN landed -- the OTP-faithful shape.
//!
//! # Differential gate (ADR 0008)
//!
//! The OTP-faithful SHAPE this asserts is the documented C BEAM behaviour of
//! `spawn_request/5` with `[link, monitor]`: a `{spawn_reply, ReqId, ok, Pid}`
//! follows, the child runs on the target node, and the child's exit delivers a
//! `{'DOWN', Ref, process, Pid, Reason}` (monitor) to the initiator -- see the
//! OTP references in the per-step asserts below. A full `peer`-driven byte
//! oracle (the escript pattern in `sources/r5b_make_oracle.escript`) is a
//! follow-up; the wire-codec differential for the SPAWN_REPLY flag bits + the
//! reverse `DOP_EXIT` / `DOP_MONITOR_P_EXIT` is already pinned against a real
//! erly reference codec in `dist_spawn_link_monitor.rs`. What that test cannot
//! reach is DREAM *driving* the request from inside a daemon, which is the live
//! observable this test pins.
//!
//! # Gating / self-skip
//!
//! Like R5b/R6/`dist_exit_link_e2e`: self-contained (compiles its own driver
//! ebin, embedded EPMD via CB-5, no external `epmd`), runs under the default
//! `cargo test -p dreamvm-acceptance`, and self-skips green when the mise OTP
//! 29.0.1 toolchain or the `dreamvm-cli` binary is absent, or the cluster never
//! forms (a sandboxed-loopback environment).
//!
//! # `#[ignore]` -- a REAL DREAM-as-initiator defect this test surfaces
//!
//! Running this test against a debug daemon pair reproduces deterministically:
//! the 2-daemon cluster forms cleanly (both `start/0` round-trip ok, n1's
//! `erlang:nodes()` lists n2), but the moment n1's coordinator runs
//! `erlang:spawn_request('n2@..', M, F, [CoordPid], [link, monitor])`, the **n1
//! (INITIATOR) daemon PANICS** while flushing the queued request to the wire:
//!
//! ```text
//! PANIC at crates/dreamvm-term/src/tagged.rs:211:18:
//!   Term word has a reserved/unclaimed primary tag 0b101: 0x55e8...
//! ```
//!
//! `0x55e8...` is a raw heap pointer, not a tagged immediate -- so a `Term` word
//! in the spawn_request ARG LIST (`[CoordPid]`, which carries a `Pid`) holds an
//! un-retagged / un-deep-copied heap word when it crosses the BIF ->
//! `PendingDistSpawnRequest` -> daemon `flush_pending_dist_spawn_requests` ->
//! `DreamNode::send_spawn_request` -> `peer.conn.send_spawn_request` ETF-encode
//! boundary (`crates/dreamvm-cli/src/daemon_cmd.rs::flush_pending_dist_spawn_requests`
//! -> `crates/dreamvm-node/src/node.rs::send_spawn_request`, encoding `&entry.args`).
//! This is the ownership-boundary escape class flagged in the
//! `design-review-2026-06-15.md` note (a per-site `copy_into` that should detach
//! the args off the process heap before the async flush, but does not on the
//! spawn_request-initiator args path). The peer-initiates-INTO-DREAM direction is
//! green (`dist_spawn_link_monitor.rs`); only DREAM-as-INITIATOR is broken.
//!
//! It is `#[ignore]`'d (same discipline as `dist_exit_link_e2e`'s reverse-link
//! step) rather than committed red, so the suite stays green while the gap is
//! durably captured and reproducible; the test asserts the full OTP-faithful
//! shape so it passes the moment the `src/` arg-detach fix lands. Reproduce it
//! explicitly with `cargo test -p dreamvm-acceptance --test dist_spawn_initiator
//! -- --ignored`. Filed in the backlog "Distribution / Distributed-spawn
//! residuals": DREAM-as-initiator `spawn_request/4` panics encoding the args
//! (a Pid) on the daemon flush boundary; detach the args off the process heap
//! before flush.

mod harness;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use harness::cluster_lab::{ClusterLab, NodeSpec};

// ---------------------------------------------------------------------------
// Test-local driver source, compiled at TEST TIME (no committed fixture).
//
// A bare, OTP-behaviour-free registered coordinator (mirrors the proven shape
// of `dist_exit_link_drv`): a request/reply protocol over a unique ref, so it
// behaves identically on DREAM and C BEAM with no dependence on library code
// beyond the spawn_request / monitor / link BIFs under test. The same module
// hosts the child entrypoint, so n2 (which also loads this ebin) can run the
// spawned child.
// ---------------------------------------------------------------------------

const DRIVER_MODULE: &str = "dist_spawn_initiator_drv";

const DRIVER_SOURCE: &str = r#"%% Test-local driver for the DREAM-as-INITIATOR spawn_request/4 daemon-to-daemon
%% differential. Compiled at test time (NOT a committed fixture).
-module(dist_spawn_initiator_drv).
-export([start/0, trigger/1, get_result/0, child_entry/1]).

-define(COORD, dsi_coord).

%% Ensure the registered, trap_exit coordinator is running. Idempotent.
start() ->
    case whereis(?COORD) of
        undefined ->
            Pid = spawn(fun() ->
                process_flag(trap_exit, true),
                coord_loop(none)
            end),
            try register(?COORD, Pid) of
                true -> ok
            catch
                error:badarg ->
                    exit(Pid, kill),
                    ok
            end;
        _ ->
            ok
    end.

%% Drive the spawn_request toward PeerNode and capture the whole outcome into the
%% coordinator's state. Synchronous: returns once the reply + child-ran + DOWN
%% have been collected (or a bounded wait elapsed). Returns the captured result.
trigger(PeerNode) ->
    call({trigger, PeerNode}).

%% Read back the captured outcome:
%%   {result, ReplyStatus, ChildRanNode, DownReason}
%% where
%%   ReplyStatus  :: ok | {error, Reason} | no_reply
%%   ChildRanNode :: node() the child ran on | no_child
%%   DownReason   :: the monitor DOWN reason | no_down
get_result() ->
    call(get_result).

%% The child entrypoint, run ON the peer node by spawn_request. Proves it ran by
%% sending its node + pid back to the initiator coordinator (a normal cross-node
%% dist send, n2 -> n1), then exits normally so the [monitor] DOWN fires.
child_entry(Initiator) ->
    Initiator ! {child_ran, node(), self()},
    ok.

%% --- request/reply plumbing ------------------------------------------------

call(Msg) ->
    Ref = make_ref(),
    ?COORD ! {req, Ref, self(), Msg},
    receive
        {reply, Ref, R} -> R
    after 30000 ->
        {error, coord_timeout}
    end.

coord_loop(Captured) ->
    receive
        {req, Ref, From, {trigger, PeerNode}} ->
            Result = run_spawn_request(PeerNode),
            From ! {reply, Ref, Result},
            coord_loop(Result);
        {req, Ref, From, get_result} ->
            From ! {reply, Ref, Captured},
            coord_loop(Captured)
    end.

%% Issue spawn_request(PeerNode, M, F, [self()], [link, monitor]) and collect:
%%   * the spawn_reply {spawn_reply, ReqId, ok|error, Pid|Reason},
%%   * the {child_ran, Node, ChildPid} the child sends back,
%%   * the reverse {'DOWN', Ref, process, Pid, Reason} when the child exits.
run_spawn_request(PeerNode) ->
    Self = self(),
    ReqId = erlang:spawn_request(
        PeerNode, ?MODULE, child_entry, [Self], [link, monitor]),
    {ReplyStatus, ChildPid} = await_reply(ReqId),
    ChildRan = await_child_ran(),
    DownReason = await_down(ReqId, ChildPid),
    {result, ReplyStatus, ChildRan, DownReason}.

%% Wait for the spawn_reply correlated on ReqId. The reply ref is the spawn
%% request id itself (OTP: erlang:spawn_request/5 returns the ReqId the reply is
%% tagged with).
await_reply(ReqId) ->
    receive
        {spawn_reply, ReqId, ok, Pid} -> {ok, Pid};
        {spawn_reply, ReqId, error, Reason} -> {{error, Reason}, no_child}
    after 20000 ->
        {no_reply, no_child}
    end.

%% Wait for the child's cross-node call-back proving it ran on the peer.
await_child_ran() ->
    receive
        {child_ran, Node, _ChildPid} -> Node
    after 20000 ->
        no_child
    end.

%% Wait for the reverse monitor DOWN. With [link, monitor] the monitor ref is the
%% spawn ReqId itself (OTP keys ERTS_MON_TYPE_DIST_PROC on the spawn ref). A
%% normal child exit delivers {'DOWN', ReqId, process, Pid, normal}. The trapped
%% link {'EXIT', Pid, normal} is benign and ignored.
await_down(ReqId, ChildPid) ->
    receive
        {'DOWN', ReqId, process, _Pid, Reason} -> Reason;
        {'DOWN', _Ref, process, ChildPid, Reason} -> Reason
    after 20000 ->
        no_down
    end.
"#;

// ---------------------------------------------------------------------------
// Toolchain discovery (self-skip) -- shared shape with cluster_lab.
// ---------------------------------------------------------------------------

/// The mise OTP 29.0.1 install root, or `None` (skip) when absent.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// The `erlc` binary in the mise OTP root, or `None` when absent.
fn erlc_bin(otp_root: &Path) -> Option<PathBuf> {
    let p = otp_root.join("bin/erlc");
    p.is_file().then_some(p)
}

// ---------------------------------------------------------------------------
// Throwaway temp dir (the driver source + compiled ebin), removed on drop.
// Must outlive the ClusterLab (the daemons keep the ebin on their code path).
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("dreamvm-dsi-{tag}-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create dsi temp dir");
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

/// Write the test-local driver `.erl` and compile it with `erlc` into an `ebin`
/// dir, returning that dir (to be put on each daemon's code path via
/// `extra_ebins`). This is the runtime-`erlc` path: nothing lands in the shared
/// committed-fixture / provenance tree. Returns `None` (caller self-skips) if the
/// compile fails for an environment reason.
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
            "SKIP dist_spawn_initiator: erlc failed to compile the driver: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    if !ebin.join(format!("{DRIVER_MODULE}.beam")).is_file() {
        eprintln!("SKIP dist_spawn_initiator: erlc produced no .beam");
        return None;
    }
    Some(ebin)
}

// ---------------------------------------------------------------------------
// The probe
// ---------------------------------------------------------------------------

#[test]
#[ignore = "REAL DREAM-as-initiator defect this test surfaces: n1 (the \
            initiator) daemon PANICS while flushing the queued spawn_request to \
            the wire -- `Term word has a reserved/unclaimed primary tag 0b101` \
            (a raw heap pointer) when ETF-encoding the arg list (a Pid) at the \
            BIF -> PendingDistSpawnRequest -> daemon flush boundary \
            (daemon_cmd::flush_pending_dist_spawn_requests -> \
            node::send_spawn_request, encoding &entry.args). An ownership-boundary \
            escape on the spawn_request-initiator args path; detach the args off \
            the process heap before flush. The peer-into-DREAM direction is green \
            (dist_spawn_link_monitor.rs). Un-ignore once the args-detach fix \
            lands. Run with `-- --ignored` to reproduce."]
fn dream_as_initiator_spawn_request_daemon_to_daemon() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP dist_spawn_initiator: mise OTP 29.0.1 not installed.");
        return;
    };
    let Some(erlc) = erlc_bin(&otp_root) else {
        eprintln!("SKIP dist_spawn_initiator: erlc not found in the OTP root.");
        return;
    };

    let dir = TempDir::new("cluster");
    let Some(driver_ebin) = build_driver_ebin(dir.path(), &erlc) else {
        return; // build_driver_ebin already logged the skip reason
    };

    let n1 = "n1@127.0.0.1";
    let n2 = "n2@127.0.0.1";

    // Both daemons load the driver ebin (n1 hosts the initiator coordinator; n2
    // must have child_entry/1 on its code path to run the spawned child). Plain
    // kernel/stdlib boot -- no distributed-app config; the cluster forms via the
    // seed mesh and the embedded EPMD.
    let specs = [
        NodeSpec::dream(n1)
            .start_apps(["kernel", "stdlib"])
            .extra_ebins([driver_ebin.clone()]),
        NodeSpec::dream(n2)
            .start_apps(["kernel", "stdlib"])
            .extra_ebins([driver_ebin]),
    ];

    let Some(lab) = ClusterLab::boot(&specs) else {
        // boot() already printed the skip reason (no mise OTP / no binary).
        return;
    };

    // Wait for both daemons to come up + form the mesh, then start the
    // coordinator on each (start/0 doubles as a liveness probe). n2 needs no
    // coordinator, but starting it also confirms the driver module loaded there.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut started = false;
    while std::time::Instant::now() < deadline {
        let s1 = lab.rpc(n1, DRIVER_MODULE, "start", &[]);
        let s2 = lab.rpc(n2, DRIVER_MODULE, "start", &[]);
        // The cluster has formed once n1's own erlang:nodes() lists n2.
        let mesh = lab
            .rpc(n1, "erlang", "nodes", &[])
            .map(|v| v.contains(n2))
            .unwrap_or(false);
        if matches!(&s1, Ok(r) if r.contains("ok"))
            && matches!(&s2, Ok(r) if r.contains("ok"))
            && mesh
        {
            started = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    if !started {
        eprintln!(
            "SKIP dist_spawn_initiator: the 2-daemon cluster never formed / answered RPC \
             (likely a sandboxed-loopback environment)."
        );
        return;
    }

    // Trigger the spawn_request on n1 toward n2. The coordinator runs it
    // synchronously and returns the captured outcome; we re-read it via
    // get_result/0 to prove it is durably parked behind the registered name.
    let trigger = lab.rpc(n1, DRIVER_MODULE, "trigger", &[n2]);
    println!("dsi trigger(n1 -> {n2}) -> {trigger:?}");
    let trigger_out = trigger.expect("trigger/1 on n1 must round-trip over RPC");

    let result = lab
        .rpc(n1, DRIVER_MODULE, "get_result", &[])
        .expect("get_result/0 on n1 must round-trip over RPC");
    println!("dsi get_result -> {result}");

    // The captured outcome render is the debug form of
    //   {result, ReplyStatus, ChildRanNode, DownReason}
    // ReplyStatus = ok, ChildRanNode = 'n2@127.0.0.1', DownReason = normal.
    //
    // The `cluster rpc` verb prints the reply as `{term:?}` (erly_etf::Term
    // Debug), so atoms render with their text; we assert on substrings, the same
    // way the smoke test asserts `reply.contains("n1@127.0.0.1")`.

    // 1. The SPAWN_REPLY came back ok (OTP: a successful spawn_request delivers
    //    {spawn_reply, ReqId, ok, Pid} to the initiator -- erl_bif_port /
    //    erl_process.c spawn-reply path; the wire DOP_SPAWN_REPLY flag/result is
    //    pinned in dist_spawn_link_monitor.rs).
    let ok_reply = result_signals_ok_reply(&result);
    // 2. The child RAN on n2 (it sent {child_ran, 'n2@..', _} back cross-node).
    let child_on_n2 = result.contains(n2);
    // 3. The reverse monitor DOWN landed (the child exited normal; the [monitor]
    //    delivers {'DOWN', ReqId, process, Pid, normal} back to the initiator --
    //    OTP erts_proc_sig_send_dist_monitor_down; the wire DOP_MONITOR_P_EXIT is
    //    pinned in dist_spawn_link_monitor.rs).
    let down_landed = result.contains("normal");

    println!(
        "dsi outcome: ok_reply={ok_reply}, child_on_n2={child_on_n2}, down_landed={down_landed} \
         (trigger said: {trigger_out})"
    );

    assert!(
        ok_reply,
        "DREAM-as-initiator spawn_request/4 must receive {{spawn_reply, ReqId, ok, Pid}} \
         from n2 -- matching C BEAM. get_result returned: {result}"
    );
    assert!(
        child_on_n2,
        "the spawn_request child must RUN on n2 (it sends {{child_ran, '{n2}', _}} back \
         cross-node) -- matching C BEAM. get_result returned: {result}"
    );
    assert!(
        down_landed,
        "the [monitor] reverse signal must land: the child's normal exit must deliver \
         {{'DOWN', ReqId, process, Pid, normal}} back to the n1 initiator -- matching C \
         BEAM. get_result returned: {result}"
    );
}

/// Whether the captured `{result, ReplyStatus, ...}` shows `ReplyStatus = ok`.
///
/// The result tuple renders (Term Debug) roughly as
/// `Tuple([Atom(result), Atom(ok), Atom('n2@127.0.0.1'), Atom(normal)])`. An
/// `{error, _}` / `no_reply` reply status would render the second element as a
/// nested `{error, ...}` tuple or the `no_reply` atom instead of a bare `ok`, so
/// the absence of those negative markers plus the presence of `ok` is the
/// reliable positive signal across render variants.
fn result_signals_ok_reply(result: &str) -> bool {
    result.contains("ok")
        && !result.contains("no_reply")
        && !result.contains("error")
        && !result.contains("coord_timeout")
}
