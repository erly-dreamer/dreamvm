//! Spawn replies, sequential tracing of spawns, and the options of spawns, monitors and
//! node monitors: `spawn_options_probe` returns the same terms on the pinned OTP and on
//! both DREAM schedulers.

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

use dreamvm_core_actor::{
    CoreSubsystemHooks, DetachedTerm, MaxHeapRequest, MaxHeapSize, MonitorEntry, NewProcess,
    PendingSpawn, PendingSpawnReply, PidSlotDirectory, SignalEnvelope, SpawnHeapRequest,
    SpawnMemOpts, SpawnReplyMode, SpawnTarget,
};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::sim_cluster_multi::erlang_text;
use dreamvm_core_exec::{CompletedActorRecord, MultiSchedulerPool, SimCluster};
use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_word::{ATOM_NORMAL, AtomTable, RawWord};
use dreamvm_test_toolchain::{OtpInstallation, output_bounded};

const PROBE: &str = "spawn_options_probe";
const WAIT: Duration = Duration::from_secs(20);

const SCENARIOS: [&str; 12] = [
    "replies",
    "seq_spawns",
    "seq_requests",
    "seq_order",
    "seq_child_order",
    "seq_refusal",
    "bad_options",
    "spawn_monitors",
    "named_port_monitors",
    "process_settings",
    "system_max_heap",
    "node_monitors",
];

