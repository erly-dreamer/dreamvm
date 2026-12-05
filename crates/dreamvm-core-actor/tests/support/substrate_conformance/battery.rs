//! The cross-substrate conformance battery: the executable spec of
//! [`NodeSubstrate`](dreamvm_core_actor::substrate::NodeSubstrate).
//!
//! Each scenario drives a fixed op sequence through a
//! [`ConformanceSubject`] and asserts the OTP-correct observable
//! outcome. Running the same battery against every substrate guards
//! independently-implemented OTP process semantics against drift:
//! each implementation hand-rolls the rules at its runtime boundary,
//! and the rules cannot be shared. Because each scenario pins the
//! OTP-correct value (cited to OTP source) rather than merely
//! asserting two substrates agree, a shared regression fails the
//! battery too, not only a divergence.
//!
//! Scenarios assume a freshly constructed substrate: the fixed registry
//! names (`conformance_*`, `collision_test`) are registered and kept,
//! and spawned probes stay live, so a rerun needs a new substrate
//! instance. The foreign-pid scenarios additionally require the
//! subject's own node name to differ from `remote_peer@elsewhere` and
//! `foreign@host`, or those pids would classify as local.
//!
//! The battery is split into three tiers:
//!
//! - [`run_identity`]: identity, liveness, and registry ops, observed
//!   through return values. Every substrate runs it, including the
//!   no-delivery [`StubSubstrate`](super::StubSubstrate).
//! - the signal tier ([`run_signals`]): exit, link, monitor, and
//!   terminate semantics, observed through mailbox delivery. Real
//!   substrates only.
//! - [`run_timers`]: the timer contract, observed through
//!   return values like the identity tier. Every substrate runs it: a
//!   wheel-less substrate reports [`TimerError::Unsupported`], the
//!   timer-capable stub proves the supported path. Delivery and
//!   cancel-timing semantics live in `tests/substrate_timer_delivery.rs`.

use dreamvm_core_actor::substrate::{
    GenCallEnvelope, GenCallTag, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions,
    SpawnResponse, TimerError,
};
use erly_etf::Term;
use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};

use super::{ConformanceSubject, DownTarget, Observed};

/// An atom reason term, the common exit / down reason shape.
fn reason(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

/// `SpawnOptions` for a process that traps exits (`process_flag(trap_exit,
/// true)`): exit signals arrive as messages instead of terminating it.
fn trapping() -> SpawnOptions {
    SpawnOptions { trap_exit: true }
}

/// Identity, liveness, and registry conformance.
///
/// These scenarios observe through the substrate's return values
/// (`is_local_pid`, `is_process_alive`, `whereis`), never through
/// mailbox delivery, so every `NodeSubstrate` impl runs them,
/// including the [`StubSubstrate`](super::StubSubstrate), whose
/// signal ops are recorded no-ops but whose identity and registry
/// table mirrors the OTP contract.
pub fn run_identity<C: ConformanceSubject>(subject: &mut C) {
    fresh_spawn_classifies_local_and_alive(subject);
    remote_pid_classifies_not_local_but_alive(subject);
    stale_incarnation_classifies_not_local(subject);
    register_whereis_unregister_round_trip(subject);
    terminate_local_marks_pid_dead(subject);
    named_spawn_registers_the_name(subject);
    register_undefined_name_fails(subject);
    register_dead_pid_fails(subject);
    register_pid_with_existing_name_fails(subject);
    register_non_local_pid_fails(subject);
}

/// A freshly spawned local pid classifies as local and reads as alive.
pub fn fresh_spawn_classifies_local_and_alive<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (pid, _mb) = s.spawn_local(SpawnOptions::default()).expect("spawn_local");
    assert!(
        s.is_local_pid(&pid),
        "a freshly spawned pid must classify as local"
    );
    assert!(
        s.is_process_alive(&pid),
        "a freshly spawned pid must be alive"
    );
}

/// A pid on a deliberately different node: not local, but reads as
/// alive. The owning node is authoritative for remote liveness, so
/// the substrate does not claim a remote process is dead (matching
/// `global:where/1`). Requires the subject's own node name to differ
/// from `remote_peer@elsewhere`, or the pid would classify as local.
pub fn remote_pid_classifies_not_local_but_alive<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let own_creation = own_creation_of(s);
    let remote = Pid::new(Atom::known("remote_peer@elsewhere"), 1, 0, own_creation);
    assert!(
        !s.is_local_pid(&remote),
        "a different-node pid must not be local"
    );
    assert!(
        s.is_process_alive(&remote),
        "a remote pid reads as alive (owning node authoritative)"
    );
}

/// Same node atom, different incarnation (creation): a stale-incarnation pid is
/// not local (OTP `node(Pid) =:= node()` plus the creation check).
pub fn stale_incarnation_classifies_not_local<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (probe_pid, _mb) = s.spawn_local(SpawnOptions::default()).expect("spawn probe");
    let own_node = probe_pid.node().clone();
    let own_creation = probe_pid.creation();
    let stale = Pid::new(own_node, 7, 0, own_creation.wrapping_add(1));
    assert!(
        !s.is_local_pid(&stale),
        "a same-node-name pid from a different incarnation must not be local"
    );
}

