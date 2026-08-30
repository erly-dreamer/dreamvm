//! Live wiring for the `busy_dist_port` system_monitor trigger (busy_port
//! chunks 4-5, the distribution-send leg).
//!
//! The distribution-send analogue of the local-port `busy_port` drain: a local
//! process that drives a peer's outbound distribution queue over `+zdbbl`
//! (recorded on the dist side by
//! `dreamvm_distribution::PeerConnection::take_busy_dist_suspends`, routed to
//! the scheduler as a [`DistEvent::BusyDistPort`]) gets a
//! `{monitor, SusPid, busy_dist_port, DistPort}` delivered to the
//! `system_monitor` process -- but only when the monitor has the
//! `busy_dist_port` flag set.
//!
//! OTP: `erts/emulator/beam/dist.c:3746` (`monitor_busy_dist_port(ctx->c_p,
//! cid)` on the busy up-crossing, gated on
//! `erts_system_monitor_busy_dist_port_cnt`) ->
//! `erl_trace.c:1942-1948` (`monitor_generic(p, am_busy_dist_port, spec)` ->
//! `TUPLE4(am_monitor, p->common.id, am_busy_dist_port, cid)`).
//!
//! These tests drive the scheduler's `apply_dist_events` directly (not through a
//! real 2-node link, which is headless-hard) so the queue/watermark/suspend
//! model at the dist chokepoint -- proven in
//! `dreamvm_distribution::dist_out_queue`'s unit tests -- meets the scheduler's
//! monitor-delivery leg deterministically. Together they cover the full path:
//! oversized send -> busy edge -> recorded suspend -> `BusyDistPort` event ->
//! OTP-shaped monitor message.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage,
};
use dreamvm_process::SpawnOpts;
use dreamvm_resources::DistEvent;
use dreamvm_sched::{EntryPoint, Scheduler};
use dreamvm_term::{Pid as DreamPid, Port as DreamPort, ReprView, Term};
use erly_symbols::{Atom, Pid as ErlPid, Port as ErlPort};

fn make_scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new())
}

/// A trivial one-instruction module (`return`). Spawned to seat a Store
/// resident as the `system_monitor` target; never run, so its mailbox is
/// inspected exactly as `apply_dist_events` left it.
fn noop_module(atom_table: &AtomTable) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom: Atom = "busy_dist_mon".parse().expect("module atom");
    let function_atom: Atom = "run".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func_name = atom_table.intern("run").expect("intern");
    let instructions = vec![Instruction::Label { n: 1 }, Instruction::Return];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: func_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

/// Spawn a monitor process and register it as the `system_monitor` with the
/// `busy_dist_port` flag. Returns its pid.
fn spawn_and_arm_monitor(sched: &mut Scheduler, flag: &str) -> DreamPid {
    let (module, func_idx) = noop_module(sched.atom_table());
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact monitor owner");
    let mon_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // system_monitor(MonPid, [<flag>])
    let flag_idx = sched.atom_table().intern(flag).expect("intern flag");
    let opts = Term::cons(Term::atom_indexed(flag_idx), Term::nil());
    let canon = dreamvm_bif_erlang::trace::canonicalize_system_monitor_opts(&opts)
        .expect("flag list must canonicalize");
    dreamvm_bif_erlang::trace::set_system_monitor(Some(mon_pid.clone()), canon);
    assert!(
        sched.test_with_resident_ops(|residents| residents.is_alive(&mon_pid)),
        "the owner claims home while observing its installed monitor"
    );
    mon_pid
}

fn sus_pid() -> DreamPid {
    let node = "a@host".parse::<Atom>().unwrap();
    DreamPid::external(ErlPid::new(node, 42, 0, 0))
}

fn dist_port() -> DreamPort {
    let node = "a@host".parse::<Atom>().unwrap();
    DreamPort::external(ErlPort::new(node, 7, 0))
}

/// With `busy_dist_port` armed, a `BusyDistPort` event delivers
/// `{monitor, SusPid, busy_dist_port, DistPort}` (TUPLE4) into the monitor's
/// mailbox.
#[test]
fn busy_dist_port_event_delivers_otp_shaped_monitor_message() {
    let mut sched = make_scheduler();
    // Install this scheduler's per-VM registries so `set_system_monitor`
    // (via `current_or_fallback`) and `apply_dist_events` (via `_on`) see the
    // same `system_monitor` slot. Each test owns its own Scheduler, so parallel
    // tests never share state.
    dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
    let mon_pid = spawn_and_arm_monitor(&mut sched, "busy_dist_port");
    let sender = sus_pid();

    sched.apply_dist_events(vec![DistEvent::BusyDistPort {
        sus_pid: sender.clone(),
        dist_port: dist_port(),
    }]);

    let msg = sched
        .test_with_resident(&mon_pid, |proc| {
            assert_eq!(
                proc.inbox.message_len(),
                1,
                "an armed busy_dist_port monitor must receive exactly one message"
            );
            proc.inbox
                .peek_all()
                .into_iter()
                .next()
                .expect("one message")
        })
        .expect("monitor process present");

    // `{monitor, SusPid, busy_dist_port, DistPort}` -- OTP TUPLE4.
    let ReprView::Tuple(elems) = msg.view() else {
        panic!("busy_dist_port monitor message must be a tuple, got {msg:?}");
    };
    assert_eq!(
        elems.len(),
        4,
        "TUPLE4 {{monitor, Pid, busy_dist_port, Port}}"
    );
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "monitor"),
        "element 0 must be the atom `monitor`"
    );
    assert!(
        matches!(elems[1].view(), ReprView::Pid(p) if p == &sender),
        "element 1 must be the suspended sender pid"
    );
    assert!(
        matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "busy_dist_port"),
        "element 2 must be the atom `busy_dist_port`"
    );
    assert!(
        matches!(elems[3].view(), ReprView::Port(_)),
        "element 3 must be the distribution controller port"
    );

    dreamvm_bif_erlang::trace::set_system_monitor(None, Term::nil());
    dreamvm_bif_erlang::vm_registries::clear_current_vm();
}

/// Without the `busy_dist_port` flag (only `busy_port` armed, or no monitor),
/// a `BusyDistPort` event is discarded -- OTP's
/// `erts_system_monitor_busy_dist_port_cnt` guard.
#[test]
fn busy_dist_port_without_flag_is_discarded() {
    let mut sched = make_scheduler();
    dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
    // Arm only `busy_port` (the local-port flag), NOT `busy_dist_port`.
    let mon_pid = spawn_and_arm_monitor(&mut sched, "busy_port");
    let sender = sus_pid();

    sched.apply_dist_events(vec![DistEvent::BusyDistPort {
        sus_pid: sender,
        dist_port: dist_port(),
    }]);

    sched
        .test_with_resident(&mon_pid, |proc| {
            assert_eq!(
                proc.inbox.message_len(),
                0,
                "a busy_dist_port event must be discarded when only busy_port is armed"
            );
        })
        .expect("monitor process present");

    dreamvm_bif_erlang::trace::set_system_monitor(None, Term::nil());
    dreamvm_bif_erlang::vm_registries::clear_current_vm();
}
