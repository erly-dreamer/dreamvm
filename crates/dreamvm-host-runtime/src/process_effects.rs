#![forbid(unsafe_code)]

//! Links, monitors, exit signals, and timers for Rust process contexts.
//!
//! These follow `erlang:link/1`, `unlink/1`, `exit/2`, `monitor/2`,
//! `demonitor/1`, `send_after/3`, `start_timer/3`, `cancel_timer/1`, and
//! `read_timer/1`. Links, monitors, and exits travel in the same queue as the
//! process's messages, so a send followed by an exit arrives in that order.
//! A pid on another node goes to distribution directly, as a send to it does.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use dreamvm_core_actor::{
    CoreSubsystemHooks, DetachedTerm, PidSlotDirectory, ProcessEffect, RemoteLink, SignalEnvelope,
};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::RawWord;
use dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word;
use dreamvm_nif::core_codec::BeamEncode;
use erly_symbols::{Pid, Ref};

use crate::core_host::homes::{CoreNodeInner, HostTimerError, detached_term_to_slab};
use crate::core_host::{ProcessDest, ProcessDestRepr};
use crate::fiber_types::FiberDest;
pub use crate::fiber_types::{IntoStopReason, ProcessEffectError, ProcessMonitor};

/// A Rust process context that can queue process effects.
pub(crate) trait EffectHost {
    fn effect_node(&self) -> &Arc<CoreNodeInner>;
    fn effect_self(&self) -> RawWord;
    fn push_effect(&self, effect: ProcessEffect);
}

fn live_node<H: EffectHost>(host: &H) -> Result<&Arc<CoreNodeInner>, ProcessEffectError> {
    let inner = host.effect_node();
    if inner.stopped.load(Ordering::Acquire) {
        Err(ProcessEffectError::VmStopped)
    } else {
        Ok(inner)
    }
}

fn local_raw(inner: &CoreNodeInner, pid: &Pid) -> Result<RawWord, ProcessEffectError> {
    erly_pid_to_local_raw_word(pid, inner.node_atom.as_str(), inner.creation())
        .ok_or_else(|| ProcessEffectError::RemoteUnsupported { pid: pid.clone() })
}

/// Where a link, monitor, or exit signal to a pid goes.
pub(crate) enum EffectTarget {
    /// A process of this VM.
    Local(RawWord),
    /// A process on another node, reached through distribution, or one of this
    /// node's earlier incarnation, which no process answers to: the `*_remote`
    /// helpers here give that pid the answer OTP gives a dead process.
    Remote(Arc<dyn CoreSubsystemHooks>),
}

/// Whether `pid` names this node under an earlier creation. OTP answers such a
/// pid as a dead process, whether or not distribution runs, so it never reaches
/// the remote path.
fn is_stale_local(inner: &CoreNodeInner, pid: &Pid) -> bool {
    pid.node().as_str() == inner.node_atom.as_str() && pid.creation() != inner.creation()
}

/// Stands in for distribution toward a pid of this node's earlier incarnation:
/// a link to it fails as `noproc`, and nothing else is sent anywhere.
struct EarlierIncarnation {
    noproc: u32,
}

impl CoreSubsystemHooks for EarlierIncarnation {
    fn dist_link_remote(
        &self,
        _caller_pid: RawWord,
        _remote_pid_word: RawWord,
        _trap_exit: bool,
        _heap: &mut RegionOwner,
        _atoms: &dreamvm_core_word::AtomTable,
    ) -> Result<(), u32> {
        Err(self.noproc)
    }
}

/// Resolves `pid`: a pid on another node needs this VM to run distribution; a
/// pid of this node's earlier incarnation needs none.
pub(crate) fn effect_target(
    inner: &CoreNodeInner,
    pid: &Pid,
) -> Result<EffectTarget, ProcessEffectError> {
    if let Some(raw) = erly_pid_to_local_raw_word(pid, inner.node_atom.as_str(), inner.creation()) {
        return Ok(EffectTarget::Local(raw));
    }
    if is_stale_local(inner, pid) {
        return Ok(EffectTarget::Remote(Arc::new(EarlierIncarnation {
            noproc: inner.dir.atom_noproc,
        })));
    }
    match inner.dir.subsystems() {
        Some(hooks) if hooks.dist_is_alive() => Ok(EffectTarget::Remote(hooks)),
        _ => Err(ProcessEffectError::RemoteUnsupported { pid: pid.clone() }),
    }
}

