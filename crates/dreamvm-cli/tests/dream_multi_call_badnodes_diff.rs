//! Differential test: `gen_server:multi_call/3,4` must TERMINATE on every node
//! argument, and `erlang:monitor(process, {Name, Node})` must classify `Node`
//! against `node()` exactly the way OTP-29 does.
//!
//! # The hang this closes
//!
//! `gen_server:multi_call/3` with the default `infinity` timeout has no timer.
//! `mc_recv/5` blocks until every request either answers or its monitor fires
//! (`lib/stdlib/src/gen_server.erl:2052`), so a monitor that never fires on an
//! undeliverable target wedges the caller forever. That is the whole safety
//! contract of `mc_send/6`: `erlang:monitor(process, {Name, Node})` either
//! raises `badarg` (node not alive -- `mc_send` then fakes a `noconnection`
//! itself) or is guaranteed to deliver a DOWN.
//!
//! DREAM broke that contract for exactly one node atom: `'nonode@nohost'` on a
//! node that IS alive. `monitor_setup` classified `'nonode@nohost'` as the
//! local node unconditionally, so `monitor(process, {live_registered_name,
//! 'nonode@nohost'})` resolved to the LOCAL live pid and no DOWN was ever
//! delivered -- while `erlang:send/3` still treated the same target as remote
//! and dropped the message. Neither a reply nor a DOWN, no timer: `multi_call`
//! hung. `global:trans/4` reaches this through `set_lock_on_nodes` ->
//! `gen_server:multi_call(Nodes, global_name_server, ...)`, which is how the
//! wedge was originally found.
//!
//! # What OTP actually does
//!
//! `erts/emulator/beam/bif.c::monitor` resolves the `{Name, Node}` form as:
//!
//! ```c
//! if (tpl[2] != am_Noname && !erts_is_this_node_alive())
//!     goto badarg;
//! dep = erts_find_or_insert_dist_entry(tpl[2]);
//! if (dep == erts_this_dist_entry)
//!     goto local_named_process;
//! ```
//!
//! `erts_this_dist_entry->sysname` is `'nonode@nohost'` only while the node is
//! NOT alive; once `net_kernel` starts it is the real name. So `'nonode@nohost'`
//! is the local node before distribution and an ordinary never-connectable
//! REMOTE node after it -- `erts_dsig_prepare` takes the NOT_CONNECTED arm and
//! `erts_proc_sig_send_monitor_down(..., am_noconnection)` fires immediately.
//! The `am_Noname` exemption in the `badarg` guard exists precisely so the
//! pre-distribution case stays local rather than raising.
//!
//! `erlang:send/3`'s `[noconnect]` option follows the same classification
//! (`bif.c::do_send` -> `SEND_NOCONNECT` -> the atom `noconnect`), so the two
//! are probed together: a VM that gets one right and the other wrong produces
//! exactly the "no reply and no DOWN" deadlock above.
//!
//! # Why the probes are comparable
//!
//! The local node name embeds the host and the OS pid, and DOWN objects carry
//! it. Every printed term goes through a recursive normalizer that rewrites the
//! live `node()` atom to `'$local'`, any pid to `'$pid'`, and any reference to
//! `'$ref'`, so the comparison is on SHAPE. `'ghost@nohost'` and
//! `'nonode@nohost'` are stable literals and print as themselves.
//!
//! Each probe runs inside a monitored child with a bounded receive, so a wedged
//! probe prints `timeout` instead of hanging the suite -- which is what makes
//! the DREAM-vs-OTP diff show the bug rather than a test-runner kill.
//!
//! Distribution runs against a private `epmd` on an ephemeral port so the suite
//! never touches the well-known 4369 and leaks no daemon.
//!
//! Skips (never fails the gate) when the mise-pinned OTP 29.0.5 is absent.

mod support;

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use support::{TempFile, executable_tempfile};

/// The `mise`-pinned OTP install root. `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.join("bin/escript").exists().then_some(root)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// A likely-free TCP port (bind-and-drop probe), used for the private epmd.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral")
        .local_addr()
        .expect("local_addr")
        .port()
}

/// A private `epmd` from the pinned OTP, killed on drop so no daemon leaks.
struct EpmdGuard {
    epmd: Child,
    port: u16,
}

