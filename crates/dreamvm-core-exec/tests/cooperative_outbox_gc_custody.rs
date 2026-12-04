//! A pending cooperative send must survive collections inside its own turn.
//!
//! The cooperative [`SchedulerRuntime`] drain delivers `InterpTurnEnv` outbox
//! payloads after the turn, and `ActorTable::send_direct` reads a distinct
//! receiver's copy from the sender's heap. The sending turn can collect
//! several times between the send and the drain, so the collector must treat
//! pending outbox payloads as roots; otherwise the payload coordinate points
//! into nursery space the later allocations of the same turn overwrite.

#![forbid(unsafe_code)]
#![allow(missing_docs)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use dreamvm_core_actor::{ActorStatus, ExecutionHome};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::runtime::{SchedulerRuntime, SimDriver};
use dreamvm_core_word::RawWord;
use dreamvm_test_toolchain::output_bounded;

const MODULE: &str = "coop_outbox_gc_custody";
const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");

const PROBE_SRC: &str = r#"-module(coop_outbox_gc_custody).
-export([run/1, echo/0]).

%% The message dies after the send and the 128-word nursery forces repeated
%% minor GCs inside the same turn, long before the drain at the turn boundary.
%% The echo answers whether the drained payload still equals the original
%% list, so relocated coordinates and garbage heads both fail the probe.
run(Echo) ->
    Msg = fill(40),
    Echo ! Msg,
    Junk = churn(6000),
    6000 = erlang:length(Junk),
    Echo ! {check, self()},
    receive {check, Match} -> Match end.

echo() ->
    receive M -> echo_loop(M) end.

echo_loop(M) ->
    receive
        {check, From} -> From ! {check, M =:= fill(40)}, echo_loop(M)
    end.

fill(0) -> [];
fill(N) -> [N | fill(N - 1)].

churn(0) -> [];
churn(N) -> [N | churn(N - 1)].
"#;

fn scratch() -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("dreamvm_coop_outbox_gc_{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn probe() -> &'static [u8] {
    static PROBE: OnceLock<Vec<u8>> = OnceLock::new();
    PROBE.get_or_init(|| {
        let dir = scratch();
        let erl_path = dir.join(format!("{MODULE}.erl"));
        std::fs::write(&erl_path, PROBE_SRC).unwrap();
        let output = output_bounded(
            Command::new("mise")
                .current_dir(CRATE_DIR)
                .args(["exec", "--", "erlc", "+deterministic"])
                .arg("-o")
                .arg(&dir)
                .arg(&erl_path)
                .env("ERL_CRASH_DUMP", "/dev/null"),
            Duration::from_secs(3),
        );
        assert!(output.status.success(), "{output:?}");
        std::fs::read(dir.join(format!("{MODULE}.beam"))).unwrap()
    })
}

/// Registers the probe module and enters `name/arity` on a freshly spawned
/// actor that already carries `arg0` in `X0`.
fn enter(
    runtime: &mut SchedulerRuntime<SimDriver>,
    arg0: RawWord,
    name: &str,
    arity: u8,
    young_cap: usize,
    old_cap: usize,
) -> RawWord {
    let module = runtime
        .code_server
        .register_module(load_beam_module(probe(), &runtime.atoms).unwrap());
    let pid = runtime.spawn_beam(module, arg0, young_cap, old_cap);
    let (module_id, pc) = runtime
        .code_server
        .resolve_export(
            runtime.atoms.intern(MODULE),
            runtime.atoms.intern(name),
            arity,
        )
        .unwrap_or_else(|| panic!("{name}/{arity} must be exported"));
    let actor = runtime.actors.get_mut(pid).unwrap();
    actor.hot.pc = pc;
    let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
        unreachable!("probe actor must be a BEAM actor")
    };
    beam.active_mod_id = module_id;
    pid
}

#[test]
fn pending_cooperative_send_survives_gc_inside_its_own_turn() {
    let mut runtime = SchedulerRuntime::new(SimDriver::new(0, false));
    let echo_pid = enter(&mut runtime, RawWord::NIL, "echo", 0, 512, 4096);
    // The 128-word nursery forces repeated minor GCs inside the sending turn,
    // well before the outbox drain at the turn boundary.
    let sender_pid = enter(&mut runtime, echo_pid, "run", 1, 128, 4096);

    // One turn spans the send and every collection: the 1M budget keeps the
    // sender running through the churn instead of yielding and draining first.
    runtime.run_until_quiescent(1_000_000, 200_000);

    let sender = runtime.actors.get(sender_pid).unwrap();
    assert_eq!(
        sender.status(),
        ActorStatus::Completed,
        "the echo reply must arrive with the sent list intact"
    );
    assert_eq!(
        sender.reg(0),
        RawWord::atom(dreamvm_core_word::ATOM_TRUE),
        "the drained payload must still equal the 40-cell list the sender sent"
    );
}


