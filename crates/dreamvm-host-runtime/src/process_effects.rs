//! Links, monitors, exit signals, and timers for Rust process contexts.
//!
//! These follow `erlang:link/1`, `unlink/1`, `exit/2`, `monitor/2`,
//! `demonitor/1`, `send_after/3`, `start_timer/3`, `cancel_timer/1`, and
//! `read_timer/1`. Links, monitors, and exits travel in the same queue as the
//! process's messages, so a send followed by an exit arrives in that order.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use dreamvm_core_actor::ProcessEffect;
use dreamvm_core_word::RawWord;
use dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word;
use dreamvm_fiber::{FiberDest, FiberTimerProvider};
use dreamvm_nif::core_codec::{BeamEncode, CoreEncodeError};
use erly_symbols::{Pid, Ref};

use crate::core_host::CoreDest;
use crate::core_host::homes::{CoreNodeInner, detached_term_to_slab};
use crate::sdk::IntoStopReason;

/// A monitor from [`AsyncCtx::monitor`](crate::AsyncCtx::monitor) or
/// [`ThreadCtx::monitor`](crate::ThreadCtx::monitor).
///
/// Its [`reference`](Self::reference) is the `Ref` in the
/// `{'DOWN', Ref, process, Pid, Reason}` message the process receives.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProcessMonitor {
    reference: Ref,
    target: Pid,
    id: u64,
    target_raw: RawWord,
}

impl ProcessMonitor {
    /// The monitor reference.
    #[must_use]
    pub const fn reference(&self) -> &Ref {
        &self.reference
    }

    /// The monitored process.
    #[must_use]
    pub const fn target(&self) -> &Pid {
        &self.target
    }
}

/// Why a link, monitor, exit, or timer operation failed.
#[derive(Debug, thiserror::Error)]
pub enum ProcessEffectError {
    /// The VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// `link/1` to a process that does not exist, from a process that does
    /// not trap exits (OTP raises `noproc`).
    #[error("process {pid} does not exist")]
    NoProcess {
        /// The missing process.
        pid: Pid,
    },
    /// The process is on another node and this VM has no distribution.
    #[error("{pid} is on another node")]
    RemoteUnsupported {
        /// The remote process.
        pid: Pid,
    },
    /// The timer reference was not created by this VM.
    #[error("timer {0:?} does not belong to this VM")]
    ForeignTimer(Ref),
    /// The timer message or exit reason could not be encoded.
    #[error("encode error: {0}")]
    Encode(#[source] CoreEncodeError),
}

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

pub(crate) fn link<H: EffectHost>(host: &H, pid: &Pid) -> Result<(), ProcessEffectError> {
    let inner = live_node(host)?;
    let target = local_raw(inner, pid)?;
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
    let target = local_raw(inner, pid)?;
    host.push_effect(ProcessEffect::Unlink { target });
    Ok(())
}

pub(crate) fn exit<H: EffectHost>(
    host: &H,
    pid: &Pid,
    reason: impl IntoStopReason,
) -> Result<(), ProcessEffectError> {
    let inner = live_node(host)?;
    let target = local_raw(inner, pid)?;
    let reason = inner
        .encode_detached(&reason.into_stop_reason())
        .map_err(ProcessEffectError::Encode)?;
    host.push_effect(ProcessEffect::Exit { target, reason });
    Ok(())
}

pub(crate) fn monitor<H: EffectHost>(
    host: &H,
    pid: &Pid,
) -> Result<ProcessMonitor, ProcessEffectError> {
    let inner = live_node(host)?;
    let target_raw = local_raw(inner, pid)?;
    let id = dreamvm_core_actor::alloc_kernel_ref_id();
    let words = [id as u32, (id >> 32) as u32, 0];
    let reference = Ref::new(inner.node_atom.clone(), inner.creation(), &words)
        .expect("a three-word local reference is valid");
    // A missing target gets an immediate `noproc` DOWN, as in OTP.
    host.push_effect(ProcessEffect::Monitor {
        target: target_raw,
        monitor_ref: id,
    });
    Ok(ProcessMonitor {
        reference,
        target: pid.clone(),
        id,
        target_raw,
    })
}

pub(crate) fn demonitor<H: EffectHost>(
    host: &H,
    monitor: &ProcessMonitor,
) -> Result<(), ProcessEffectError> {
    live_node(host)?;
    host.push_effect(ProcessEffect::Demonitor {
        target: monitor.target_raw,
        monitor_ref: monitor.id,
    });
    Ok(())
}

pub(crate) fn arm_timer<H: EffectHost, M: BeamEncode>(
    host: &H,
    to: CoreDest,
    msg: &M,
    delay: Duration,
    wrap_timeout_tuple: bool,
) -> Result<Ref, ProcessEffectError> {
    let inner = live_node(host)?;
    let dest = match to {
        CoreDest::Named(name) => FiberDest::Named(name),
        CoreDest::Pid(pid) => {
            local_raw(inner, &pid)?;
            FiberDest::Pid(pid)
        }
        CoreDest::RawPid(raw) => FiberDest::RawPid(raw),
    };
    let det = inner
        .encode_detached(msg)
        .map_err(ProcessEffectError::Encode)?;
    let slab = detached_term_to_slab(&det).ok_or(ProcessEffectError::VmStopped)?;
    inner
        .timers
        .arm_for_host(dest, delay, slab, wrap_timeout_tuple)
        .map_err(|_| ProcessEffectError::VmStopped)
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
/// its monitor signals go out at once; the home keeps them to drop each when
/// its `DOWN` arrives and to demonitor the rest when the service exits, as an
/// exiting OTP process removes its monitors.
#[derive(Default)]
pub(crate) struct ServiceMonitors(std::cell::RefCell<std::collections::HashMap<u64, RawWord>>);

impl ServiceMonitors {
    /// Sends `effect` from service `observer` and tracks its monitor.
    pub(crate) fn signal(&self, inner: &CoreNodeInner, observer: RawWord, effect: ProcessEffect) {
        use dreamvm_core_actor::SignalEnvelope;
        match effect {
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
                    self.0.borrow_mut().insert(monitor_ref, target);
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
                if self.0.borrow_mut().remove(&monitor_ref).is_some() {
                    let _ = inner.dir.send_signal(
                        target,
                        SignalEnvelope::Demonitor {
                            observer,
                            monitor_ref,
                        },
                    );
                }
            }
            // Services expose only monitors; links would also need the
            // actor's link set to propagate the service's own exit.
            ProcessEffect::Link { .. }
            | ProcessEffect::Unlink { .. }
            | ProcessEffect::Exit { .. } => {}
        }
    }

    /// Forgets the monitor whose `{'DOWN', Ref, process, _, _}` is `msg`.
    pub(crate) fn forget_down(&self, heap: &dreamvm_core_heap::RegionOwner, msg: RawWord) {
        if self.0.borrow().is_empty() || msg.tag() != dreamvm_core_word::TAG_TUPLE {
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
            self.0.borrow_mut().remove(&id);
        }
    }

    /// Demonitors everything still held by exiting service `observer`.
    pub(crate) fn release(&self, inner: &CoreNodeInner, observer: RawWord) {
        for (monitor_ref, target) in self.0.borrow_mut().drain() {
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