/// `register` / `whereis` / `unregister` round-trip on a live spawned pid.
pub fn register_whereis_unregister_round_trip<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (pid, _mb) = s.spawn_local(SpawnOptions::default()).expect("spawn_local");
    let reg = Atom::known("conformance_registered");
    s.register(reg.clone(), pid.clone())
        .expect("register the live pid");
    assert_eq!(
        s.whereis(&reg),
        Some(pid),
        "register + whereis must resolve the registered pid"
    );
    s.unregister(reg.clone()).expect("unregister");
    assert!(
        s.whereis(&reg).is_none(),
        "whereis must return None after unregister"
    );
}

/// Terminating a spawned pid frees its process slot, so subsequent
/// `is_process_alive` reads false.
pub fn terminate_local_marks_pid_dead<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (pid, _mb) = s.spawn_local(SpawnOptions::default()).expect("spawn_local");
    s.terminate_local(&pid);
    assert!(
        !s.is_process_alive(&pid),
        "a terminated local pid must no longer be alive"
    );
}

/// A named spawn leaves the name registered: the whereis lookup runs after
/// the spawn call returns, so this pins the post-return registration, not
/// visibility during the call.
pub fn named_spawn_registers_the_name<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let named = Atom::known("conformance_named");
    let (named_pid, _mb) = s
        .spawn_local_named(named.clone(), SpawnOptions::default())
        .expect("spawn_local_named");
    assert_eq!(
        s.whereis(&named),
        Some(named_pid),
        "the name must resolve to the spawned pid once spawn_local_named returns"
    );
}

/// `register(undefined, _)` is rejected: OTP
/// `register.c::erts_register_name` rejects the `undefined` atom
/// specifically. It is OTP's "no name" sentinel that `whereis/1`
/// returns to signal absence.
pub fn register_undefined_name_fails<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (pid, _mb) = s.spawn_local(SpawnOptions::default()).expect("spawn_local");
    assert!(
        s.register(Atom::known("undefined"), pid).is_err(),
        "register(undefined, _) must fail (OTP register/2 rejects this atom)"
    );
}

/// `register(_, dead_pid)` is rejected: OTP `register_2` requires the pid be
/// alive.
pub fn register_dead_pid_fails<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (dead, dead_mb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn dead-pid candidate");
    drop(dead_mb);
    s.terminate_local(&dead);
    assert!(
        s.register(Atom::known("conformance_dead"), dead).is_err(),
        "register(name, dead_pid) must fail"
    );
}

/// A pid that already holds a name cannot be re-registered under a second name.
/// The first registration stays in force and the second name stays absent.
pub fn register_pid_with_existing_name_fails<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (one_pid, _one_mb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn one-name pid");
    let first = Atom::known("conformance_first");
    s.register(first.clone(), one_pid.clone())
        .expect("first name");
    assert!(
        s.register(Atom::known("conformance_second"), one_pid.clone())
            .is_err(),
        "register(second, pid_that_already_has_first) must fail"
    );
    assert_eq!(
        s.whereis(&first),
        Some(one_pid),
        "the refused second registration must leave the first in force"
    );
    assert!(
        s.whereis(&Atom::known("conformance_second")).is_none(),
        "the refused second name must not become registered"
    );
}

/// `register(_, foreign_pid)` is rejected: OTP `register_2` rejects a pid that
/// does not belong to the local node. Requires the subject's own node name to
/// differ from `foreign@host`, or the pid would belong to the local node.
pub fn register_non_local_pid_fails<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let own_creation = own_creation_of(s);
    let foreign = Pid::new(Atom::known("foreign@host"), 1, 0, own_creation);
    assert!(
        s.register(Atom::known("conformance_foreign"), foreign)
            .is_err(),
        "register(name, foreign_pid) must fail"
    );
}

