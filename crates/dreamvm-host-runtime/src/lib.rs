//! Compose DREAM's scheduler, process homes, and host services into an
//! embeddable runtime.
//!
//! [`Vm`] owns one local scheduler and its resources; [`Node`] is the
//! cloneable handle host tasks use to call, send, spawn, and introspect
//! processes in that VM. This crate is the runtime integration layer: it wires
//! the scheduler, mailbox, codec, native process homes, and host adapters
//! together and exposes the typed surface the facade re-exports.
//!
//! Most application authors do not use this crate directly. The application
//! API called `Node`, `Vm`, and `ProcessHandle` is re-exported by the
//! `dreamvm-native` facade, which curates the author-facing surface and hides
//! most runtime plumbing. Depend on `dreamvm-host-runtime` directly for VM
//! assembly, custom host adapters, and focused integration tests.
//!
//! # Example
//!
//! Boot one VM from a [`VmConfig`], hand out clones of its [`Node`], and stop
//! it with an explicit graceful drain:
//!
//! ```no_run
//! use dreamvm_host_runtime::{Vm, VmConfig, ShutdownOutcome};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let vm = Vm::start(VmConfig::new()).await?;
//! let node = vm.node().clone();
//! // Spawn native processes or make VM calls through `node`.
//! drop(node);
//! assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
//! # Ok(())
//! # }
//! ```
//!
//! The blocking lifecycle methods run on ordinary OS threads and in
//! `tokio::task::spawn_blocking`. A direct blocking call from a multi-thread
//! Tokio task hands its worker off; a direct blocking call on a current-thread
//! runtime, a DREAM scheduler slot, or a fiber panics. Prefer the async
//! methods in async code.
//!
//! # Background
//!
//! A BEAM process is a lightweight isolated task with its own mailbox and
//! scheduler-owned state. DREAM hosts Rust code as such processes through
//! three homes: a Tokio task (`ProcessSpec::async_task`), a bounded OS thread
//! (`ProcessSpec::thread`), and a VM-owned stackful fiber
//! (`ProcessSpec::fiber`). Off-scheduler work never borrows scheduler state
//! directly: it submits effects over bounded channels and reads authoritative
//! state through explicit query channels.
//!
//! # Main entry points
//!
//! - [`Vm`] and [`VmConfig`] boot and own a local runtime; [`Vm::stop`] runs a
//!   bounded graceful drain.
//! - [`Node`] is the cloneable off-VM handle for calls, sends, eval,
//!   spawning, and introspection.
//! - [`ProcessHandle`] and [`SupervisorHandle`] address a live process or
//!   supervisor tree.
//! - [`dreamvm_nif::OwnedTerm`] retains an arbitrary value across tasks or
//!   threads. Consume it with [`Node::send_owned`] or
//!   [`ProcessHandle::send_owned`] to avoid encoding it again; create a
//!   VM-owned correlation reference with [`Node::make_ref`].
//! - [`ServiceSpec`] and [`SupervisorSpec`] describe typed gen_servers and
//!   Rust supervision trees.
//! - [`ProcessSpec`] selects a process home for a typed native process.
//!
//! # Cancellation
//!
//! Each async public method documents its drop semantics in a `# Cancellation`
//! section. In summary: spawn futures reap an unclaimed child; call and wait
//! futures remove their reply alias or BEAM monitor without stopping the
//! target; send, cast, and detached-reply futures abandon the message if
//! dropped before VM ingress accepts it, and cannot recall an accepted
//! message; and [`Vm::stop`] runs to completion once polled even if the
//! awaiter is dropped.
//!
//! # Features
//!
//! The default `beam` feature includes BEAM execution and implies
//! `native-processes`. To compile only DREAM's Rust process model, disable
//! default features and enable `native-processes`:
//!
//! ```toml
//! # From a sibling DREAM checkout; the crates are not published yet.
//! dreamvm-host-runtime = { path = "../dreamvm/crates/dreamvm-host-runtime", default-features = false, features = ["native-processes"] }
//! ```
//!
//! That build retains pids, mailboxes, links, monitors, supervision, and the
//! async-task, OS-thread, and scheduler-fiber process homes. It omits bytecode
//! execution, BIF implementations, ETS and port runtime support, distribution,
//! code loading, and runtime bundles.
//!
//! Mutable process state stays scheduler-owned. Off-scheduler tasks submit
//! effects over bounded channels and use explicit query channels for the small
//! set of authoritative reads they need.

