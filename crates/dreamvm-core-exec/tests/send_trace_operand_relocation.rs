//! A collecting send trace must not hand the send a stale heap coordinate.
//!
//! `erlang:send/2` / the `send` opcode pass the message operand through the
//! send-trace helper before publishing it. Inside that helper the match-spec
//! argument list allocates on the sender's young heap, and when the nursery
//! is exhausted the send-trace path collects and relocates the live message
//! while the send is in flight. The GC collector rewrites saved-word slots
//! and registers, never caller locals, so every send path must read the
//! relocated operand after the traced call. The published send result, the
//! held self-send and the detached copy all keep the live list; once the
//! post-collection cycles recycle the abandoned nursery, a stale operand no
//! longer reads as the original list.

#![forbid(unsafe_code)]
#![allow(missing_docs)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use dreamvm_core_actor::io_port_driver::PortCmdResult;
use dreamvm_core_actor::port_trace::PortTraceSink;
use dreamvm_core_actor::{CoreSubsystemHooks, DetachedTerm};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::sim_cluster_multi::MultiNodeSimCluster;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_test::toolchain::output_bounded;

const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");

const PROBE_SRC: &str = r#"-module(sim_send_trace_reloc).
-export([run/1]).

run(Traced) ->
    case Traced of
        true ->
            Tracer = spawn(fun tracer/0),
            _ = erlang:trace(self(), true, [{tracer, Tracer}, send]),
            _ = erlang:trace_pattern(send, [{'_', [], []}], []);
        false ->
            ok
    end,
    Msg = fill(40),
    Echo = spawn(fun echo/0),
    loop(4000, Echo, Msg).

loop(0, _, _) -> done;
loop(N, Echo, Msg) ->
    R1 = self() ! Msg,
    40 = erlang:length(R1),
    receive M -> 40 = erlang:length(M) end,
    R2 = Echo ! Msg,
    40 = erlang:length(R2),
    loop(N - 1, Echo, Msg).

echo() ->
    receive _ -> echo() end.

tracer() ->
    receive _ -> tracer() end.

fill(0) -> [];
fill(N) -> [N | fill(N - 1)].
"#;