/// Helper: derive the substrate's `creation` by spawning a throwaway local pid
/// and reading the carrier creation off it. The trait exposes no node-creation
/// accessor; this is the cheapest portable way for an identity-tier scenario to
/// get it for foreign-pid construction.
fn own_creation_of<S: NodeSubstrate>(s: &mut S) -> u32 {
    let (probe, _mb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn probe for own_creation");
    probe.creation()
}

/// Exit, link, monitor, and terminate conformance, observed through
/// mailbox delivery.
///
/// Each scenario asserts the OTP-correct observation a watching,
/// linked, or trapping process makes when another process
/// terminates. Subjects must deliver real signals (the
/// [`StubSubstrate`](super::StubSubstrate)'s signal ops are recorded
/// no-ops, so it does not run this tier).
///
/// # Coverage boundary
///
/// The signal tier covers the full OTP exit-signal rule set: `normal`
/// (ignored by a non-trapping target), `kill` (untrappable, rewritten
/// to `killed`), and arbitrary reasons, across both direct `exit` and
/// link propagation, plus link target resolution, plus monitor `DOWN`
/// (by pid and by local registered name, including the immediate
/// `noproc` for a target that is already gone -- untraced pid,
/// terminated pid, stale-incarnation self pid, unregistered name) and
/// the trap-exit message
/// path, plus the basic `send` round-trip in both pid-targeted and
/// name-targeted forms, plus the accepted results of `reply_gen_call`
/// and `reply_spawn_request`, which pin that both ops are infallible
/// across all conforming substrates.
pub fn run_signals<C: ConformanceSubject>(subject: &mut C) {
    monitor_down_on_terminate(subject);
    monitor_down_on_exit(subject);
    trap_exit_delivers_signal(subject);
    exit_normal_to_non_trapping_is_ignored(subject);
    exit_kill_rewrites_reason_to_killed(subject);
    kill_is_untrappable(subject);
    link_normal_does_not_propagate(subject);
    link_nonnormal_kills(subject);
    link_to_trapping_delivers_exit(subject);
    link_to_missing_pid_returns_error(subject);
    unlink_stops_propagation(subject);
    demonitor_stops_down(subject);
    monitor_by_unregistered_name_fires_noproc(subject);
    monitor_untraced_local_pid_fires_noproc(subject);
    monitor_terminated_local_pid_fires_noproc(subject);
    monitor_stale_incarnation_pid_fires_noproc(subject);
    monitor_by_registered_name_fires_down_on_target_exit(subject);
    demonitor_by_name_stops_down(subject);
    send_to_local_pid_delivers_message(subject);
    send_to_registered_name_delivers_to_pid(subject);
    send_to_unregistered_name_fails(subject);
    send_to_remote_pid_is_accepted(subject);
    send_to_remote_name_is_accepted(subject);
    send_to_alias_ref_is_accepted(subject);
    spawn_local_named_name_collision_returns_error(subject);
    reply_gen_call_returns_ok(subject);
    reply_spawn_request_returns_ok(subject);
}

/// Timer-contract conformance, observed through return values so every
/// substrate runs it regardless of its delivery model (like
/// [`run_identity`], and for the same reason: the in-tree substrate
/// that hosts a timer engine is the
/// [`StubSubstrate`](super::StubSubstrate), while substrates without a
/// wheel report [`TimerError::Unsupported`]). Full delivery,
/// cancel, and cancel-after-fire semantics, which need to advance a
/// clock and read a mailbox, are exercised against the stub reference
/// directly in `tests/substrate_timer_delivery.rs`.
pub fn run_timers<C: ConformanceSubject>(subject: &mut C) {
    timer_ops_report_support_consistently(subject);
}

/// A substrate is timer-capable on both ops or neither, never half.
///
/// Tolerant of unsupported substrates (the required conformance
/// property): a node with no wheel reports
/// [`TimerError::Unsupported`] on `start_timer` and on `cancel_timer`
/// alike, and the scenario asserts exactly that. A substrate that
/// arms a timer must then cancel it (still-armed returns
/// `Some(remaining)`) and answer `None`, never `Unsupported`, for an
/// unknown ref (OTP `cancel_timer` `false`), proving support is not
/// partial.
pub fn timer_ops_report_support_consistently<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (owner, _ob) = s.spawn_local(SpawnOptions::default()).expect("spawn owner");
    let (dest, _db) = s.spawn_local(SpawnOptions::default()).expect("spawn dest");

    match s.start_timer(owner.clone(), dest, 1_000, reason("wake"), true) {
        Err(TimerError::Unsupported) => {
            // No wheel: cancel must report Unsupported too, never a stray Ok.
            let some_ref = s.local_ref();
            match s.cancel_timer(owner, &some_ref) {
                Err(TimerError::Unsupported) => {}
                other => panic!(
                    "start_timer was Unsupported but cancel_timer answered {other:?}; \
                     a substrate must not half-support timers"
                ),
            }
        }
        Ok(tref) => {
            // Proven support: the just-armed timer cancels with remaining ms,
            // and an unknown ref reads None (OTP false), not Unsupported.
            let remaining = s
                .cancel_timer(owner.clone(), &tref)
                .expect("a timer-capable substrate must not report Unsupported once it armed one");
            assert!(
                remaining.is_some(),
                "cancelling a still-armed timer returns Some(remaining_ms)"
            );
            let unknown = s.local_ref();
            let missing = s
                .cancel_timer(owner, &unknown)
                .expect("cancel on a timer-capable substrate must not report Unsupported");
            assert_eq!(
                missing, None,
                "cancelling an unknown ref returns None (OTP cancel_timer false)"
            );
        }
        Err(TimerError::Substrate(e)) => {
            panic!("start_timer failed with a substrate error during conformance: {e}")
        }
    }
}

/// The full battery: identity tier, signal tier, then the timer contract. The
/// entry point a real substrate's `tests/conformance.rs` calls.
pub fn run_all<C: ConformanceSubject>(subject: &mut C) {
    run_identity(subject);
    run_signals(subject);
    run_timers(subject);
}

/// `terminate_local` fires `DOWN(normal)` to a monitoring process: a process
/// that returns / completes normally still notifies its monitors
/// (`erl_proc_sig_queue.c` monitor down on exit).
pub fn monitor_down_on_terminate<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, _tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    s.monitor(watcher, MonitorTarget::Pid(target.clone()))
        .expect("monitor target");
    s.terminate_local(&target);
    assert_eq!(
        C::observe(&mut wb),
        vec![Observed::Down {
            reason: reason("normal"),
            target: DownTarget::Pid,
        }],
        "terminate_local must fire DOWN(normal) to a monitoring process"
    );
}

