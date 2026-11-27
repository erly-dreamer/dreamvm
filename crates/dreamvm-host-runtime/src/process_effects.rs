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
    CoreSubsystemHooks, DetachedTerm, ProcessEffect, RemoteLink, SignalEnvelope,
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
    /// A process on another node, reached through distribution.
    Remote(Arc<dyn CoreSubsystemHooks>),
}

/// Resolves `pid`: a pid on another node needs this VM to run distribution.
pub(crate) fn effect_target(
    inner: &CoreNodeInner,
    pid: &Pid,
) -> Result<EffectTarget, ProcessEffectError> {
    if let Some(raw) = erly_pid_to_local_raw_word(pid, inner.node_atom.as_str(), inner.creation()) {
        return Ok(EffectTarget::Local(raw));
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
/// for a remote pid.
pub(crate) fn link_remote(
    inner: &CoreNodeInner,
    hooks: &dyn CoreSubsystemHooks,
    me: RawWord,
    trap_exit: bool,
    pid: &Pid,
) -> Result<(), ProcessEffectError> {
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
    let mut heap = RegionOwner::with_capacity(16, 8);
    let pid_w = inner
        .encode_on(pid, &mut heap)
        .map_err(ProcessEffectError::Encode)?;
    hooks
        .dist_monitor_remote(me, pid_w, monitor_ref, None, &mut heap, &inner.atoms)
        .map_err(|_| ProcessEffectError::RemoteUnsupported { pid: pid.clone() })
}

/// Whether the process at `raw` has `trap_exit` set.
fn traps_exits(inner: &CoreNodeInner, raw: RawWord) -> bool {
    raw.as_pid()
        .and_then(|(shard, _, slot)| inner.dir.shards.get(shard as usize)?.slot_arc(slot))
        .is_some_and(|slot| {
            slot.proc_flags_bits.load(Ordering::Acquire) & dreamvm_core_actor::PROC_FLAG_TRAP_EXIT
                != 0
        })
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
    let target = effect_target(inner, pid)?;
    let id = dreamvm_core_actor::alloc_kernel_ref_id();
    let words = [id as u32, (id >> 32) as u32, 0];
    let reference = Ref::new(inner.node_atom.clone(), inner.creation(), &words)
        .expect("a three-word local reference is valid");
    // A remote monitor is recorded under `nil`, as a BEAM process records one,
    // so `demonitor` finds it; distribution sends the monitor itself.
    let target_raw = match target {
        EffectTarget::Local(raw) => raw,
        EffectTarget::Remote(hooks) => {
            monitor_remote(inner, &*hooks, host.effect_self(), pid, id)?;
            RawWord::NIL
        }
    };
    // A missing local target gets an immediate `noproc` DOWN, as in OTP.
    host.push_effect(ProcessEffect::Monitor {
        target: target_raw,
        monitor_ref: id,
    });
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
    let slab = detached_term_to_slab(&det).ok_or(ProcessEffectError::VmStopped)?;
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

    /// Forgets the monitor whose `{'DOWN', Ref, process, _, _}` is `msg`.
    pub(crate) fn forget_down(&self, heap: &dreamvm_core_heap::RegionOwner, msg: RawWord) {
        if self.active.borrow().is_empty() || msg.tag() != dreamvm_core_word::TAG_TUPLE {
            return;
        }
        let reference = heap
            .with_turn_read(msg, |read, word| {
                let tag = read.tuple_element_1based(word, 1)?;
                if tag.raw() != RawWord::atom(dreamvm_core_word::ATOM_DOWN) {
                    return None;
                }
                Some(read.tuple_element_1based(word, 2)?.raw())
            })
            .flatten();
        if let Some(id) = reference.and_then(|r| dreamvm_core_actor::read_local_ref_id(heap, r)) {
            self.active.borrow_mut().remove(&id);
        }
    }

    /// Demonitors everything still held by exiting service `observer`.
    pub(crate) fn release(&self, inner: &CoreNodeInner, observer: RawWord) {
        for (monitor_ref, target) in self.active.borrow_mut().drain() {
            let _ = inner.dir.send_signal(
                target,
                dreamvm_core_actor::SignalEnvelope::Demonitor {
                    observer,
                    monitor_ref,
                },
            );
        }
    }
}