fn scratch() -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("dreamvm_send_trace_reloc_{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn compile(dir: &Path, src: &str, module: &str) {
    let erl_path = dir.join(format!("{module}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .args(["exec", "--", "erlc", "+deterministic"])
            .arg("-o")
            .arg(dir)
            .arg(&erl_path)
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(3),
    );
    assert!(output.status.success(), "{output:?}");
}

fn otp(dir: &Path, eval: &str) -> String {
    let output = output_bounded(
        Command::new("mise")
            .current_dir(CRATE_DIR)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args([
                "exec",
                "--",
                "bash",
                "-c",
                "cd \"$1\" && exec erl +S 2 -noshell -pa . -eval \"$2\"",
                "erl",
            ])
            .arg(dir)
            .arg(eval),
        Duration::from_secs(20),
    );
    assert!(
        output.status.success(),
        "the pinned OTP oracle must run the probe: {output:?}"
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn traced_send_keeps_the_live_operand_across_collecting_trace_work() {
    let dir = scratch();
    compile(&dir, PROBE_SRC, "sim_send_trace_reloc");
    let bytes = std::fs::read(dir.join("sim_send_trace_reloc.beam")).unwrap();

    let oracle = otp(
        &dir,
        "io:format(\"~p~n\", [sim_send_trace_reloc:run(false)]), halt(0).",
    );
    assert_eq!(oracle, "done", "the pinned OTP oracle returns done");

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim = SimCluster::with_code_and_atoms(
        1,
        42,
        Arc::new(dreamvm_core_code::CodeServer::new()),
        Arc::clone(&atoms),
    );
    let module = load_beam_module(&bytes, &atoms).unwrap();
    sim.load_beam_module(module, 4000, 400_000).unwrap();

    let pid = sim.spawn_beam_mfa(
        "sim_send_trace_reloc",
        "run",
        &[DetachedTerm::immediate(RawWord::atom(atoms.intern("true")))],
    );
    sim.set_target_actor(Some(pid));
    sim.run_until_quiescent(4000, 2_000_000);

    let record = sim.completed_record(pid).expect("the probe must finish");
    let done = RawWord::atom(atoms.intern("done"));
    assert!(
        matches!(record.normal_return, Some(DetachedTerm::Immediate(w)) if w == done),
        "every traced send must keep the live operand: {record:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

const REMOTE_AND_PORT_PROBE_SRC: &str = r#"-module(sim_send_trace_remote_port).
-export([run_remote/1, remote_echo/0, run_port/1]).

run_remote(PeerNode) ->
    Tracer = spawn(fun tracer/0),
    _ = erlang:trace(self(), true, [{tracer, Tracer}, send]),
    _ = erlang:trace_pattern(send, [{'_', [], []}], []),
    {echo, PeerNode} ! {hello, self()},
    RemotePid = receive {echo_pid, P} -> P end,
    Msg = fill(40),
    ok = remote_loop(300, PeerNode, RemotePid, Msg),
    RemotePid ! {done, self()},
    receive {received_count, N} -> N end.

remote_loop(0, _, _, _) -> ok;
remote_loop(N, PeerNode, RemotePid, Msg) ->
    %% Allocate a fresh boxed `{echo, PeerNode}` tuple on young heap every turn
    %% so GC inside `emit_send_trace` relocates both `dst` and `msg`.
    RegDst = {echo, PeerNode},
    R1 = RegDst ! {payload, Msg},
    {payload, L1} = R1,
    40 = erlang:length(L1),
    R2 = RemotePid ! {payload, Msg},
    {payload, L2} = R2,
    40 = erlang:length(L2),
    remote_loop(N - 1, PeerNode, RemotePid, Msg).

remote_echo() ->
    remote_echo_loop(0).

remote_echo_loop(Count) ->
    receive
        {hello, From} ->
            From ! {echo_pid, self()},
            remote_echo_loop(Count);
        {payload, Msg} ->
            40 = erlang:length(Msg),
            remote_echo_loop(Count + 1);
        {done, From} ->
            From ! {received_count, Count}
    end.

run_port(Port) ->
    Tracer = spawn(fun tracer/0),
    _ = erlang:trace(self(), true, [{tracer, Tracer}, send]),
    _ = erlang:trace_pattern(send, [{'_', [], []}], []),
    Payload = fill(40),
    port_loop(400, Port, Payload).

port_loop(0, _, _) -> done;
port_loop(N, Port, Payload) ->
    Cmd = {self(), {command, Payload}},
    R = Port ! Cmd,
    {_, {command, L}} = R,
    40 = erlang:length(L),
    port_loop(N - 1, Port, Payload).

tracer() ->
    receive _ -> tracer() end.

fill(0) -> [];
fill(N) -> [N | fill(N - 1)].
"#;

struct CountingPortHook {
    port: RawWord,
    owner: Mutex<RawWord>,
    commands: AtomicUsize,
}

impl CoreSubsystemHooks for CountingPortHook {
    fn port_connected_owner(&self, port: RawWord) -> Option<RawWord> {
        (port == self.port).then(|| *self.owner.lock().unwrap())
    }

    fn port_command(
        &self,
        port: RawWord,
        _caller_pid: RawWord,
        data: Option<&[u8]>,
        _flags: u32,
        _traces: &mut dyn PortTraceSink,
    ) -> Result<PortCmdResult, u32> {
        if port != self.port {
            return Err(dreamvm_core_word::ATOM_BADARG);
        }
        let bytes = data.ok_or(dreamvm_core_word::ATOM_BADARG)?;
        assert_eq!(bytes.len(), 40, "port command payload must stay intact");
        self.commands.fetch_add(1, Ordering::Relaxed);
        Ok(PortCmdResult::SyncOk)
    }
}

#[test]
fn traced_remote_and_port_sends_keep_live_operands_across_collecting_trace() {
    let dir = scratch();
    compile(
        &dir,
        REMOTE_AND_PORT_PROBE_SRC,
        "sim_send_trace_remote_port",
    );
    let bytes = std::fs::read(dir.join("sim_send_trace_remote_port.beam")).unwrap();

    // 1. Remote `{RegName, Node}` and external PID sends under collecting send trace.
    let mut cluster = MultiNodeSimCluster::new(&["node_a@sim", "node_b@sim"], 1, 0x5E4D);
    cluster.load_beam_on_all_nodes(&bytes).unwrap();
    let echo_pid =
        cluster.nodes[1].spawn_beam_mfa("sim_send_trace_remote_port", "remote_echo", &[]);
    let echo_name = cluster.nodes[1].atoms.intern("echo");
    assert!(cluster.nodes[1].dir.register_name(echo_name, echo_pid));

    let peer_atom = cluster.nodes[0].atoms.intern("node_b@sim");
    let sender_pid = cluster.nodes[0].spawn_beam_mfa(
        "sim_send_trace_remote_port",
        "run_remote",
        &[DetachedTerm::immediate(RawWord::atom(peer_atom))],
    );
    cluster.run_until_quiescent(4000, 2_000_000);
    let rec = cluster.nodes[0]
        .completed_record(sender_pid)
        .expect("remote traced-send probe must finish");
    assert!(
        matches!(rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::small(600)),
        "all 600 remote traced sends (300 reg + 300 ext pid) must arrive intact: {rec:?}"
    );

    // 2. Port send (`send_to_port_or_badsig`) under collecting send trace.
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim = SimCluster::with_code_and_atoms(
        1,
        42,
        Arc::new(dreamvm_core_code::CodeServer::new()),
        Arc::clone(&atoms),
    );
    let port = RawWord::port(1, 0);
    let hook = Arc::new(CountingPortHook {
        port,
        owner: Mutex::new(RawWord::NIL),
        commands: AtomicUsize::new(0),
    });
    sim.dir
        .set_subsystems(Some(Arc::clone(&hook) as Arc<dyn CoreSubsystemHooks>));
    let module = load_beam_module(&bytes, &atoms).unwrap();
    sim.load_beam_module(module, 4000, 400_000).unwrap();
    let port_sender = sim.spawn_beam_mfa(
        "sim_send_trace_remote_port",
        "run_port",
        &[DetachedTerm::immediate(port)],
    );
    *hook.owner.lock().unwrap() = port_sender;
    sim.set_target_actor(Some(port_sender));
    sim.run_until_quiescent(4000, 2_000_000);

    let port_rec = sim
        .completed_record(port_sender)
        .expect("port traced-send probe must finish");
    let done = RawWord::atom(atoms.intern("done"));
    assert!(
        matches!(port_rec.normal_return, Some(DetachedTerm::Immediate(w)) if w == done),
        "port traced sends must complete without badsig: {port_rec:?}"
    );
    assert_eq!(hook.commands.load(Ordering::Relaxed), 400);

    let _ = std::fs::remove_dir_all(&dir);
}

const SEQ_AND_SEND_PROBE_SRC: &str = r#"-module(sim_send_and_seq_trace_reloc).
-export([run/0]).

run() ->
    Tracer = spawn(fun tracer/0),
    SeqTracer = spawn(fun() -> seq_tracer(0) end),
    _ = erlang:system_flag(sequential_tracer, SeqTracer),
    _ = erlang:trace(self(), true, [{tracer, Tracer}, send]),
    _ = erlang:trace_pattern(send, [{'_', [], [{message, [1, 2, 3, 4, 5, 6, 7, 8]}]}], []),
    _ = erlang:seq_trace(label, 7),
    _ = erlang:seq_trace(send, true),
    Echo = spawn(fun echo/0),
    Base = fill(40),
    ok = loop(2000, Echo, Base),
    _ = erlang:seq_trace(send, false),
    _ = erlang:trace(self(), false, [send]),
    SeqTracer ! {done, self()},
    receive {seq_count, Count} -> Count end.

loop(0, _, _) ->
    ok;
loop(N, Echo, Base) ->
    %% Fresh young-heap alias ref and message tuple on every turn; the
    %% repeated trace-match-spec allocations exhaust the nursery inside
    %% `emit_send_trace` and trigger GC, relocating both `dst` and `msg`
    %% before `prepare_seq_send` detaches the sequential trace event.
    Alias = erlang:alias(),
    Msg = {tag, Base},
    R1 = Alias ! Msg,
    {tag, L1} = R1,
    40 = erlang:length(L1),
    receive {tag, M1} -> 40 = erlang:length(M1) end,
    true = erlang:unalias(Alias),
    Msg2 = {tag, Base},
    R2 = Echo ! Msg2,
    {tag, L2} = R2,
    40 = erlang:length(L2),
    loop(N - 1, Echo, Base).

echo() ->
    receive _ -> echo() end.

tracer() ->
    receive _ -> tracer() end.

seq_tracer(Count) ->
    receive
        {seq_trace, 7, {send, _, From, Dst, {tag, L}}} ->
            true = is_pid(From),
            true = is_pid(Dst),
            40 = erlang:length(L),
            seq_tracer(Count + 1);
        {done, From} ->
            From ! {seq_count, Count}
    end.

fill(0) -> [];
fill(N) -> [N | fill(N - 1)].
"#;

#[test]
fn traced_send_with_seq_trace_keeps_relocated_operands_across_gc() {
    let dir = scratch();
    compile(&dir, SEQ_AND_SEND_PROBE_SRC, "sim_send_and_seq_trace_reloc");
    let bytes = std::fs::read(dir.join("sim_send_and_seq_trace_reloc.beam")).unwrap();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut sim = SimCluster::with_code_and_atoms(
        1,
        42,
        Arc::new(dreamvm_core_code::CodeServer::new()),
        Arc::clone(&atoms),
    );
    let module = load_beam_module(&bytes, &atoms).unwrap();
    sim.load_beam_module(module, 4000, 400_000).unwrap();

    let pid = sim.spawn_beam_mfa("sim_send_and_seq_trace_reloc", "run", &[]);
    sim.set_target_actor(Some(pid));
    sim.run_until_quiescent(4000, 2_000_000);

    let record = sim.completed_record(pid).expect("the probe must finish");
    assert!(
        matches!(record.normal_return, Some(DetachedTerm::Immediate(w)) if w == RawWord::small(4000)),
        "all 4000 combined send+seq_trace sends must deliver intact seq_trace events: {record:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