/// A non-`kill` exit to a non-trapping monitored process fires `DOWN(Reason)`
/// carrying the exit reason.
pub fn monitor_down_on_exit<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, _tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    s.monitor(watcher, MonitorTarget::Pid(target.clone()))
        .expect("monitor target");
    s.exit(target, reason("shutdown")).expect("exit target");
    assert_eq!(
        C::observe(&mut wb),
        vec![Observed::Down {
            reason: reason("shutdown"),
            target: DownTarget::Pid,
        }],
        "an exit to a monitored process must fire DOWN carrying the reason"
    );
}

/// A trapping process receives a non-`kill` exit signal as an `{'EXIT', From,
/// Reason}` message and survives.
pub fn trap_exit_delivers_signal<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, mut tb) = s.spawn_local(trapping()).expect("spawn trapping target");
    s.exit(target.clone(), reason("shutdown"))
        .expect("exit trapping target");
    assert!(
        s.is_process_alive(&target),
        "a trapping process must survive a non-kill exit signal"
    );
    assert_eq!(
        C::observe(&mut tb),
        vec![Observed::Exit {
            reason: reason("shutdown")
        }],
        "a trapping process must receive the exit as a message"
    );
}

/// `exit(Pid, normal)` to a non-trapping process is a no-op: the
/// target survives and its monitors fire no `DOWN`. The substrate
/// `exit` op is always a signal to another process (self-termination
/// is `terminate_local`), so the OTP `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS`
/// flag is never set: `normal` has no effect on a non-trapping
/// target (`erlang.erl exit_signal/2` docs 2520-2534;
/// `erl_proc_sig_queue.c:4758-4762`).
pub fn exit_normal_to_non_trapping_is_ignored<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, _tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    s.monitor(watcher, MonitorTarget::Pid(target.clone()))
        .expect("monitor target");
    s.exit(target.clone(), reason("normal"))
        .expect("exit target normal");
    assert!(
        s.is_process_alive(&target),
        "exit(Pid, normal) to a non-trapping process must be a no-op (target survives)"
    );
    assert_eq!(
        C::observe(&mut wb),
        vec![],
        "exit(Pid, normal) to a non-trapping process must fire no DOWN"
    );
}

/// `exit(Pid, kill)` rewrites the reason to `killed` before it reaches the
/// target's monitors (`erl_proc_sig_queue.c:4768-4769`). A monitoring process
/// observes `DOWN(killed)`, never `DOWN(kill)`.
pub fn exit_kill_rewrites_reason_to_killed<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, _tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    s.monitor(watcher, MonitorTarget::Pid(target.clone()))
        .expect("monitor target");
    s.exit(target, reason("kill")).expect("exit target kill");
    assert_eq!(
        C::observe(&mut wb),
        vec![Observed::Down {
            reason: reason("killed"),
            target: DownTarget::Pid,
        }],
        "exit(Pid, kill) must rewrite the DOWN reason to `killed`"
    );
}

/// `kill` is untrappable: it terminates even a trapping process, which is
/// killed (with the rewritten `killed` reason) rather than receiving an
/// `{'EXIT', From, kill}` message (`erl_proc_sig_queue.c:4740`).
pub fn kill_is_untrappable<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, mut tb) = s.spawn_local(trapping()).expect("spawn trapping target");
    s.exit(target.clone(), reason("kill"))
        .expect("exit trapping target kill");
    assert_eq!(
        C::observe(&mut tb),
        vec![Observed::Killed {
            reason: reason("killed")
        }],
        "kill must bypass trap_exit and terminate the process with reason `killed`"
    );
}

/// A non-trapping process linked to one that exits `normal` must
/// survive: `normal` does not propagate through a link to a
/// non-trapping process (`erl_proc_sig_queue.c`: no `NORMAL_KILLS`
/// flag).
pub fn link_normal_does_not_propagate<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (linked, mut lb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn linked");
    let (dying, _db) = s.spawn_local(SpawnOptions::default()).expect("spawn dying");
    s.link(linked.clone(), LinkTarget::LocalPid(dying.clone()))
        .expect("link");
    s.terminate_local(&dying); // exits `dying` with reason normal
    assert!(
        s.is_process_alive(&linked),
        "a non-trapping process linked to one exiting normal must survive"
    );
    assert_eq!(
        C::observe(&mut lb),
        vec![],
        "a normal exit must deliver nothing to a non-trapping linked process"
    );
}

/// A non-trapping process linked to one that exits with a non-`normal` reason is
/// itself killed with that reason (the exit cascades through the link).
pub fn link_nonnormal_kills<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (linked, mut lb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn linked");
    let (dying, _db) = s.spawn_local(SpawnOptions::default()).expect("spawn dying");
    s.link(linked.clone(), LinkTarget::LocalPid(dying.clone()))
        .expect("link");
    s.exit(dying, reason("shutdown")).expect("exit dying");
    // The kill is asserted through the mailbox, not `is_process_alive`: a
    // process killed by an (in-OTP asynchronous) exit signal is racy to probe
    // for liveness, and the substrates legitimately differ on when the killed
    // slot is reaped (the blocking node lets it linger so the kill reason stays
    // readable via the slot, so `is_process_alive` still reports `true` until the
    // slot is drained / reaped). The OTP-observable fact is the cascading kill
    // the linked process receives.
    assert_eq!(
        C::observe(&mut lb),
        vec![Observed::Killed {
            reason: reason("shutdown")
        }],
        "the cascading exit must surface as a kill carrying the reason"
    );
}