/// The key a process's link to the remote `pid` is recorded under.
fn remote_link(inner: &CoreNodeInner, pid: &Pid) -> RemoteLink {
    RemoteLink {
        slot: inner.nodes.intern(pid.node().as_str(), pid.creation()),
        id_serial: u64::from(pid.serial()) << 32 | u64::from(pid.id()),
    }
}

pub(crate) fn link<H: EffectHost>(host: &H, pid: &Pid) -> Result<(), ProcessEffectError> {
    let inner = live_node(host)?;
    let target = match effect_target(inner, pid)? {
        EffectTarget::Local(target) => target,
        EffectTarget::Remote(hooks) => {
            let me = host.effect_self();
            return link_remote(inner, &*hooks, me, traps_exits(inner, me), pid);
        }
    };
    if target == host.effect_self() {
        return Ok(());
    }
    // A local linkee is cheap to check, so OTP raises `noproc` in a caller
    // that does not trap exits; a trapping caller gets `{'EXIT', Pid, noproc}`.
    if !inner.dir.is_alive(target) && !traps_exits(inner, host.effect_self()) {
        return Err(ProcessEffectError::NoProcess { pid: pid.clone() });
    }
    host.push_effect(ProcessEffect::Link { target });
    Ok(())
}

/// `link/1` to a process on another node. The link is recorded on `me` first, so
/// the exit distribution may answer it with acts through it. A link that cannot
/// be set up exits `me` with `noconnection` through that link, as OTP's
/// `erts_proc_sig_send_link_exit_noconnection` does; OTP's `link/1` never raises
/// for a remote pid. A pid of an earlier incarnation of this node is a dead
/// local process instead: a caller that does not trap exits gets `noproc`, and a
/// trapping one is linked and told at once, like a link to a process that just
/// exited.
pub(crate) fn link_remote(
    inner: &CoreNodeInner,
    hooks: &dyn CoreSubsystemHooks,
    me: RawWord,
    trap_exit: bool,
    pid: &Pid,
) -> Result<(), ProcessEffectError> {
    if !trap_exit && is_stale_local(inner, pid) {
        return Err(ProcessEffectError::NoProcess { pid: pid.clone() });
    }
    let mut heap = RegionOwner::with_capacity(16, 8);
    let pid_w = inner
        .encode_on(pid, &mut heap)
        .map_err(ProcessEffectError::Encode)?;
    let link = remote_link(inner, pid);
    let _ = inner
        .dir
        .send_signal(me, SignalEnvelope::RemoteLinked { link });
    if let Err(reason) = hooks.dist_link_remote(me, pid_w, trap_exit, &mut heap, &inner.atoms) {
        let _ = inner.dir.send_signal(
            me,
            SignalEnvelope::RemoteExit {
                link,
                sender: DetachedTerm::from_owner(&mut heap, pid_w),
                reason: DetachedTerm::immediate(RawWord::atom(reason)),
                linked: true,
            },
        );
    }
    Ok(())
}

/// `unlink/1` of a process on another node.
pub(crate) fn unlink_remote(
    inner: &CoreNodeInner,
    hooks: &dyn CoreSubsystemHooks,
    me: RawWord,
    pid: &Pid,
) -> Result<(), ProcessEffectError> {
    let mut heap = RegionOwner::with_capacity(16, 8);
    let pid_w = inner
        .encode_on(pid, &mut heap)
        .map_err(ProcessEffectError::Encode)?;
    let _ = inner.dir.send_signal(
        me,
        SignalEnvelope::RemoteUnlinked {
            link: remote_link(inner, pid),
        },
    );
    let _ = hooks.dist_unlink_remote(me, pid_w, &heap, &inner.atoms);
    Ok(())
}

/// `exit/2` to a process on another node; like OTP's, it never fails once sent.
pub(crate) fn exit_remote(
    inner: &CoreNodeInner,
    hooks: &dyn CoreSubsystemHooks,
    me: RawWord,
    pid: &Pid,
    reason: &DetachedTerm,
) -> Result<(), ProcessEffectError> {
    let mut heap = RegionOwner::with_capacity(16, 8);
    let pid_w = inner
        .encode_on(pid, &mut heap)
        .map_err(ProcessEffectError::Encode)?;
    let reason_w = reason.materialize_into(&mut heap);
    let _ = hooks.dist_exit_remote(me, pid_w, reason_w, &mut heap, &inner.atoms);
    Ok(())
}

