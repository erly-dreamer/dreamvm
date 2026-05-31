//! The cross-substrate conformance battery: the executable spec of
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate).
//!
//! Each scenario drives a fixed op sequence through a [`ConformanceSubject`] and
//! asserts the OTP-faithful observable outcome. Running the *same* battery
//! against every substrate is what guards the independently-implemented OTP
//! process semantics against drift (`erly-node-blocking`, `erly-node-tokio`, and
//! -- post-v0.5 -- DREAM each hand-roll the rules; the rules cannot be shared,
//! see `docs/by-design.md`). Because each scenario pins the OTP-correct value
//! (cited to OTP source) rather than merely asserting two substrates *agree*, a
//! shared regression fails the battery too, not only a divergence.
//!
//! The battery is split into two tiers:
//!
//! - [`run_identity`] -- identity / liveness / registry ops, observed through
//!   return values. Every substrate runs it, including the no-delivery
//!   [`StubSubstrate`](crate::StubSubstrate).
//! - the signal tier (exit / link / monitor / terminate), observed through
//!   mailbox delivery -- real substrates only.

use erly_etf::Term;
use erly_node_substrate::{LinkTarget, NodeSubstrate, SpawnOptions};
use erly_symbols::{Atom, MonitorTarget, Pid};

use crate::{ConformanceSubject, DownTarget, Observed};

pub(crate) fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

/// An atom reason term, the common exit / down reason shape.
fn reason(s: &str) -> Term {
    Term::Atom(atom(s))
}

/// `SpawnOptions` for a process that traps exits (`process_flag(trap_exit,
/// true)`): exit signals arrive as messages instead of terminating it.
fn trapping() -> SpawnOptions {
    SpawnOptions { trap_exit: true }
}

/// Identity / liveness / registry conformance.
///
/// These scenarios observe through the substrate's *return values*
/// (`is_local_pid`, `is_process_alive`, `whereis`), never through mailbox
/// delivery, so every `NodeSubstrate` impl runs them -- including the
/// [`StubSubstrate`](crate::StubSubstrate), whose signal ops are recorded
/// no-ops but whose identity / registry table is faithful.
pub fn run_identity<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();

    // A freshly spawned local pid classifies as local and reads as alive.
    let (pid, _mb) = s.spawn_local(SpawnOptions::default()).expect("spawn_local");
    assert!(
        s.is_local_pid(&pid),
        "a freshly spawned pid must classify as local"
    );
    assert!(
        s.is_process_alive(&pid),
        "a freshly spawned pid must be alive"
    );

    // Derive this substrate's own (node, creation) identity from the pid it just
    // minted -- the trait exposes no node-name accessor, but a spawned pid
    // carries it.
    let own_node = pid.node().clone();
    let own_creation = pid.creation();

    // A pid on a deliberately-different node: not local, but reads as alive --
    // the owning node is authoritative for remote liveness, so the substrate
    // does not claim a remote process is dead (matching `global:where/1`).
    let remote = Pid::new(atom("remote_peer@elsewhere"), 1, 0, own_creation);
    assert!(
        !s.is_local_pid(&remote),
        "a different-node pid must not be local"
    );
    assert!(
        s.is_process_alive(&remote),
        "a remote pid reads as alive (owning node authoritative)"
    );

    // Same node atom, different incarnation (creation): a stale-incarnation pid
    // is not local (OTP `node(Pid) =:= node()` plus the creation check).
    let stale = Pid::new(own_node, 7, 0, own_creation.wrapping_add(1));
    assert!(
        !s.is_local_pid(&stale),
        "a same-node-name pid from a different incarnation must not be local"
    );

    // register / whereis / unregister, keyed on the live spawned pid.
    let reg = atom("conformance_registered");
    s.register(reg.clone(), pid.clone())
        .expect("register the live pid");
    assert_eq!(
        s.whereis(&reg),
        Some(pid.clone()),
        "register + whereis must resolve the registered pid"
    );
    s.unregister(reg.clone()).expect("unregister");
    assert!(
        s.whereis(&reg).is_none(),
        "whereis must return None after unregister"
    );

    // Terminate the spawned pid: it frees the process slot, so the pid is no
    // longer alive.
    s.terminate_local(&pid);
    assert!(
        !s.is_process_alive(&pid),
        "a terminated local pid must no longer be alive"
    );

    // An atomic named spawn registers the name, resolvable via whereis.
    let named = atom("conformance_named");
    let (named_pid, _mb2) = s
        .spawn_local_named(named.clone(), SpawnOptions::default())
        .expect("spawn_local_named");
    assert_eq!(
        s.whereis(&named),
        Some(named_pid),
        "spawn_local_named must atomically register the name"
    );

    // register/2 OTP-fidelity rejections (`bif.c` `register_2` -> `badarg`):
    //
    // 1. A dead pid cannot be registered.
    let (dead, dead_mb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn dead-pid candidate");
    drop(dead_mb);
    s.terminate_local(&dead);
    assert!(
        s.register(atom("conformance_dead"), dead.clone()).is_err(),
        "register(name, dead_pid) must fail"
    );

    // 2. A pid that already holds a name cannot be re-registered under another
    //    name. The first register stays in force.
    let (one_pid, _one_mb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn one-name pid");
    s.register(atom("conformance_first"), one_pid.clone())
        .expect("first name");
    assert!(
        s.register(atom("conformance_second"), one_pid.clone())
            .is_err(),
        "register(second, pid_that_already_has_first) must fail"
    );

    // 3. A non-local pid cannot be registered (`erlang:register/2` rejects a
    //    pid that does not belong to this node).
    let foreign = Pid::new(atom("foreign@host"), 1, 0, own_creation);
    assert!(
        s.register(atom("conformance_foreign"), foreign).is_err(),
        "register(name, foreign_pid) must fail"
    );
}

/// Exit / link / monitor / terminate conformance, observed through mailbox
/// delivery.
///
/// Each scenario asserts the OTP-faithful observation a watching / linked /
/// trapping process makes when another process terminates. Subjects must deliver
/// real signals (the [`StubSubstrate`](crate::StubSubstrate)'s signal ops are
/// recorded no-ops, so it does **not** run this tier).
///
/// # Coverage boundary
///
/// The signal tier covers the full OTP exit-signal rule set -- `normal`
/// (ignored by a non-trapping target), `kill` (untrappable, rewritten to
/// `killed`), and arbitrary reasons -- across both direct `exit` and link
/// propagation, plus monitor `DOWN` (by pid and by local registered name)
/// and the trap-exit message path. Not yet exercised
/// (engineering-bounded follow-up, see the scope doc): `send` /
/// `reply_gen_call` / `reply_spawn_request` round-trips.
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
    unlink_stops_propagation(subject);
    demonitor_stops_down(subject);
    monitor_by_unregistered_name_fires_noproc(subject);
    monitor_by_registered_name_fires_down_on_target_exit(subject);
    demonitor_by_name_stops_down(subject);
}