/// A trapping process linked to one that exits with a non-`normal` reason
/// receives the cascading exit as an `{'EXIT', From, Reason}` message and
/// survives.
pub fn link_to_trapping_delivers_exit<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (linked, mut lb) = s.spawn_local(trapping()).expect("spawn trapping linked");
    let (dying, _db) = s.spawn_local(SpawnOptions::default()).expect("spawn dying");
    s.link(linked.clone(), LinkTarget::LocalPid(dying.clone()))
        .expect("link");
    s.exit(dying, reason("shutdown")).expect("exit dying");
    assert!(
        s.is_process_alive(&linked),
        "a trapping linked process must survive the cascading exit"
    );
    assert_eq!(
        C::observe(&mut lb),
        vec![Observed::Exit {
            reason: reason("shutdown")
        }],
        "a trapping linked process must receive the cascading exit as a message"
    );
}

/// `link(Pid)` to a same-node pid the substrate never issued fails rather
/// than recording a dangling local link. The exact substrate error variant
/// is implementation-owned, so the battery pins only the observable
/// contract: the call fails, the caller survives, and the mailbox drain
/// taken immediately after the failed link is empty. Delivery that a
/// substrate may schedule later is out of this tier's observation scope.
pub fn link_to_missing_pid_returns_error<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (linker, mut lb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn linker");
    let missing = Pid::new(
        linker.node().clone(),
        linker.id(),
        linker.serial().wrapping_add(1),
        linker.creation(),
    );
    let result = s.link(linker.clone(), LinkTarget::LocalPid(missing));
    assert!(
        result.is_err(),
        "link to a missing local pid must return an error, got {result:?}"
    );
    assert!(
        s.is_process_alive(&linker),
        "linking to a missing pid must not kill the caller"
    );
    assert_eq!(
        C::observe(&mut lb),
        vec![],
        "linking to a missing pid must deliver no signal in the immediate drain"
    );
}

/// `unlink` stops exit propagation: an unlinked process is unaffected by the
/// other's death.
pub fn unlink_stops_propagation<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (unlinked, mut ub) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn unlinked");
    let (dying, _db) = s.spawn_local(SpawnOptions::default()).expect("spawn dying");
    s.link(unlinked.clone(), LinkTarget::LocalPid(dying.clone()))
        .expect("link");
    s.unlink(unlinked.clone(), LinkTarget::LocalPid(dying.clone()))
        .expect("unlink");
    s.exit(dying, reason("shutdown")).expect("exit dying");
    assert!(
        s.is_process_alive(&unlinked),
        "an unlinked process must be unaffected by the other's exit"
    );
    assert_eq!(
        C::observe(&mut ub),
        vec![],
        "an unlinked process must observe nothing"
    );
}

/// `monitor(self, Name(unregistered))` fires an immediate `DOWN(noproc)` to
/// the caller's mailbox: OTP `bif.c` (the `monitor/2` BIF) resolves the name
/// at monitor-creation time and, if no pid is registered under that atom,
/// delivers the noproc DOWN synchronously rather than leaving a dangling
/// monitor. The DOWN `Object` is `{Name, node()}`; `DownTarget::Name { name }`
/// preserves the atom (atoms are stable across substrates) so this scenario
/// pins both "the DOWN fires" and "its shape is name-target, not pid-target."
pub fn monitor_by_unregistered_name_fires_noproc<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let unregistered = Atom::known("conformance_no_such_name");
    s.monitor(watcher, MonitorTarget::Name(unregistered.clone()))
        .expect("monitor unregistered name");
    assert_eq!(
        C::observe(&mut wb),
        vec![Observed::Down {
            reason: reason("noproc"),
            target: DownTarget::Name { name: unregistered },
        }],
        "monitor(self, Name(unregistered)) must fire DOWN(noproc) immediately \
         with a name-target object"
    );
}

/// `monitor(self, Pid(untraced))` fires an immediate `DOWN(noproc)`: a local
/// pid the substrate has no trace of (allocated by `local_pid`, never spawned)
/// is not a live process, so the monitor can never fire on its own.
///
/// OTP's `monitor/2` BIF creates the monitor and tries to install it at the
/// target with `erts_proc_sig_send_monitor`; when that fails because the target
/// is not live it calls
/// `erts_proc_sig_send_monitor_down(NULL, id, &mdp->u.target, am_noproc)`
/// instead (`bif.c:774-789`, the `local_process:` label). The caller therefore
/// always learns the target is gone rather than waiting forever.
///
/// This is the pid-target sibling of
/// [`monitor_by_unregistered_name_fires_noproc`]: the name form reaches the
/// same `local_process:` label through `erts_whereis_name_to_id` returning
/// `undefined` (`bif.c:795-799`), so both shapes are one rule, pinned here
/// once for every substrate rather than by hand in each node's own suite.
pub fn monitor_untraced_local_pid_fires_noproc<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    // Allocated but never spawned: local by identity, absent from the process
    // table. `local_pid` is the one portable way to build such a pid.
    let untraced = s.local_pid();
    assert!(
        s.is_local_pid(&untraced),
        "sanity: local_pid allocates on this node"
    );
    assert!(
        !s.is_process_alive(&untraced),
        "sanity: a never-spawned local pid is not alive"
    );
    s.monitor(watcher, MonitorTarget::Pid(untraced))
        .expect("monitor returns a ref even for an untraced target");
    assert_eq!(
        C::observe(&mut wb),
        vec![Observed::Down {
            reason: reason("noproc"),
            target: DownTarget::Pid,
        }],
        "monitor(self, Pid(untraced_local)) must fire DOWN(noproc) immediately"
    );
}