/// `monitor(process, Pid)` of a process on another node: its `DOWN` arrives
/// from distribution, with `noconnection` when the node cannot be reached.
pub(crate) fn monitor_remote(
    inner: &CoreNodeInner,
    hooks: &dyn CoreSubsystemHooks,
    me: RawWord,
    pid: &Pid,
    monitor_ref: u64,
) -> Result<(), ProcessEffectError> {
    if is_stale_local(inner, pid) {
        // Nothing of the earlier incarnation is left to watch: `noproc` at once,
        // through the monitor record the caller keeps, so `demonitor` cancels it.
        let object = inner
            .encode_detached(pid)
            .map_err(ProcessEffectError::Encode)?;
        let _ = inner.dir.send_signal(
            me,
            SignalEnvelope::RemoteDown {
                monitor_ref,
                object,
                reason: DetachedTerm::immediate(RawWord::atom(inner.dir.atom_noproc)),
                tag: None,
            },
        );
        return Ok(());
    }
    let mut heap = RegionOwner::with_capacity(16, 8);
    let pid_w = inner
        .encode_on(pid, &mut heap)
        .map_err(ProcessEffectError::Encode)?;
    hooks
        .dist_monitor_remote(me, pid_w, monitor_ref, None, &mut heap, &inner.atoms)
        .map_err(|_| ProcessEffectError::RemoteUnsupported { pid: pid.clone() })
}

/// Whether the live process `raw` has `trap_exit` set. A pid whose slot now
/// holds a later process, or none, does not trap.
fn traps_exits(inner: &CoreNodeInner, raw: RawWord) -> bool {
    pid_traps_exits(&inner.dir, raw)
}

fn pid_traps_exits(dir: &PidSlotDirectory, raw: RawWord) -> bool {
    let Some(slot) = raw.as_pid().and_then(|(shard, generation, slot)| {
        let slot = dir.shards.get(shard as usize)?.slot_arc(slot)?;
        Some((slot, generation))
    }) else {
        return false;
    };
    let (slot, generation) = slot;
    // The flags are read first and the generation confirmed after: recycling a
    // slot ends its liveness before the next process publishes any flags, so a
    // pid still live afterwards read the flags of its own process.
    let flags = slot.proc_flags_bits.load(Ordering::Acquire);
    slot.matches_live(generation) && flags & dreamvm_core_actor::PROC_FLAG_TRAP_EXIT != 0
}

pub(crate) fn unlink<H: EffectHost>(host: &H, pid: &Pid) -> Result<(), ProcessEffectError> {
    let inner = live_node(host)?;
    match effect_target(inner, pid)? {
        EffectTarget::Local(target) => host.push_effect(ProcessEffect::Unlink { target }),
        EffectTarget::Remote(hooks) => unlink_remote(inner, &*hooks, host.effect_self(), pid)?,
    }
    Ok(())
}

pub(crate) fn exit<H: EffectHost>(
    host: &H,
    pid: &Pid,
    reason: impl IntoStopReason,
) -> Result<(), ProcessEffectError> {
    let inner = live_node(host)?;
    if is_stale_local(inner, pid) {
        return Ok(());
    }
    let target = effect_target(inner, pid)?;
    let reason = inner
        .encode_detached(&reason.into_stop_reason())
        .map_err(ProcessEffectError::Encode)?;
    match target {
        EffectTarget::Local(target) => host.push_effect(ProcessEffect::Exit { target, reason }),
        EffectTarget::Remote(hooks) => {
            exit_remote(inner, &*hooks, host.effect_self(), pid, &reason)?;
        }
    }
    Ok(())
}