impl EpmdGuard {
    fn start(otp_root: &Path) -> Self {
        let port = free_port();
        // Foreground child (NOT `-daemon`) so `kill()` reaps the real process.
        let epmd = Command::new(otp_root.join("bin/epmd"))
            .env("ERL_EPMD_PORT", port.to_string())
            .args(["-port", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn private epmd");
        std::thread::sleep(Duration::from_millis(300));
        Self { epmd, port }
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = self.epmd.kill();
        let _ = self.epmd.wait();
    }
}

/// The probe.
///
/// Phase 1 runs on a non-distributed VM, phase 2 after `net_kernel:start/1`.
/// `srv` is a hand-rolled `'$gen_call'` responder registered locally -- a LIVE
/// registered name is what makes the `{Name, 'nonode@nohost'}` monitor resolve
/// to something on the buggy path, so the hang needs it.
const PROBE_BODY: &str = r#"
    Nrm = fun Self(T) ->
        Local = node(),
        if
            is_list(T) -> [Self(X) || X <- T];
            is_tuple(T) -> list_to_tuple([Self(X) || X <- tuple_to_list(T)]);
            is_pid(T) -> '$pid';
            is_reference(T) -> '$ref';
            T =:= Local -> '$local';
            true -> T
        end
    end,
    Pr = fun(K, V) -> io:format("~s=~p~n", [K, Nrm(V)]) end,
    Iso = fun(F) ->
        Me = self(), Tag = make_ref(),
        {P, M} = spawn_monitor(fun() ->
            R = (try {ok, F()} catch C:E -> {ex, C, E} end),
            Me ! {Tag, R}
        end),
        receive
            {Tag, R} -> erlang:demonitor(M, [flush]), R;
            {'DOWN', M, process, P, Rs} -> {downexit, Rs}
        after 5000 -> erlang:demonitor(M, [flush]), exit(P, kill), timeout end
    end,
    %% A DOWN probe that reports the object and reason, or that none arrived.
    MonD = fun(Target) ->
        Iso(fun() ->
            R = monitor(process, Target),
            receive {'DOWN', R, process, O, Rsn} -> {down, O, Rsn}
            after 2500 -> {no_down, is_reference(R)} end
        end)
    end,
    MC = fun(Nodes, Name) ->
        Iso(fun() ->
            {Rep, Bad} = gen_server:multi_call(Nodes, Name, ping),
            {lists:sort(Rep), lists:sort(Bad)}
        end)
    end,

    %% ---- phase 1: not alive -------------------------------------------
    Pr("p1_alive", is_alive()),
    Pr("p1_mon_ghost", MonD({srv, 'ghost@nohost'})),
    Pr("p1_mon_nonode", MonD({srv, 'nonode@nohost'})),
    Pr("p1_mc_ghost", MC(['ghost@nohost'], srv)),
    Pr("p1_mc_nonode", MC(['nonode@nohost'], srv)),

    %% ---- become alive -------------------------------------------------
    Nm = list_to_atom("mcbadnodes" ++ os:getpid()),
    Pr("start_ok", element(1, net_kernel:start([Nm, shortnames]))),
    Pr("p2_alive", is_alive()),

    %% A live registered `'$gen_call'` responder. `gen_server:reply/2` handles
    %% the alias-tagged From that `mc_send/6` builds, so `multi_call` treats
    %% this as a real server without needing a compiled callback module.
    register(srv, spawn(fun Loop() ->
        receive {'$gen_call', From, Req} -> gen_server:reply(From, {pong, Req}), Loop()
        end
    end)),

    %% ---- phase 2: alive -----------------------------------------------
    %% `'nonode@nohost'` is now a REMOTE node that can never connect, even
    %% though a process with that registered name is alive locally.
    Pr("p2_mon_ghost", MonD({srv, 'ghost@nohost'})),
    Pr("p2_mon_nonode_live", MonD({srv, 'nonode@nohost'})),
    Pr("p2_mon_nonode_unreg", MonD({nosuch, 'nonode@nohost'})),
    %% The genuine local node still resolves locally: a live name yields no
    %% DOWN, an unregistered one an immediate `noproc` against `{Name, node()}`.
    Pr("p2_mon_local_live", MonD({srv, node()})),
    Pr("p2_mon_local_unreg", MonD({nosuch, node()})),

    %% `erlang:monitor_node/2` classifies the node the same way: a self-monitor
    %% is the benign `true` no-op, any other node gets an immediate `nodedown`.
    Pr("p2_mnode_nonode",
       Iso(fun() ->
           R = erlang:monitor_node('nonode@nohost', true),
           receive {nodedown, N} -> {R, nodedown, N} after 1500 -> {R, no_nodedown} end
       end)),
    Pr("p2_mnode_ghost",
       Iso(fun() ->
           R = erlang:monitor_node('ghost@nohost', true),
           receive {nodedown, N} -> {R, nodedown, N} after 1500 -> {R, no_nodedown} end
       end)),
    Pr("p2_mnode_local",
       Iso(fun() ->
           R = erlang:monitor_node(node(), true),
           receive {nodedown, N} -> {R, nodedown, N} after 1000 -> {R, no_nodedown} end
       end)),

    %% `erlang:send/3 [noconnect]` classifies the node the same way.
    Pr("p2_send_noconnect_nonode",
       Iso(fun() -> erlang:send({srv, 'nonode@nohost'}, hi, [noconnect]) end)),
    Pr("p2_send_noconnect_ghost",
       Iso(fun() -> erlang:send({srv, 'ghost@nohost'}, hi, [noconnect]) end)),
    Pr("p2_send_noconnect_local",
       Iso(fun() -> erlang:send({srv, node()}, hi, [noconnect]) end)),

    %% ---- the multi_call contract, default `infinity` timeout ----------
    Pr("p2_mc_ghost", MC(['ghost@nohost'], srv)),
    Pr("p2_mc_nonode", MC(['nonode@nohost'], srv)),
    Pr("p2_mc_local", MC([node()], srv)),
    Pr("p2_mc_mixed", MC(['ghost@nohost', 'nonode@nohost', node()], srv)),
    %% ... and with an explicit timeout, which must not be what rescues it.
    Pr("p2_mc_nonode_tmo",
       Iso(fun() ->
           {Rep, Bad} = gen_server:multi_call(['nonode@nohost'], srv, ping, 2000),
           {lists:sort(Rep), lists:sort(Bad)}
       end)),

    %% ---- global:trans, the original wedge -----------------------------
    Pr("p2_trans_nonode",
       Iso(fun() -> global:trans({mcprobe, self()}, fun() -> inside end,
                                 ['nonode@nohost'], 1) end)),
    Pr("p2_trans_ghost",
       Iso(fun() -> global:trans({mcprobe, self()}, fun() -> inside end,
                                 ['ghost@nohost'], 1) end)),
    halt(0).
"#;

fn write_probe_escript() -> TempFile {
    let src = format!(
        "#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{}\n",
        PROBE_BODY
    );
    executable_tempfile("multi-call-badnodes", ".escript", src)
}

/// Keep only the `key=value` probe lines, in order.
fn probe_lines(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        let t = line.trim();
        if let Some((key, _)) = t.split_once('=')
            && !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            out.push_str(t);
            out.push('\n');
        }
    }
    out
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn probe");
    probe_lines(&String::from_utf8_lossy(&out.stdout))
}