/// `monitor(self, Pid(terminated))` fires an immediate `DOWN(noproc)`: the
/// same `local_process:` rule as
/// [`monitor_untraced_local_pid_fires_noproc`], reached from the other
/// direction -- a pid that *was* live and whose process slot
/// `terminate_local` has since freed.
///
/// Distinct from [`monitor_down_on_terminate`], which monitors first and
/// terminates second: there the DOWN is the monitor firing, here it is the
/// substrate refusing to record a monitor that could never fire.
pub fn monitor_terminated_local_pid_fires_noproc<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, _tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    s.terminate_local(&target);
    assert!(
        !s.is_process_alive(&target),
        "sanity: terminate_local freed the process slot"
    );
    s.monitor(watcher, MonitorTarget::Pid(target))
        .expect("monitor returns a ref even for a terminated target");
    assert_eq!(
        C::observe(&mut wb),
        vec![Observed::Down {
            reason: reason("noproc"),
            target: DownTarget::Pid,
        }],
        "monitor(self, Pid(terminated_local)) must fire DOWN(noproc) immediately"
    );
}

/// `monitor(self, Pid(stale_incarnation))` fires an immediate `DOWN(noproc)`.
///
/// A pid carrying this node's *name* but a different creation is not local
/// (see [`stale_incarnation_classifies_not_local`]) and, unlike an ordinary
/// remote pid, has no peer to route a monitor to -- the substrate's own node
/// name is never in its peer registry. Without the special case the monitor
/// falls to the remote branch and the recorded row can never fire.
///
/// OTP handles it explicitly: an external pid whose dist entry is
/// `erts_this_dist_entry` gets
/// `erts_proc_sig_send_monitor_down(NULL, target, &mdp->u.target, am_noproc)`
/// with no wire traffic at all (`bif.c:806-818`).
///
/// Note the deliberate asymmetry with liveness, asserted below:
/// `is_process_alive` reports a stale-incarnation pid *alive*, because it
/// routes remote and the owning node is authoritative. `monitor` does not
/// follow that convention: there is no owning node to ask.
pub fn monitor_stale_incarnation_pid_fires_noproc<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let probe = s.local_pid();
    let stale = Pid::new(
        probe.node().clone(),
        probe.id(),
        probe.serial(),
        probe.creation().wrapping_add(1),
    );
    assert!(
        !s.is_local_pid(&stale),
        "sanity: a different creation is not this incarnation"
    );
    assert!(
        s.is_process_alive(&stale),
        "a non-local pid reads as alive; its owning node is authoritative"
    );
    s.monitor(watcher, MonitorTarget::Pid(stale))
        .expect("monitor returns a ref even for a stale-creation target");
    assert_eq!(
        C::observe(&mut wb),
        vec![Observed::Down {
            reason: reason("noproc"),
            target: DownTarget::Pid,
        }],
        "monitor(self, Pid(this_node_stale_creation)) must fire DOWN(noproc) \
         immediately -- there is no peer to route the monitor to"
    );
}

/// `monitor(self, Name(registered_pid))` monitors the pid the name resolves
/// to, so an exit on that pid fires `DOWN(Reason)` to the watcher with the
/// DOWN object `{Name, node()}` rather than the pid. `DownTarget::Name`
/// pins that structural shape (atom-stable across substrates).
///
/// The name stays bound to the same target throughout; this scenario does
/// not rebind it, and the observer compares the reason and target shape,
/// not the monitor reference.
pub fn monitor_by_registered_name_fires_down_on_target_exit<C: ConformanceSubject>(
    subject: &mut C,
) {
    let s = subject.substrate();
    let (target, _tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let name = Atom::known("conformance_by_name_target");
    s.register(name.clone(), target.clone())
        .expect("register target name");
    s.monitor(watcher, MonitorTarget::Name(name.clone()))
        .expect("monitor target by name");
    s.exit(target, reason("shutdown")).expect("exit target");
    assert_eq!(
        C::observe(&mut wb),
        vec![Observed::Down {
            reason: reason("shutdown"),
            target: DownTarget::Name { name },
        }],
        "an exit on the resolved pid of a name-target monitor must fire DOWN \
         carrying the reason and a name-target object (not a pid)"
    );
}

/// `demonitor` after a name-resolved monitor stops the `DOWN`: the watcher
/// receives nothing when the target later dies. Same contract as the pid-target
/// `demonitor_stops_down` scenario, but exercises the name-resolution path.
/// One monitor is taken and removed; preserving a second monitor is not
/// exercised.
pub fn demonitor_by_name_stops_down<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, _tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let name = Atom::known("conformance_by_name_demonitor");
    s.register(name.clone(), target.clone())
        .expect("register target name");
    let mref = s
        .monitor(watcher.clone(), MonitorTarget::Name(name))
        .expect("monitor target by name");
    s.demonitor(watcher, mref).expect("demonitor");
    s.terminate_local(&target);
    assert_eq!(
        C::observe(&mut wb),
        vec![],
        "a demonitored name-target watcher must receive no DOWN"
    );
}