/// The full battery: identity tier then signal tier. The entry point a real
/// substrate's `tests/conformance.rs` calls.
pub fn run_all<C: ConformanceSubject>(subject: &mut C) {
    run_identity(subject);
    run_signals(subject);
}

/// `terminate_local` fires `DOWN(normal)` to a monitoring process: a process
/// that returns / completes normally still notifies its monitors
/// (`erl_proc_sig_queue.c` monitor down on exit).
fn monitor_down_on_terminate<C: ConformanceSubject>(subject: &mut C) {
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
fn monitor_down_on_exit<C: ConformanceSubject>(subject: &mut C) {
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
fn trap_exit_delivers_signal<C: ConformanceSubject>(subject: &mut C) {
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

/// `exit(Pid, normal)` to a NON-trapping process is a no-op: the target
/// survives and its monitors fire no `DOWN`. The substrate `exit` op is always a
/// signal to *another* process (self-termination is `terminate_local`), so the
/// OTP `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag is never set -- `normal` has no
/// effect on a non-trapping target (`erlang.erl exit_signal/2` docs 2520-2534;
/// `erl_proc_sig_queue.c:4758-4762`).
fn exit_normal_to_non_trapping_is_ignored<C: ConformanceSubject>(subject: &mut C) {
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
/// target's monitors (`erl_proc_sig_queue.c:4767-4768`). A monitoring process
/// observes `DOWN(killed)`, never `DOWN(kill)`.
fn exit_kill_rewrites_reason_to_killed<C: ConformanceSubject>(subject: &mut C) {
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
fn kill_is_untrappable<C: ConformanceSubject>(subject: &mut C) {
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

/// The forcing-function scenario. A non-trapping process linked to one that
/// exits `normal` must **survive** -- `normal` does not propagate through a link
/// to a non-trapping process (`erl_proc_sig_queue.c`: no `NORMAL_KILLS` flag).
/// The drift on this exact rule shipped and was caught only by review.
fn link_normal_does_not_propagate<C: ConformanceSubject>(subject: &mut C) {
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
fn link_nonnormal_kills<C: ConformanceSubject>(subject: &mut C) {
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
fn link_to_trapping_delivers_exit<C: ConformanceSubject>(subject: &mut C) {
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

/// `unlink` stops exit propagation: an unlinked process is unaffected by the
/// other's death.
fn unlink_stops_propagation<C: ConformanceSubject>(subject: &mut C) {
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
fn monitor_by_unregistered_name_fires_noproc<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let unregistered = atom("conformance_no_such_name");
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

/// `monitor(self, Name(registered_pid))` records the monitor indexed by the
/// resolved pid, so a subsequent exit on that pid fires `DOWN(Reason)` to the
/// watcher: OTP captures the pid at monitor creation and the DOWN object
/// stays `{Name, node()}` (not the resolved pid) even if the name later
/// re-registers -- the monitor is conceptually on the name. `DownTarget::Name`
/// pins the structural shape (atom-stable across substrates).
fn monitor_by_registered_name_fires_down_on_target_exit<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, _tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let name = atom("conformance_by_name_target");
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
fn demonitor_by_name_stops_down<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();
    let (target, _tb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn target");
    let (watcher, mut wb) = s
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let name = atom("conformance_by_name_demonitor");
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

/// `demonitor` stops the `DOWN`: a process that dropped its monitor receives no
/// `DOWN` when the target dies.
fn demonitor_stops_down<C: ConformanceSubject>(subject: &mut C) {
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