pub(crate) fn monitor<H: EffectHost>(
    host: &H,
    pid: &Pid,
) -> Result<ProcessMonitor, ProcessEffectError> {
    let inner = live_node(host)?;
    let id = dreamvm_core_actor::alloc_kernel_ref_id();
    let reference = crate::core_host::homes::local_erl_ref(&inner.node_atom, inner.creation(), id);
    let target = effect_target(inner, pid)?;
    // A remote monitor, and one of an earlier incarnation, is recorded under
    // `nil`, as a BEAM process records one, so `demonitor` finds it; the
    // `*_remote` helper sends the monitor itself.
    let target_raw = match target {
        EffectTarget::Local(raw) => {
            // A missing local target gets an immediate `noproc` DOWN, as in OTP.
            host.push_effect(ProcessEffect::Monitor {
                target: raw,
                monitor_ref: id,
            });
            raw
        }
        EffectTarget::Remote(hooks) => {
            if is_stale_local(inner, pid) {
                let object = inner
                    .encode_detached(pid)
                    .map_err(ProcessEffectError::Encode)?;
                // Record the monitor before queuing `RemoteDown` so the
                // notification cannot fold ahead of monitor registration.
                host.push_effect(ProcessEffect::Monitor {
                    target: RawWord::NIL,
                    monitor_ref: id,
                });
                let _ = inner.dir.send_signal(
                    host.effect_self(),
                    SignalEnvelope::RemoteDown {
                        monitor_ref: id,
                        object,
                        reason: DetachedTerm::immediate(RawWord::atom(inner.dir.atom_noproc)),
                        tag: None,
                    },
                );
            } else {
                monitor_remote(inner, &*hooks, host.effect_self(), pid, id)?;
                host.push_effect(ProcessEffect::Monitor {
                    target: RawWord::NIL,
                    monitor_ref: id,
                });
            }
            RawWord::NIL
        }
    };
    Ok(ProcessMonitor::new(reference, pid.clone(), id, target_raw))
}

pub(crate) fn demonitor<H: EffectHost>(
    host: &H,
    monitor: &ProcessMonitor,
) -> Result<(), ProcessEffectError> {
    let inner = live_node(host)?;
    if monitor.target_raw() == RawWord::NIL
        && let Some(hooks) = inner.dir.subsystems()
    {
        hooks.dist_demonitor_remote(host.effect_self(), monitor.id());
    }
    host.push_effect(ProcessEffect::Demonitor {
        target: monitor.target_raw(),
        monitor_ref: monitor.id(),
    });
    Ok(())
}

pub(crate) fn arm_timer<H: EffectHost, M: BeamEncode>(
    host: &H,
    to: ProcessDest,
    msg: &M,
    delay: Duration,
    wrap_timeout_tuple: bool,
) -> Result<Ref, ProcessEffectError> {
    let inner = live_node(host)?;
    let dest = match to.0 {
        ProcessDestRepr::Named(name) => FiberDest::Named(name),
        ProcessDestRepr::Pid(pid) => {
            local_raw(inner, &pid)?;
            FiberDest::Pid(pid)
        }
        ProcessDestRepr::Handle(handle) => {
            if !Arc::ptr_eq(&handle.node.inner, inner) {
                return Err(ProcessEffectError::ForeignProcessHandle { pid: handle.pid() });
            }
            FiberDest::RawPid(handle.raw_pid())
        }
        ProcessDestRepr::VmPid {
            vm_id,
            raw_pid,
            pid,
        } => {
            if vm_id != inner.vm_id {
                return Err(ProcessEffectError::ForeignProcessHandle { pid });
            }
            FiberDest::VmPid {
                raw_pid,
                pid,
                vm_id,
            }
        }
        ProcessDestRepr::RawPid(raw) => FiberDest::RawPid(raw),
    };
    let det = inner
        .encode_detached(msg)
        .map_err(ProcessEffectError::Encode)?;
    let slab = detached_term_to_slab(&det).map_err(|err| ProcessEffectError::Encode(err.into()))?;
    inner
        .timers
        .arm_for_host(dest, delay, slab, wrap_timeout_tuple)
        .map_err(|err| match err {
            HostTimerError::Stopped => ProcessEffectError::VmStopped,
            HostTimerError::ForeignHandle(pid) => ProcessEffectError::ForeignProcessHandle { pid },
            HostTimerError::WorkerSpawn(io) => ProcessEffectError::TimerWorkerSpawn(io.to_string()),
        })
}