/// `demonitor` stops the `DOWN`: a process that dropped its only monitor
/// receives no `DOWN` when the target dies.
pub fn demonitor_stops_down<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, _tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let mref = s
        .monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor target");
    s.demonitor(watcher, mref).expect("demonitor");
    s.terminate_local(&target);
    assert_eq!(
        C::observe(&mut wb),
        vec![],
        "a demonitored watcher must receive no DOWN"
    );
}

/// `send(LocalPid, Msg)` delivers `Msg` to the target's mailbox: the
/// OTP `Pid ! Msg` operator's most basic shape (`bif.c` `send_2`).
pub fn send_to_local_pid_delivers_message<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, mut tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let msg = Term::Atom(Atom::known("hello"));
    s.send(SendTarget::LocalPid(target), msg.clone())
        .expect("send to local pid succeeds");
    assert_eq!(
        C::observe(&mut tb),
        vec![Observed::Message(msg)],
        "send(LocalPid, Msg) must deliver Msg to the target's mailbox"
    );
}

/// `send(LocalName, Msg)` resolves the name to a pid and delivers
/// `Msg` to that pid's mailbox: the OTP `Name ! Msg` form (`bif.c`
/// `send_2` via `erts_whereis_name`).
pub fn send_to_registered_name_delivers_to_pid<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, mut tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let name = Atom::known("conformance_send_target");
    s.register(name.clone(), target).expect("register target");
    let msg = Term::Atom(Atom::known("ping"));
    s.send(SendTarget::LocalName(name), msg.clone())
        .expect("send by name succeeds");
    assert_eq!(
        C::observe(&mut tb),
        vec![Observed::Message(msg)],
        "send(LocalName, Msg) must resolve the name and deliver Msg"
    );
}

/// `send(LocalName, Msg)` to an unregistered name surfaces a typed
/// error, the substrate-level analogue of OTP's `badarg` when
/// `whereis(Name) =:= undefined` (`bif.c` `send_2` resolution). The
/// exact error variant is substrate-defined; the observable contract
/// pinned here is that the send fails rather than silently dropping
/// the message.
pub fn send_to_unregistered_name_fails<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let result = s.send(
        SendTarget::LocalName(Atom::known("conformance_no_such_name")),
        Term::Atom(Atom::known("ping")),
    );
    assert!(
        result.is_err(),
        "send to an unregistered name must return an error, got {result:?}"
    );
}

/// `send(RemotePid, Msg)` is accepted by the substrate: OTP routes
/// `Pid ! Msg` to the peer's distribution connection regardless of
/// whether it is currently up (`bif.c` `send_2` exits via
/// `erts_send_message` / `dist.c` `erts_dsig_send`). If no connection
/// exists the message is silently dropped and `Ok(())` is returned.
/// The substrate-level contract is that the op itself does not fail;
/// only local name resolution can return an error from `send`.
///
/// This scenario checks only the accepted result; it observes no routing
/// attempt.
pub fn send_to_remote_pid_is_accepted<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let remote_node = NodeName::parse("remote@127.0.0.1").expect("valid node name");
    let remote_pid = Pid::new(
        Atom::from_utf8(remote_node.as_str().as_bytes()).expect("valid atom"),
        1,
        0,
        1,
    );
    let msg = Term::Atom(Atom::known("hello_remote"));
    let result = s.send(SendTarget::RemotePid(remote_pid), msg);
    assert!(
        result.is_ok(),
        "send(RemotePid, Msg) must return Ok (fire-and-forget; \
         no-connection drop is silent)"
    );
}

/// `send({Name, RemoteNode}, Msg)` is accepted by the substrate: OTP routes
/// `{Name, Node} ! Msg` to the peer's distribution connection for remote name
/// resolution (`bif.c` `send_2` via `erts_dsig_send`). If no peer connection
/// exists the message is silently dropped and `Ok(())` is returned. Same
/// fire-and-forget contract as `RemotePid`.
///
/// This scenario checks only the accepted result; it observes no routing
/// attempt.
pub fn send_to_remote_name_is_accepted<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let remote_node = NodeName::parse("remote@127.0.0.1").expect("valid node name");
    let msg = Term::Atom(Atom::known("hello_remote_name"));
    let result = s.send(
        SendTarget::RemoteName {
            node: remote_node,
            name: Atom::known("some_server"),
        },
        msg,
    );
    assert!(
        result.is_ok(),
        "send(RemoteName, Msg) must return Ok (fire-and-forget; \
         no-connection drop is silent)"
    );
}

/// `send(AliasRef { peer_node, alias_ref }, Msg)` is accepted by the
/// substrate: OTP 24+ alias sends use `DOP_ALIAS_SEND` (op 33) routed to the
/// peer's dist connection; if no connection exists the message is dropped and
/// `Ok(())` is returned (`dist.h:140-183`). Same fire-and-forget contract as
/// the other remote send variants.
///
/// This scenario checks only the accepted result; it observes no routing
/// attempt.
pub fn send_to_alias_ref_is_accepted<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let peer_node = NodeName::parse("peer@127.0.0.1").expect("valid node name");
    let alias_ref = Ref::new(
        Atom::from_utf8(peer_node.as_str().as_bytes()).expect("valid atom"),
        1,
        &[99, 0, 0],
    )
    .expect("valid ref");
    let msg = Term::Atom(Atom::known("hello_alias"));
    let result = s.send(
        SendTarget::AliasRef {
            peer_node,
            alias_ref,
        },
        msg,
    );
    assert!(
        result.is_ok(),
        "send(AliasRef, Msg) must return Ok (fire-and-forget via DOP_ALIAS_SEND; \
         no-connection drop is silent)"
    );
}

