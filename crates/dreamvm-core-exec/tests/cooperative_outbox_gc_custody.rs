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

use dreamvm_core_actor::{ActorStatus, ExecutionHome};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::runtime::{SchedulerRuntime, SimDriver};
use dreamvm_core_word::RawWord;

const MODULE: &str = "coop_outbox_gc_custody";

/// Committed fixture compiled from `sources/coop_outbox_gc_custody.erl` with
/// the pinned OTP (regenerate via `cargo xtask gen-fixtures`).
const PROBE_BEAM: &[u8] = include_bytes!("../fixtures/coop_outbox_gc_custody.beam");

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
        .register_module(load_beam_module(PROBE_BEAM, &runtime.atoms).unwrap());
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