/// Reads DREAM's answers and prints those OTP's differ from.
const COMPARE: &str = "
    {ok, Answers} = file:consult(\"dream.terms\"),
    Wrong = [{Scenario, Scheduler, {dream, Dream}, {otp, Otp}}
             || {Scenario, Runs} <- Answers,
                Otp <- [spawn_options_probe:run(Scenario)],
                {Scheduler, Dream} <- Runs, Dream =/= Otp],
    [io:format(\"~0p~n\", [W]) || W <- Wrong],
    halt(length(Wrong)).";

fn returned(record: Option<CompletedActorRecord>, atoms: &AtomTable) -> String {
    let record = record.expect("the scenario ends");
    let returned = record.normal_return.unwrap_or_else(|| {
        panic!("{}", erlang_text(&record.exit_reason, atoms));
    });
    erlang_text(&returned, atoms)
}

fn otp() -> OtpInstallation {
    let otp = OtpInstallation::discover().expect("discover pinned OTP");
    otp.require_canonical_beam().expect("canonical C BEAM");
    otp
}

/// Compiles the probe into `dir`.
fn compile_probe(dir: &Path) {
    let source = dir.join(format!("{PROBE}.erl"));
    std::fs::write(&source, include_str!("spawn_options_probe.erl")).expect("write source");
    let output = output_bounded(
        Command::new(otp().executable("erlc").expect("erlc"))
            .env("ERL_CRASH_DUMP", "/dev/null")
            .arg("-o")
            .args([dir, &source]),
        WAIT,
    );
    assert!(output.status.success(), "{output:?}");
}

/// The probe compiled into `dir` and the preloaded modules it calls.
fn probe_code(dir: &Path, atoms: &AtomTable) -> Arc<CodeServer> {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let erts = otp().app_ebin("erts").expect("erts");
    let mut code = CodeServer::new();
    for file in [
        erts.join("erlang.beam"),
        erts.join("erts_internal.beam"),
        dir.join(format!("{PROBE}.beam")),
    ] {
        let bytes = std::fs::read(file).expect("read beam");
        code.register_module(load_beam_module(&bytes, atoms).expect("load"));
    }
    Arc::new(code)
}

#[test]
fn spawn_and_monitor_options_match_otp() {
    let dir = tempfile::tempdir().expect("create directory");
    compile_probe(dir.path());
    let code = |atoms: &AtomTable| probe_code(dir.path(), atoms);
    let mut answers = String::new();
    for scenario in SCENARIOS {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let args = [DetachedTerm::immediate(RawWord::atom(
            atoms.intern(scenario),
        ))];
        let mut sim = SimCluster::with_code_and_atoms(2, 7, code(&atoms), Arc::clone(&atoms));
        let pid = sim.spawn_beam_mfa(PROBE, "run", &args);
        sim.run_until_quiescent(2_000, 1_000_000);
        let on_sim = returned(sim.completed_record(pid), &atoms);

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let args = [DetachedTerm::immediate(RawWord::atom(
            atoms.intern(scenario),
        ))];
        let pool = MultiSchedulerPool::new(4, code(&atoms), Arc::clone(&atoms), 400);
        let pid = pool.spawn_beam_mfa(PROBE, "run", &args);
        assert!(pool.wait_for_target_or_halt(pid, WAIT), "{scenario}");
        let on_pool = returned(pool.completed_record(pid), &atoms);

        writeln!(
            answers,
            "{{{scenario}, [{{sim, {on_sim}}},\n{{pool, {on_pool}}}]}}."
        )
        .expect("write to a string");
    }
    std::fs::write(dir.path().join("dream.terms"), answers).expect("write answers");
    let output = output_bounded(
        Command::new(otp().executable("erl").expect("erl"))
            .current_dir(dir.path())
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args(["-kernel", "logger_level", "none", "+S", "4", "-noshell"])
            .args(["-pa", ".", "-eval", COMPARE]),
        WAIT,
    );
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Ports that close as soon as they are monitored.
struct ClosingPorts(Weak<PidSlotDirectory>);

impl CoreSubsystemHooks for ClosingPorts {
    fn monitor_port(&self, port: RawWord, watcher: RawWord, monitor_ref: u64, name: u32) -> bool {
        let reason = DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL));
        self.0.upgrade().is_some_and(|dir| {
            let down = SignalEnvelope::Down {
                monitor_ref,
                dead_pid: port,
                named_target_atom: name,
                reason,
            };
            dir.send_signal(watcher, down)
        })
    }
}

#[test]
fn a_live_port_monitor_keeps_its_tag_and_priority() {
    let dir = tempfile::tempdir().expect("create directory");
    compile_probe(dir.path());
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let code = probe_code(dir.path(), &atoms);
    let mut sim = SimCluster::with_code_and_atoms(1, 7, code, Arc::clone(&atoms));
    sim.dir
        .set_subsystems(Some(Arc::new(ClosingPorts(Arc::downgrade(&sim.dir)))));
    let port = DetachedTerm::immediate(RawWord::port(5, 0));
    let pid = sim.spawn_beam_mfa(PROBE, "live_port_monitor", &[port]);
    sim.run_until_quiescent(2_000, 1_000);
    assert_eq!(
        returned(sim.completed_record(pid), &atoms),
        "[{{my,tag},normal},waiting]"
    );
}

/// Ports that stay open.
struct OpenPorts;

impl CoreSubsystemHooks for OpenPorts {
    fn monitor_port(&self, _: RawWord, _: RawWord, _: u64, _: u32) -> bool {
        true
    }
}

/// OTP gives the same answers for a port it opened itself.
#[test]
fn a_live_port_monitor_can_be_an_alias() {
    let dir = tempfile::tempdir().expect("create directory");
    compile_probe(dir.path());
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let code = probe_code(dir.path(), &atoms);
    let mut sim = SimCluster::with_code_and_atoms(1, 7, code, Arc::clone(&atoms));
    sim.dir.set_subsystems(Some(Arc::new(OpenPorts)));
    for (alias, expected) in [
        ("explicit_unalias", "{[true,true],true,true,true}"),
        ("demonitor", "{[true,true],true,false,false}"),
        ("reply_demonitor", "{[true,false],false,false,false}"),
    ] {
        let port = DetachedTerm::immediate(RawWord::port(5, 0));
        let alias_atom = DetachedTerm::immediate(RawWord::atom(atoms.intern(alias)));
        let pid = sim.spawn_beam_mfa(PROBE, "live_port_alias", &[port, alias_atom]);
        sim.run_until_quiescent(2_000, 1_000);
        assert_eq!(
            returned(sim.completed_record(pid), &atoms),
            expected,
            "{alias}"
        );
    }
}

/// The heap options of a spawn another node requested follow this node's settings.
#[test]
fn a_remote_spawn_takes_this_nodes_heap_settings() {
    let pool = MultiSchedulerPool::new(
        1,
        Arc::new(CodeServer::new()),
        Arc::new(AtomTable::with_bootstrap()),
        400,
    );
    let system = MaxHeapSize {
        size: 5_000,
        kill: false,
        ..MaxHeapSize::DEFAULT
    };
    let code = pool.latest_code_server();
    code.max_heap_size.store(system.pack(), Ordering::Release);
    let resolve = |min_heap_size, max_heap: Option<MaxHeapRequest>| {
        pool.dir.resolve_spawn_heap(SpawnHeapRequest {
            min_heap_size,
            max_heap,
        })
    };
    let heap = resolve(Some(1_000), None).expect("fits");
    assert_eq!((heap.young_cap, heap.min_heap_size), (1_598, 1_598));
    assert_eq!(heap.max_heap, system);
    assert_eq!(resolve(Some(10_000), None), None);
    let own = MaxHeapRequest {
        size: 20_000,
        error_logger: Some(false),
        ..MaxHeapRequest::default()
    };
    let heap = resolve(Some(10_000), Some(own)).expect("fits its own limit");
    assert_eq!(
        heap.max_heap,
        MaxHeapSize {
            size: 20_000,
            error_logger: false,
            ..system
        }
    );
}

/// A spawn another node requested is answered before its child runs, and before the
/// signals of a child that cannot start.
#[test]
fn a_pending_spawn_answers_before_its_child_signals() {
    let dir = tempfile::tempdir().expect("create directory");
    compile_probe(dir.path());
    let start = |can_start: bool, reply_mode| {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let code = probe_code(dir.path(), &atoms);
        let mut sim = SimCluster::with_code_and_atoms(2, 7, code, Arc::clone(&atoms));
        let new = NewProcess::default();
        let (_, requester, _) = sim.dir.try_reserve_pid(Some(1), &new).expect("requester");
        let (_, child, slot_idx) = sim.dir.try_reserve_pid(Some(0), &new).expect("child");
        let tag = RawWord::atom(atoms.intern("mine"));
        let target = if can_start {
            SpawnTarget::BeamMfa {
                mod_atom: atoms.intern(PROBE),
                fun_atom: atoms.intern("idle"),
                args: DetachedTerm::immediate(RawWord::nil()),
                arity: 0,
            }
        } else {
            // An `on_load` image that is gone by now.
            SpawnTarget::BeamOnLoad {
                mod_id: u32::MAX,
                entry_pc: 0,
                mod_atom: atoms.intern(PROBE),
            }
        };
        sim.dir.shards[0].enqueue_spawn(PendingSpawn {
            pid: child,
            slot_idx,
            target,
            initial_link: Some(requester),
            initial_remote_link: None,
            initial_monitor: Some(MonitorEntry::pid(9, requester)),
            young_cap: 233,
            old_cap: 0,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: Some(PendingSpawnReply {
                requester_pid: requester,
                reply_tag: DetachedTerm::immediate(tag),
                req_ref_id: 9,
                reply_mode,
                reply_seq_token: None,
            }),
        });
        sim.shards[0].drain_spawns_and_signals();
        let mut signals = Vec::new_in(OriginAlloc::new());
        sim.dir
            .slot_for_pid(requester)
            .expect("requester")
            .drain_into(&mut signals);
        signals
            .iter()
            .map(|signal| match signal {
                SignalEnvelope::Message { from, payload } => {
                    let reply = erlang_text(payload, &atoms);
                    assert!(*from == child && reply.starts_with("{mine,"), "{reply}");
                    "reply"
                }
                SignalEnvelope::Exit { .. } => "exit",
                SignalEnvelope::Down { .. } => "down",
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(start(true, SpawnReplyMode::Yes), ["reply"]);
    assert!(start(true, SpawnReplyMode::ErrorOnly).is_empty());
    assert_eq!(
        start(false, SpawnReplyMode::SuccessOnly),
        ["reply", "exit", "down"]
    );
    assert_eq!(start(false, SpawnReplyMode::No), ["exit", "down"]);
}