/// A second `spawn_local_named("X", _)` call returns an error when "X" is
/// already registered: OTP `register/2` rejects a collision atomically
/// (`bif.c` `register_2`). The first pid remains alive and still resolves
/// via `whereis`. Whether the refused spawn reserved and released a process
/// slot is not observable here.
pub fn spawn_local_named_name_collision_returns_error<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let name = Atom::known("collision_test");
    let (first_pid, _mb1) = s
        .spawn_local_named(name.clone(), SpawnOptions::default())
        .expect("first spawn_local_named must succeed");
    let second = s.spawn_local_named(name.clone(), SpawnOptions::default());
    assert!(
        second.is_err(),
        "spawn_local_named with an already-registered name must return an error"
    );
    assert!(
        s.is_process_alive(&first_pid),
        "the first pid must remain alive after the collision"
    );
    assert_eq!(
        s.whereis(&name),
        Some(first_pid),
        "the first pid must remain registered after the collision"
    );
}

/// `reply_gen_call` is infallible across all substrates: sending the
/// reply to an absent or non-connected caller is a fire-and-forget
/// no-op, not an error.
///
/// The OTP contract is that `gen:reply/2` sends `{Tag, Reply}`
/// and returns immediately: whether the caller receives it is the
/// network's concern, not the server's (`gen.erl:549-554` reply
/// path). The substrate mirrors this: it routes via `DOP_SEND` or
/// `DOP_ALIAS_SEND` to the caller's peer connection; if no connection
/// exists the message is silently dropped and `Ok(())` is returned.
/// An error would be misleading: the reply was dispatched; the
/// caller's reachability is the caller's concern.
///
/// This scenario checks that both envelope shapes, a bare monitor-ref tag
/// and an alias tag, are accepted for a synthetic caller. It observes no
/// destination, route, tag, or reply term.
pub fn reply_gen_call_returns_ok<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let caller_node = Atom::known("caller@127.0.0.1");
    let from_pid = Pid::new(caller_node.clone(), 7, 0, 1);

    // Bare monitor-ref tag (`gen.erl:553-554`).
    let mref = Ref::new(caller_node.clone(), 1, &[1, 0, 0]).expect("valid ref");
    let mref_envelope = GenCallEnvelope {
        from_pid: from_pid.clone(),
        tag: GenCallTag::Mref(mref),
        request: Term::Atom(Atom::known("conformance_request")),
    };
    assert!(
        s.reply_gen_call(&mref_envelope, Term::Atom(Atom::known("conformance_reply")))
            .is_ok(),
        "reply_gen_call(Mref path) must return Ok; \
         replying to an absent caller is a fire-and-forget no-op"
    );

    // Alias tag (OTP 24+, `gen.erl:549-552`).
    let alias_ref = Ref::new(caller_node, 1, &[2, 0, 0]).expect("valid ref");
    let reply_tag = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(alias_ref.clone())),
    };
    let alias_envelope = GenCallEnvelope {
        from_pid,
        tag: GenCallTag::Alias {
            alias_ref,
            reply_tag,
        },
        request: Term::Atom(Atom::known("conformance_request_alias")),
    };
    assert!(
        s.reply_gen_call(
            &alias_envelope,
            Term::Atom(Atom::known("conformance_reply_alias"))
        )
        .is_ok(),
        "reply_gen_call(Alias path) must return Ok; \
         replying via DOP_ALIAS_SEND to an absent caller is a no-op"
    );
}

/// `reply_spawn_request` returns `Ok(())` for a ref the substrate never
/// surfaced, for both `Accepted` and `Refused` responses.
///
/// A substrate that stashes a reply slot per request treats an unknown
/// ref as a no-op; a stash-free substrate (such as the stub) routes by the
/// explicit requester instead. Either way the call must not surface an
/// error: a reply whose requester is gone is dropped, as in OTP. This
/// scenario checks only the returned result, not dispatch, routing, or
/// duplicate completion.
pub fn reply_spawn_request_returns_ok<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();

    // The requester pid (OTP `DOP_SPAWN_REPLY` `To`) the host threads through
    // from `request.from`. A synthetic pid stands in here, and neither ref was
    // surfaced by a request.
    let requester: Pid = s.local_pid();

    // Accepted path: a freshly-spawned pid as the reply payload.
    let request_ref = s.local_ref();
    let (pid, _mb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn for spawn reply");
    assert!(
        s.reply_spawn_request(&request_ref, &requester, SpawnResponse::accepted(pid))
            .is_ok(),
        "reply_spawn_request(Accepted) must return Ok even for an unknown ref \
         (no pending stash entry -- no-op, not an error)"
    );

    // Refused path: same contract, different decision.
    let request_ref2 = s.local_ref();
    let reason = Atom::known("system_limit");
    assert!(
        s.reply_spawn_request(&request_ref2, &requester, SpawnResponse::refused(reason))
            .is_ok(),
        "reply_spawn_request(Refused) must return Ok even for an unknown ref"
    );
}