#![forbid(unsafe_code)]

#[cfg(not(any(feature = "native-processes", feature = "beam")))]
compile_error!("enable either the `native-processes` feature or the additive `beam` feature");

// Registration macros expand through `$crate`, so downstream SDK users do not
// need to depend on inventory themselves.
#[doc(hidden)]
#[cfg(feature = "beam")]
pub use inventory;

#[doc(hidden)]
pub mod blocking;
mod boot_error;
#[cfg(feature = "beam")]
mod child_commands;
#[cfg(feature = "beam")]
mod code_host;
#[cfg(feature = "beam")]
mod command;
#[cfg(feature = "beam")]
mod embed;
#[cfg(not(feature = "beam"))]
#[path = "native_embed.rs"]
mod embed;
#[cfg(feature = "beam")]
mod erpc_host;
#[cfg(feature = "beam")]
mod error;
#[cfg(feature = "beam")]
mod file_host;
mod gen_server_host;
mod gen_supervisor_host;
#[cfg(feature = "beam")]
mod global_host;
#[cfg(feature = "beam")]
mod handle;
mod hibernate;
#[cfg(feature = "beam")]
mod io_host;
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
mod native_spawn_host;
#[cfg(feature = "beam")]
mod native_validation;
#[cfg(feature = "beam")]
mod net_kernel_host;
mod node;
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
mod os_mon_host;
mod process_tier;
pub mod raw_gen_server;
#[doc(hidden)]
pub mod runtime_assembly;
mod scheduler_runtime;
#[cfg(feature = "beam")]
mod scheduler_topology;
mod service_spec;
mod service_start;
mod supervise;
mod supervisor_spec;
#[cfg(feature = "beam")]
mod task;
mod typed_gen_server;

/// Process-home marker payloads inferred by [`ProcessSpec`] constructors.
///
/// These types have a public path so compiler diagnostics never expose a
/// private implementation module. Authors normally do not name them.
#[doc(hidden)]
pub mod home {
    /// A process backed by a Tokio task.
    pub struct AsyncTask {
        pub(crate) body: crate::process_tier::AsyncBody,
    }

    /// A process backed by a bounded-pool OS thread.
    pub struct Thread {
        pub(crate) body: crate::process_tier::ThreadBody,
    }

    /// A process backed by a VM-owned stackful fiber.
    pub struct Fiber {
        pub(crate) body: crate::process_tier::FiberBody,
        pub(crate) stack_bytes: Option<usize>,
    }
}

// The code_server query host and its boot installer.
#[cfg(feature = "beam")]
pub use child_commands::{
    ChildCommandGuard, ChildCommandInstallError, ChildCommandPolicy, ChildCommandPolicyError,
    DREAM_COMPAT_COMMANDS, install_child_commands,
};
#[cfg(feature = "beam")]
pub use code_host::{CodeHostInbound, SupervisedCodeHost, install_code_host};
#[cfg(feature = "beam")]
pub use command::{HostCommand, HostEvent};
// The erpc spawn-request host. `ErpcCall` is the decoded
// `erpc:execute_call/4` request received by the async handler.
#[cfg(feature = "beam")]
pub use erpc_host::{
    ErpcCall, ErpcHostHandle, ErpcHostInbound, SupervisedErpcHost, install_erpc_host,
};
#[cfg(feature = "beam")]
pub use error::HostRuntimeError;
#[cfg(feature = "beam")]
pub use file_host::{
    FileDeviceDriver, FileHostInbound, SubstrateWiring, SupervisedFileHost, install_file_server_2,
};
/// Scheduler-side channels and shared tables used to start a native host.
#[cfg(not(feature = "beam"))]
pub struct SubstrateWiring {
    /// Trusted native-host effect lane.
    pub host_op_tx: dreamvm_node_substrate::HostOpSender,
    /// VM-scoped pid generator.
    pub pid_gen: std::sync::Arc<dreamvm_process::PidGenerator>,
    /// VM-scoped atom table.
    pub atom_table: std::sync::Arc<dreamvm_atom_table::AtomTable>,
    /// Optional authoritative process-query lane.
    pub query_tx: Option<std::sync::mpsc::Sender<dreamvm_node_substrate::SubstrateQuery>>,
}