fn own_timer<'h, H: EffectHost>(
    host: &'h H,
    timer: &Ref,
) -> Result<&'h Arc<CoreNodeInner>, ProcessEffectError> {
    let inner = live_node(host)?;
    if timer.node() == &inner.node_atom {
        Ok(inner)
    } else {
        Err(ProcessEffectError::ForeignTimer(timer.clone()))
    }
}

pub(crate) fn cancel_timer<H: EffectHost>(
    host: &H,
    timer: &Ref,
) -> Result<Option<Duration>, ProcessEffectError> {
    own_timer(host, timer)?
        .timers
        .cancel_timer(timer)
        .map_err(|_| ProcessEffectError::VmStopped)
}

pub(crate) fn read_timer<H: EffectHost>(
    host: &H,
    timer: &Ref,
) -> Result<Option<Duration>, ProcessEffectError> {
    own_timer(host, timer)?
        .timers
        .read_timer(timer)
        .map_err(|_| ProcessEffectError::VmStopped)
}

/// Monitors a typed service holds. A service turn runs on the scheduler, so
/// its monitor and exit signals go out at once; the home keeps them to drop each when
/// its `DOWN` arrives and to demonitor the rest when the service exits, as an
/// exiting OTP process removes its monitors.
#[derive(Default)]
pub(crate) struct ServiceMonitors {
    active: std::cell::RefCell<std::collections::HashMap<u64, RawWord>>,
    /// Local monitors removed while active since the scheduler last took them;
    /// the scheduler marks each flushed on the service's process.
    flushed: std::cell::RefCell<Vec<u64>>,
}

impl ServiceMonitors {
    /// Sends `effect` from service `observer` and tracks its monitor.
    pub(crate) fn signal(&self, inner: &CoreNodeInner, observer: RawWord, effect: ProcessEffect) {
        match effect {
            // Distribution carries a remote monitor; only its record is kept here.
            ProcessEffect::Monitor {
                target: RawWord::NIL,
                monitor_ref,
            } => {
                self.active.borrow_mut().insert(monitor_ref, RawWord::NIL);
            }
            ProcessEffect::Monitor {
                target,
                monitor_ref,
            } => {
                let sent = inner.dir.send_signal(
                    target,
                    SignalEnvelope::Monitor {
                        observer,
                        monitor_ref,
                        named_target_atom: 0,
                    },
                );
                if sent {
                    self.active.borrow_mut().insert(monitor_ref, target);
                } else {
                    // OTP delivers an immediate `noproc` DOWN for a dead target.
                    let _ = inner.dir.send_signal(
                        observer,
                        SignalEnvelope::Down {
                            monitor_ref,
                            dead_pid: target,
                            named_target_atom: 0,
                            reason: dreamvm_core_actor::DetachedTerm::immediate(RawWord::atom(
                                inner.dir.atom_noproc,
                            )),
                        },
                    );
                }
            }
            ProcessEffect::Demonitor {
                target,
                monitor_ref,
            } => {
                if self.active.borrow_mut().remove(&monitor_ref).is_some() {
                    self.flushed.borrow_mut().push(monitor_ref);
                    let _ = inner.dir.send_signal(
                        target,
                        SignalEnvelope::Demonitor {
                            observer,
                            monitor_ref,
                        },
                    );
                }
            }
            ProcessEffect::Exit { target, reason } => {
                // `exit(Pid, kill)` cannot be trapped.
                let direct_kill = reason.as_atom() == Some(inner.dir.atom_kill);
                let _ = inner.dir.send_signal(
                    target,
                    SignalEnvelope::Exit {
                        from: observer,
                        reason,
                        linked: false,
                        direct_kill,
                        seq_token: None,
                    },
                );
            }
            // Links would also need the actor's link set to propagate the
            // service's own exit; services do not expose them.
            ProcessEffect::Link { .. } | ProcessEffect::Unlink { .. } => {}
        }
    }

    /// Takes the monitors removed while active since the last call.
    pub(crate) fn take_flushed(&self) -> Vec<u64> {
        core::mem::take(&mut *self.flushed.borrow_mut())
    }