#[test]
fn multi_call_terminates_and_monitor_classifies_nodes_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let script = write_probe_escript();

    let epmd = EpmdGuard::start(&otp_root);
    let otp = run(Command::new(otp_root.join("bin/escript"))
        .arg(&script)
        .env("ERL_EPMD_PORT", epmd.port.to_string()));
    drop(epmd);

    // Oracle sanity: if OTP itself does not exhibit these, the probe is not
    // measuring what the module comment claims.
    for expected in [
        // Pre-distribution `'nonode@nohost'` IS the local node.
        "p1_mon_nonode={ok,{down,{srv,'$local'},noproc}}",
        // Post-distribution it is an unconnectable remote one.
        "p2_mon_nonode_live={ok,{down,{srv,nonode@nohost},noconnection}}",
        "p2_mon_nonode_unreg={ok,{down,{nosuch,nonode@nohost},noconnection}}",
        "p2_send_noconnect_nonode={ok,noconnect}",
        "p2_mnode_nonode={ok,{true,nodedown,nonode@nohost}}",
        "p2_mnode_local={ok,{true,no_nodedown}}",
        // The contract that keeps `mc_recv/5` from blocking forever.
        "p2_mc_nonode={ok,{[],[nonode@nohost]}}",
        "p2_mc_ghost={ok,{[],[ghost@nohost]}}",
        "p2_trans_nonode={ok,inside}",
        // ... while the real local node still answers.
        "p2_mc_local={ok,{[{'$local',{pong,ping}}],[]}}",
        "p2_mon_local_live={ok,{no_down,true}}",
        "p2_mon_local_unreg={ok,{down,{nosuch,'$local'},noproc}}",
    ] {
        assert!(
            otp.contains(expected),
            "OTP sanity: expected {expected}; got:\n{otp}"
        );
    }
    assert!(
        !otp.contains("timeout"),
        "OTP sanity: no probe may wedge on the oracle; got:\n{otp}"
    );

    let epmd = EpmdGuard::start(&otp_root);
    let dream = run(Command::new(dream_bin())
        .arg("escript")
        .arg(&script)
        .env("ERL_EPMD_PORT", epmd.port.to_string())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off"));
    drop(epmd);

    assert_eq!(
        dream, otp,
        "DREAM's multi_call / remote-name-monitor node classification diverged \
         from OTP-29.\n--- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