#[derive(Clone)]
pub(crate) enum RuntimeHostEffects {
    Trusted(dreamvm_node_substrate::HostOpSender),
    Resident(dreamvm_node_substrate::ResidentHostEffects),
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_host_send_source(source: dreamvm_node_substrate::SelectedHostSendSource) {
    let Some(incident) = source.retire_with_incident() else {
        return;
    };
    if let Err(replacement) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(replacement);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_native_exit_source(source: dreamvm_node_substrate::SelectedNativeExitSource) {
    let Some(incident) = source.retire_with_incident() else {
        return;
    };
    if let Err(replacement) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(replacement);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_node_reply_source(source: dreamvm_messaging::SelectedNodeReplySource) {
    let Some(incident) = source.retire_with_incident() else {
        return;
    };
    if let Err(replacement) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(replacement);
    }
}

impl RuntimeHostEffects {
    pub(crate) fn trusted(sender: dreamvm_node_substrate::HostOpSender) -> Self {
        Self::Trusted(sender)
    }

    pub(crate) fn resident(effects: dreamvm_node_substrate::ResidentHostEffects) -> Self {
        Self::Resident(effects)
    }

    pub(crate) fn identity_domain(&self) -> &dreamvm_term::VmIdentityDomain {
        match self {
            Self::Trusted(sender) => sender.identity_domain(),
            Self::Resident(effects) => effects.identity_domain(),
        }
    }

    pub(crate) fn live_node(&self) -> erly_symbols::NodeName {
        match self {
            Self::Trusted(sender) => sender.live_node(),
            Self::Resident(effects) => effects.live_node(),
        }
    }

    pub(crate) fn reply_scope(&self) -> &dreamvm_messaging::ReplyScope {
        match self {
            Self::Trusted(sender) => sender.reply_scope(),
            Self::Resident(effects) => effects.reply_scope(),
        }
    }

    fn effects_for(&self, pid: &dreamvm_term::Pid) -> dreamvm_node_substrate::ResidentHostEffects {
        match self {
            Self::Trusted(sender) => dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
                sender.clone(),
                pid.clone(),
            )
            .expect("a host task route starts after exact resident publication"),
            Self::Resident(effects) => {
                debug_assert_eq!(effects.pid(), pid);
                effects.clone()
            }
        }
    }

    pub(crate) fn terminal_producer_exit_route(
        &self,
        pid: &dreamvm_term::Pid,
    ) -> supervise::HostExitRoute {
        supervise::HostExitRoute::terminal_producer_for_resident(self.effects_for(pid))
    }

    pub(crate) fn auxiliary_exit_route(&self, pid: &dreamvm_term::Pid) -> supervise::HostExitRoute {
        supervise::HostExitRoute::auxiliary(self.effects_for(pid))
    }

    pub(crate) fn into_substrate(
        self,
        pid_gen: std::sync::Arc<dreamvm_process::PidGenerator>,
        atom_table: std::sync::Arc<dreamvm_atom_table::AtomTable>,
        pid: dreamvm_term::Pid,
    ) -> dreamvm_node_substrate::DreamSubstrateTx {
        match self {
            Self::Trusted(sender) => dreamvm_node_substrate::DreamSubstrateTx::with_self_pid(
                sender, pid_gen, atom_table, pid,
            ),
            Self::Resident(effects) => {
                debug_assert_eq!(effects.pid(), &pid);
                dreamvm_node_substrate::DreamSubstrateTx::with_resident(
                    effects, pid_gen, atom_table,
                )
            }
        }
    }

    pub(crate) fn send(
        &self,
        op: dreamvm_node_substrate::HostOp,
    ) -> Result<(), dreamvm_node_substrate::HostOpSendError> {
        use dreamvm_node_substrate::{HostOp, ResidentHostOp};
        let Self::Resident(effects) = self else {
            let Self::Trusted(sender) = self else {
                unreachable!()
            };
            return sender.send(op);
        };
        let resident = effects.pid();
        let op = match op {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::Reply { from, to, msg } if &from == resident => {
                ResidentHostOp::Reply { to, msg }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::Send { from, dest, msg } if &from == resident => {
                ResidentHostOp::Send { dest, msg }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::LargestProcessMemory { requester, tag } if &requester == resident => {
                ResidentHostOp::LargestProcessMemory { tag }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::TerminateLocal { pid, reason } if &pid == resident => {
                ResidentHostOp::TerminateSelf { reason }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::BeginHostedExit { pid, reason } if &pid == resident => {
                ResidentHostOp::BeginHostedExit { reason }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::CompleteHostedExit { pid, reason } if &pid == resident => {
                ResidentHostOp::CompleteHostedExit { reason }
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::CompleteHostedExitOwned { pid } if &pid == resident => {
                ResidentHostOp::CompleteHostedExitOwned
            }
            HostOp::SupervisedHostTaskStopped { pid, role, outcome } if &pid == resident => {
                ResidentHostOp::SupervisedHostTaskStopped { role, outcome }
            }
            HostOp::Monitor {
                from,
                target,
                ref_,
                deferred,
                ack,
            } if &from == resident => ResidentHostOp::Monitor {
                target,
                ref_,
                deferred,
                ack,
            },
            HostOp::CommitMonitor { from, target, ref_ } if &from == resident => {
                ResidentHostOp::CommitMonitor { target, ref_ }
            }
            HostOp::Demonitor { from, ref_, ack } if &from == resident => {
                ResidentHostOp::Demonitor { ref_, ack }
            }
            HostOp::Link {
                from,
                to,
                deferred,
                ack,
            } if &from == resident => ResidentHostOp::Link { to, deferred, ack },
            HostOp::CommitLink { from, to } if &from == resident => {
                ResidentHostOp::CommitLink { to }
            }
            HostOp::Unlink { from, to, ack } if &from == resident => {
                ResidentHostOp::Unlink { to, ack }
            }
            HostOp::MonitorNodes { subscriber, ack } if &subscriber == resident => {
                ResidentHostOp::MonitorNodes { ack }
            }
            HostOp::TrapSignal {
                subscriber,
                signal,
                ack,
            } if &subscriber == resident => ResidentHostOp::TrapSignal { signal, ack },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::Exit {
                from,
                to,
                reason,
                ack,
            } if &from == resident => ResidentHostOp::Exit { to, reason, ack },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ApplyMfa {
                device_pid,
                token,
                module,
                function,
                args,
            } if &device_pid == resident => ResidentHostOp::ApplyMfa {
                token,
                module,
                function,
                args,
            },
            #[cfg(feature = "term-heap-kernel-migration")]
            HostOp::ApplyMfa {
                device_pid,
                token,
                source,
            } if &device_pid == resident => ResidentHostOp::ApplyMfa { token, source },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ArmNativeTimer {
                ref_,
                dest,
                after_ms,
                msg,
                wrapped,
                deferred,
                ack,
            } => ResidentHostOp::ArmNativeTimer {
                ref_,
                dest,
                after_ms,
                msg,
                wrapped,
                deferred,
                ack,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::CommitNativeTimer { ref_ } => ResidentHostOp::CommitNativeTimer { ref_ },
            HostOp::ArmSubstrateTimer {
                owner,
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            } if &owner == resident => ResidentHostOp::ArmSubstrateTimer {
                dest,
                after_ms,
                msg,
                wrapped,
                ack,
            },
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::CancelNativeTimer { ref_, ack } => {
                ResidentHostOp::CancelNativeTimer { ref_, ack }
            }
            HostOp::CancelSubstrateTimer { owner, ref_, ack } if &owner == resident => {
                ResidentHostOp::CancelSubstrateTimer { ref_, ack }
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            HostOp::ReadNativeTimer { ref_, ack } => ResidentHostOp::ReadNativeTimer { ref_, ack },
            _ => return Err(dreamvm_node_substrate::HostOpSendError),
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            effects.send(op)
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            effects.send_recovering(op).map_err(|rejected| {
                rejected.into_op().reject_process_gone();
                dreamvm_node_substrate::HostOpSendError
            })
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn send_selected_host_source(
        &self,
        subject: dreamvm_term::Pid,
        dest: dreamvm_node_substrate::SendDest,
        source: dreamvm_node_substrate::SelectedHostSendSource,
    ) -> Result<(), dreamvm_node_substrate::SelectedHostSendSource> {
        match self {
            Self::Trusted(sender) => sender.send_selected_host_source(subject, dest, source),
            Self::Resident(effects) if effects.pid() == &subject => {
                effects.send_selected_host_source(dest, source)
            }
            Self::Resident(_) => Err(source),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_selected_native_timer_source(
        &self,
        subject: dreamvm_term::Pid,
        ref_: dreamvm_term::Ref,
        destination: dreamvm_node_substrate::SelectedNativeTimerDestination,
        after_ms: u64,
        source: dreamvm_node_substrate::SelectedHostSendSource,
        wrapped: bool,
        deferred: bool,
        ack: Option<dreamvm_node_substrate::ProcessEffectAck>,
    ) -> Result<(), dreamvm_node_substrate::SelectedHostSendSource> {
        match self {
            Self::Trusted(sender) => sender.send_selected_native_timer_source(
                subject,
                ref_,
                destination,
                after_ms,
                source,
                wrapped,
                deferred,
                ack,
            ),
            Self::Resident(effects) if effects.pid() == &subject => effects
                .send_selected_native_timer_source(
                    ref_,
                    destination,
                    after_ms,
                    source,
                    wrapped,
                    deferred,
                    ack,
                ),
            Self::Resident(_) => {
                if let Some(ack) = ack {
                    ack.complete(Err(dreamvm_node_substrate::ProcessEffectError::ProcessGone));
                }
                Err(source)
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn send_selected_native_timer_commit(
        &self,
        subject: dreamvm_term::Pid,
        ref_: dreamvm_term::Ref,
    ) -> Result<(), dreamvm_node_substrate::HostOpSendError> {
        match self {
            Self::Trusted(sender) => sender.send_selected_native_timer_commit(subject, ref_),
            Self::Resident(effects) if effects.pid() == &subject => {
                effects.send_selected_native_timer_commit(ref_)
            }
            Self::Resident(_) => Err(dreamvm_node_substrate::HostOpSendError),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn send_selected_native_timer_access(
        &self,
        subject: dreamvm_term::Pid,
        ref_: dreamvm_term::Ref,
        cancel: bool,
        ack: Option<dreamvm_node_substrate::ProcessEffectAck>,
    ) -> Result<(), dreamvm_node_substrate::HostOpSendError> {
        match self {
            Self::Trusted(sender) => {
                sender.send_selected_native_timer_access(subject, ref_, cancel, ack)
            }
            Self::Resident(effects) if effects.pid() == &subject => {
                effects.send_selected_native_timer_access(ref_, cancel, ack)
            }
            Self::Resident(_) => {
                if let Some(ack) = ack {
                    ack.complete(Err(dreamvm_node_substrate::ProcessEffectError::ProcessGone));
                }
                Err(dreamvm_node_substrate::HostOpSendError)
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn send_selected_native_exit_source(
        &self,
        subject: dreamvm_term::Pid,
        source: dreamvm_node_substrate::SelectedNativeExitSource,
    ) -> Result<(), dreamvm_node_substrate::SelectedNativeExitSource> {
        match self {
            Self::Trusted(sender) => sender.send_selected_native_exit_source(subject, source),
            Self::Resident(effects) if effects.pid() == &subject => {
                effects.send_selected_native_exit_source(source)
            }
            Self::Resident(_) => Err(source),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn send_selected_reply_source(
        &self,
        subject: dreamvm_term::Pid,
        target: dreamvm_messaging::runtime::ReplyTarget,
        source: dreamvm_messaging::SelectedNodeReplySource,
    ) -> Result<
        (),
        (
            dreamvm_messaging::runtime::ReplyTarget,
            dreamvm_messaging::SelectedNodeReplySource,
        ),
    > {
        match self {
            Self::Trusted(sender) => sender.send_selected_reply_source(subject, target, source),
            Self::Resident(effects) if effects.pid() == &subject => effects
                .send_recovering(dreamvm_node_substrate::ResidentHostOp::ReplySource {
                    target,
                    source,
                })
                .map_err(|rejected| {
                    let rejected = rejected.into_op();
                    let dreamvm_node_substrate::ResidentHostOp::ReplySource { target, source } =
                        rejected
                    else {
                        unreachable!("the selected resident reply lane returns its exact source")
                    };
                    (target, source)
                }),
            Self::Resident(_) => Err((target, source)),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn send_selected_exit_source(
        &self,
        subject: dreamvm_term::Pid,
        to: dreamvm_term::Pid,
        source: dreamvm_node_substrate::SelectedHostSendSource,
        ack: Option<dreamvm_node_substrate::ProcessEffectAck>,
    ) -> Result<(), dreamvm_node_substrate::SelectedHostSendSource> {
        match self {
            Self::Trusted(sender) => sender.send_selected_exit_source(subject, to, source, ack),
            Self::Resident(effects) if effects.pid() == &subject => {
                effects.send_selected_exit_source(to, source, ack)
            }
            Self::Resident(_) => {
                if let Some(ack) = ack {
                    ack.complete(Err(dreamvm_node_substrate::ProcessEffectError::ProcessGone));
                }
                Err(source)
            }
        }
    }
}
// Scheduler-level service assembly. Application code starts services through
// Node; the free functions remain public only for macro expansion and focused
// runtime integration tests.
#[doc(hidden)]
pub use gen_server_host::{SupervisedGenServer, spawn_gen_server, spawn_hibernating_gen_server};
pub use hibernate::HibernateAfter;
// Native child registration reached by `dreamvm:spawn_native/2,3`.
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
pub use native_spawn_host::{
    NativeChildFactory, NativeChildStart, NativeChildStartError, NativeChildType, NativeFiber,
    SchedulerNativeSpawner, install_native_spawner, raw_native_gen_server_init, spawn_native_fiber,
};
#[doc(hidden)]
#[cfg(feature = "beam")]
pub use native_validation::{NativeBootReport, validate_native_registrations};
// The fiber-tier author surface. `NativeFiber::run` names `Fiber` in its own
// signature, so a native crate cannot implement the trait without it -- re-export
// rather than force every consumer to carry a `dreamvm-fiber` edge. (Fiber's
// `RecvTimeout` is deliberately NOT re-exported: `process_tier`'s same-named type
// is the channel-tier one, which also carries a `Closed` arm.)
pub use dreamvm_atom_table::{AtomLimit, AtomLimitError, AtomTableError};
pub use dreamvm_fiber::{Fiber, Timeout};

#[cfg(feature = "beam")]
fn unnamed_root_host_error(
    error: dreamvm_sched::RootRustHostAdmissionError,
) -> dreamvm_process::SpawnLimitError {
    match error {
        dreamvm_sched::RootRustHostAdmissionError::ProcessLimit
        | dreamvm_sched::RootRustHostAdmissionError::AttachmentCapacity => {
            dreamvm_process::SpawnLimitError
        }
        dreamvm_sched::RootRustHostAdmissionError::Name { .. } => {
            unreachable!("an unnamed root Rust host cannot fail optional name registration")
        }
    }
}

#[cfg(feature = "beam")]
fn finish_root_host_start<R>(
    scheduler: &mut dreamvm_sched::Scheduler,
    pid: &dreamvm_term::Pid,
    start: impl FnOnce(&mut dreamvm_sched::Scheduler) -> R,
) -> R {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| start(scheduler))) {
        Ok(result) => result,
        Err(payload) => {
            scheduler.reap_failed_hosted_service_start(pid);
            std::panic::resume_unwind(payload)
        }
    }
}

#[cfg(all(test, feature = "beam"))]
mod root_host_start_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_process::SpawnOpts;
    use dreamvm_rust_process::{ExitDisposition, RustProcess};
    use dreamvm_sched::{RootRustHostConfig, Scheduler};
    use dreamvm_term::Term;

    struct PanicExitProbe {
        exits: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        panic_on_drop: bool,
    }

    impl Drop for PanicExitProbe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            assert!(!self.panic_on_drop, "injected root-host drop panic");
        }
    }

    impl RustProcess for PanicExitProbe {
        fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
            Vec::new()
        }

        fn handle_exit(&mut self, _reason: Term) -> ExitDisposition {
            self.exits.fetch_add(1, Ordering::SeqCst);
            panic!("an unstarted root host must not receive an exit callback")
        }
    }

    #[test]
    fn start_unwind_drops_unstarted_host_without_exit_callback() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let baseline = scheduler.test_resident_count();
        scheduler.set_max_processes(u32::try_from(baseline + 1).expect("small test process count"));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let pid = scheduler
            .admit_root_rust_host(
                PanicExitProbe {
                    exits: Arc::clone(&exits),
                    drops: Arc::clone(&drops),
                    panic_on_drop: false,
                },
                RootRustHostConfig::new(SpawnOpts::default(), "start_unwind"),
            )
            .expect("sole process slot");

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::finish_root_host_start(&mut scheduler, &pid, |_| {
                panic!("injected root host start failure")
            });
        }));

        assert!(result.is_err());
        assert!(!scheduler.is_alive(&pid));
        assert_eq!(scheduler.test_resident_count(), baseline);
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(
            scheduler
                .admit_root_rust_host(
                    PanicExitProbe {
                        exits: Arc::new(AtomicUsize::new(0)),
                        drops: Arc::new(AtomicUsize::new(0)),
                        panic_on_drop: false,
                    },
                    RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                )
                .is_ok(),
            "start unwind returns the sole +P slot"
        );
    }

    #[test]
    fn start_unwind_cleans_authority_before_panicking_drop() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let baseline = scheduler.test_resident_count();
        scheduler.set_max_processes(u32::try_from(baseline + 1).expect("small test process count"));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let pid = scheduler
            .admit_root_rust_host(
                PanicExitProbe {
                    exits: Arc::clone(&exits),
                    drops: Arc::clone(&drops),
                    panic_on_drop: true,
                },
                RootRustHostConfig::new(SpawnOpts::default(), "start_drop_unwind"),
            )
            .expect("sole process slot");

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::finish_root_host_start(&mut scheduler, &pid, |_| {
                panic!("injected root host start failure")
            });
        }));

        assert!(result.is_err());
        assert!(!scheduler.is_alive(&pid));
        assert_eq!(scheduler.test_resident_count(), baseline);
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(
            scheduler
                .admit_root_rust_host(
                    PanicExitProbe {
                        exits: Arc::new(AtomicUsize::new(0)),
                        drops: Arc::new(AtomicUsize::new(0)),
                        panic_on_drop: false,
                    },
                    RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                )
                .is_ok(),
            "a panicking user drop cannot strand the root host's +P slot"
        );
    }
}
pub use dreamvm_process::{
    DistributedSpawnCleanupLimit, DistributedSpawnCleanupLimitError, PendingWorkLimit,
    PendingWorkLimitError, PendingWorkLimits, ProcessLimit, ProcessLimitError,
};
// Re-exported for `register_native_gen_server!`'s expansion (the macro names it
// through `$crate`, so a downstream native crate needs no `dreamvm-sched` edge).
pub use dreamvm_sched::ChildSpawnError;
// The pillar-3 virtual-time test surface (freeze/advance/unfreeze). Capability
// is granted at VM construction; a production VM never yields a `TestClock`.
#[cfg(feature = "beam")]
pub use dreamvm_sched::{ClockCapabilityError, TestClock};
// Typed services use the codec while retaining the raw gen_server lifecycle and
// wire protocol.
#[doc(hidden)]
pub use typed_gen_server::spawn_typed_gen_server;
pub use typed_gen_server::{
    CallCons, CallSet, CastReply, HandleCall, InfoReply, NoMessage, ServiceContext, TypedAction,
    TypedCallDispatch, TypedCallReply, TypedDeferredReply, TypedGenServer, TypedHibernate,
    TypedReplyContext,
};
#[doc(hidden)]
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
pub use typed_gen_server::{seat_registered_typed_gen_server, spawn_registered_typed_gen_server};
// Run an OTP-style supervisor tree over Rust services.
pub use gen_supervisor_host::{
    ChildFactory, PlannedChild, StartedChild, SupervisedChildSpec, SupervisedSupervisor,
    spawn_supervisor,
};
// Rust supervision builders plus the shared OTP child-spec vocabulary.
pub use erly_supervisor_host_core::{AutoShutdown, ChildType, Modules, RestartType};
pub use service_spec::{IntoServiceInit, ServiceSpec};
pub use service_start::ServiceStart;
pub use supervisor_spec::{
    Child, Shutdown, SpecError, SupervisorChildStartError, SupervisorOperationError,
    SupervisorSpec, SupervisorStartError, SupervisorStrategy,
};
// The local global_name_server registry host.
#[cfg(feature = "beam")]
pub use global_host::{GlobalHostInbound, SupervisedGlobalHost, install_global_host};
#[cfg(feature = "beam")]
pub use handle::{PgHostEvents, PgHostHandle, PgSchedulerWiring};
#[cfg(feature = "beam")]
pub use io_host::{DiscardSink, IoHostInbound, SupervisedIoHost, install_io_host};
// The net_kernel host. Node event sentinels live in dreamvm-node-substrate so
// the scheduler producer and this host share one contract.
pub use boot_error::{BeamBootError, BeamBootStage, BootError};
#[doc(hidden)]
pub use scheduler_runtime::SchedulerRuntime;
pub use scheduler_runtime::{
    DEFAULT_SHUTDOWN_TIMEOUT, SchedulerRuntimeError, SchedulerRuntimeService,
    SchedulerRuntimeStartError, ShutdownError, ShutdownOutcome,
};
#[cfg(feature = "beam")]
pub use scheduler_topology::{MAX_SCHEDULERS, SchedulerTopology, SchedulerTopologyError};
// Public embedding surface.
#[cfg(feature = "beam")]
pub use embed::{
    AppKeysLoadError, ApplicationBundle, ApplicationBundleError, BeamEnvironment,
    BeamEnvironmentError, BootExecError, BootScriptError, EmbeddedApplication, NativeImportTargets,
    RuntimeArchiveError, RuntimeBundle, RuntimeBundleError, RuntimeProfile, Vm, VmConfig,
};
#[cfg(not(feature = "beam"))]
pub use embed::{Vm, VmConfig};
#[cfg(feature = "beam")]
pub use net_kernel_host::{
    NetKernelHostInbound, NetKernelHostLifecycle, SupervisedNetKernelHost, install_net_kernel_host,
    install_net_kernel_host_with_lifecycle,
};
#[cfg(feature = "beam")]
pub use node::CompileError;
pub use node::{
    AtomInternError, CallError, DetachedReplyError, EvalError, IntoNodeDest, IntrospectionError,
    MultiCallOutcome, Node, NodeDest, NodeDestError, ProcessHandle, ProcessHome,
    ReferenceMintError, RegisteredNameOwner, ResolveError, SendError, SpawnError, SupervisorChild,
    SupervisorChildCounts, SupervisorChildStatus, SupervisorHandle, WaitError,
};
// Async and bounded-thread process homes.
pub use process_tier::{
    AsyncCtx, DEFAULT_THREAD_CEILING, ProcessSpec, RecvTimeout, ThreadCtx, ThreadTierPool,
    TryRecvError,
};
// Re-export the process `ExitReason` a tier body returns (`Result<(), ExitReason>`),
// so authors reach it (and `ExitReasonExt`'s ergonomic constructors) from here.
pub use dreamvm_messaging::{ProcessEffectError, ProcessMonitor};
#[cfg(feature = "term-heap-kernel-migration")]
pub use dreamvm_node_substrate::SelectedNativeExitSource;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm_process::ExitReason;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use process_tier::ExitReasonExt;
// Re-export the io sink trait + decoded request enum so consumers can supply a
// device backend. `IoSink` is the renderer the io device hands
// each decoded `IoRequest` to.
#[cfg(feature = "beam")]
pub use erly_io_host_core::{IoRequest, IoSink};

#[cfg(all(test, feature = "beam"))]
mod tests;