    /// Forgets the monitor whose complete `{'DOWN', Ref, process, Object, Reason}`
    /// notification is `msg`: `Ref` is a monitor held here and `Object` is the
    /// process it watches. A tuple that only starts like one, or names another
    /// object, is a message.
    pub(crate) fn forget_down(&self, heap: &dreamvm_core_heap::RegionOwner, msg: RawWord) {
        if self.active.borrow().is_empty() || msg.tag() != dreamvm_core_word::TAG_TUPLE {
            return;
        }
        let parts = heap
            .with_turn_read(msg, |read, word| {
                if read.tuple_arity(word)? != 5 {
                    return None;
                }
                let atom_at = |index| read.tuple_element_1based(word, index)?.raw().as_atom();
                if atom_at(1)? != dreamvm_core_word::ATOM_DOWN
                    || atom_at(3)? != dreamvm_core_word::ATOM_PROCESS
                {
                    return None;
                }
                Some((
                    read.tuple_element_1based(word, 2)?.raw(),
                    read.tuple_element_1based(word, 4)?.raw(),
                ))
            })
            .flatten();
        let Some((reference, object)) = parts else {
            return;
        };
        let Some(id) = dreamvm_core_actor::read_local_ref_id(heap, reference) else {
            return;
        };
        let mut active = self.active.borrow_mut();
        let Some(&target) = active.get(&id) else {
            return;
        };
        // A local monitor names its target's pid. A remote one, or one of an
        // earlier incarnation, is recorded under `nil` and names an external
        // pid or a `{Name, Node}`, never an immediate.
        let names_target = if target == RawWord::NIL {
            matches!(
                object.tag(),
                dreamvm_core_word::TAG_BOXED | dreamvm_core_word::TAG_TUPLE
            )
        } else {
            object == target
        };
        if names_target {
            active.remove(&id);
        }
    }

    /// Demonitors everything still held by exiting service `observer`: a local
    /// monitor at its target, a distributed one at distribution, which holds it.
    pub(crate) fn release(&self, inner: &CoreNodeInner, observer: RawWord) {
        for (monitor_ref, target) in self.active.borrow_mut().drain() {
            if target == RawWord::NIL {
                if let Some(hooks) = inner.dir.subsystems() {
                    hooks.dist_demonitor_remote(observer, monitor_ref);
                }
            } else {
                let _ = inner.dir.send_signal(
                    target,
                    SignalEnvelope::Demonitor {
                        observer,
                        monitor_ref,
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_word::{ATOM_DOWN, ATOM_PROCESS, TAG_TUPLE};
    use erly_symbols::Atom;

    fn tuple(heap: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
        heap.reserve_young(elems.len() + 1);
        let idx = heap.young_top;
        heap.young[idx] = RawWord::tuple_header(elems.len());
        heap.young[idx + 1..idx + 1 + elems.len()].copy_from_slice(elems);
        heap.young_top = idx + 1 + elems.len();
        RawWord::direct(TAG_TUPLE, dreamvm_core_word::SPACE_YOUNG, idx)
    }

    fn held(monitor_ref: u64, target: RawWord) -> ServiceMonitors {
        let monitors = ServiceMonitors::default();
        monitors.active.borrow_mut().insert(monitor_ref, target);
        monitors
    }

    /// Only a complete `{'DOWN', Ref, process, Object, Reason}` of the process a
    /// monitor watches retires it; an ordinary message that starts like one, or
    /// names another object, leaves it held.
    #[test]
    fn forget_down_needs_the_complete_notification_of_the_watched_process() {
        let mut heap = RegionOwner::with_capacity(64, 8);
        let reference = dreamvm_core_actor::alloc_local_ref_on_owner(&mut heap, 7);
        let down = RawWord::atom(ATOM_DOWN);
        let process = RawWord::atom(ATOM_PROCESS);
        let error = RawWord::atom(dreamvm_core_word::ATOM_ERROR);
        let watched = RawWord::local_pid(0, 1, 5);
        let other = RawWord::local_pid(0, 1, 6);

        let monitors = held(7, watched);
        for forged in [
            tuple(&mut heap, &[down, reference]),
            tuple(&mut heap, &[down, reference, process, watched]),
            tuple(&mut heap, &[down, reference, error, watched, error]),
            tuple(&mut heap, &[error, reference, process, watched, error]),
            tuple(&mut heap, &[down, reference, process, error, error]),
            tuple(&mut heap, &[down, reference, process, other, error]),
        ] {
            monitors.forget_down(&heap, forged);
            assert!(monitors.active.borrow().contains_key(&7));
        }

        let complete = tuple(&mut heap, &[down, reference, process, watched, error]);
        monitors.forget_down(&heap, complete);
        assert!(monitors.active.borrow().is_empty());
    }

    /// A monitor recorded under `nil` (remote, or an earlier incarnation) names
    /// an external pid or `{Name, Node}`, so an atom or a local pid does not
    /// retire it.
    #[test]
    fn forget_down_of_a_remote_monitor_needs_a_remote_object() {
        let mut heap = RegionOwner::with_capacity(64, 8);
        let reference = dreamvm_core_actor::alloc_local_ref_on_owner(&mut heap, 7);
        let down = RawWord::atom(ATOM_DOWN);
        let process = RawWord::atom(ATOM_PROCESS);
        let error = RawWord::atom(dreamvm_core_word::ATOM_ERROR);

        let monitors = held(7, RawWord::NIL);
        for forged in [error, RawWord::local_pid(0, 1, 5), RawWord::small(1)] {
            let msg = tuple(&mut heap, &[down, reference, process, forged, error]);
            monitors.forget_down(&heap, msg);
            assert!(monitors.active.borrow().contains_key(&7));
        }

        let named = tuple(&mut heap, &[error, error]);
        let msg = tuple(&mut heap, &[down, reference, process, named, error]);
        monitors.forget_down(&heap, msg);
        assert!(monitors.active.borrow().is_empty());
    }

    /// The selector every context shares answers a pid of this node's earlier
    /// incarnation as a dead process, without distribution; a pid of another
    /// node still needs distribution.
    #[test]
    fn effect_target_classifies_an_earlier_incarnation_without_distribution() {
        let vm = crate::Vm::start_blocking(crate::VmConfig::new()).expect("VM boots");
        let inner = &vm.node().core.inner;
        let here = inner.node_atom.clone();
        let stale = Pid::new(here.clone(), 7, 0, inner.creation().wrapping_add(1));
        let live = Pid::new(here, 7, 0, inner.creation());
        let elsewhere = Pid::new(Atom::known("other@nowhere"), 7, 0, inner.creation());

        assert!(matches!(
            effect_target(inner, &live),
            Ok(EffectTarget::Local(_))
        ));
        let Ok(EffectTarget::Remote(hooks)) = effect_target(inner, &stale) else {
            panic!("a stale pid is answered without distribution");
        };
        assert!(!hooks.dist_is_alive());
        assert!(matches!(
            effect_target(inner, &elsewhere),
            Err(ProcessEffectError::RemoteUnsupported { .. })
        ));
        assert_eq!(vm.stop_blocking(), crate::ShutdownOutcome::Drained);
    }

    /// A pid reads the flags of its own process only: a recycled slot, a pid of
    /// an older generation, and a pid naming no slot do not trap.
    #[test]
    fn pid_traps_exits_reads_only_the_live_generation() {
        let dir = PidSlotDirectory::new(1, 1, 2, 3);
        let (_, pid, _) = dir.reserve_pid_on(0);
        assert!(!pid_traps_exits(&dir, pid));

        let (shard, generation, slot_idx) = pid.as_pid().expect("a pid");
        let slot = dir.shards[shard as usize]
            .slot_arc(slot_idx)
            .expect("slot exists");
        slot.proc_flags_bits
            .store(dreamvm_core_actor::PROC_FLAG_TRAP_EXIT, Ordering::Release);
        assert!(pid_traps_exits(&dir, pid));
        let older = RawWord::local_pid(shard, generation.wrapping_sub(1) & 0x3FFF, slot_idx);
        assert!(!pid_traps_exits(&dir, older));
        assert!(!pid_traps_exits(
            &dir,
            RawWord::local_pid(shard, generation, slot_idx + 100)
        ));

        // The slot is recycled: its flags now belong to the next process.
        dir.release_pid(pid);
        let (_, next, _) = dir.reserve_pid_on(0);
        let (_, next_gen, next_idx) = next.as_pid().expect("a pid");
        assert!(next_idx != slot_idx || next_gen != generation);
        slot.proc_flags_bits
            .store(dreamvm_core_actor::PROC_FLAG_TRAP_EXIT, Ordering::Release);
        assert!(
            !pid_traps_exits(&dir, pid),
            "the released pid must not read its slot's later flags"
        );
    }
}
