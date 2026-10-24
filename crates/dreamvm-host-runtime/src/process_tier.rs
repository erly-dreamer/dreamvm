//! Native processes backed by Tokio tasks, OS threads, or stackful fibers.
//!
//! Each process has an ordinary pid and mailbox. Async receive consumes resident
//! mail on demand; thread receive waits for that same resident owner. The process answers
//! calls through its context, which retains its pid and scheduler-owned effect
//! lane.
//!
//! Spawning uses a separate initialization acknowledgement so the scheduler
//! never waits for code which it must itself drive. The body acknowledges by
//! calling `ready`, reaching its first receive, probe or apply, or returning. Errors and
//! panics before that point are reported as initialization failures.
//!
//! # Exit behavior
//!
//! `Ok(())` exits normally, `Err(reason)` uses that reason, and a panic exits
//! with `{rust_panic, Message}`. A process trapping exits receives
//! [`Delivery::Exit`](dreamvm_messaging::Delivery::Exit). Otherwise the VM
//! closes its receive endpoint and the body should return promptly. `trap_exit` defaults
//! to `false`.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
#[cfg(test)]
use std::sync::mpsc::Receiver as StdReceiver;
use std::sync::mpsc::Sender as StdSender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_fiber::{Fiber, FiberBuild, FiberFuture};

use crate::RuntimeHostEffects;
use crate::node::{ProcessHandle, SpawnError, VmScopeId};

use dreamvm_messaging::SelectedDeliveryProgress;
use dreamvm_messaging::{
    Delivery, Dest, IntoDest, KernelMask, ProcessEffectError, ProcessMonitor, ReplyTo, Sig,
    classify_scoped,
};

use dreamvm_nif::{Decode, Encode, OwnedTerm};
#[cfg(test)]
use dreamvm_node_substrate::HostOpSender;
use dreamvm_node_substrate::{
    HostMonitorTarget, HostOp, ProcessEffectAck, ProcessEffectOutcome, SendDest,
};

use dreamvm_node_substrate::{
    SelectedHostSendPreparation, SelectedHostSendSource, SelectedNativeExitSource,
};

use dreamvm_process::{PendingWorkLimits, SpawnOpts};
use dreamvm_resources::ResourceOwner;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{
    ChildAdmission, ChildConfig, ChildPlan, ChildSeat, ChildSpawnError, ProcessLinkWitness,
};

use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, next_ref_counter, ref_counter_words};

use erly_symbols::{Atom, NodeName};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::gen_supervisor_host::{ChildFactory, PlannedChild, StartedChild};

mod async_ctx;
pub use async_ctx::AsyncCtx;
mod call_arguments;
use call_arguments::{
    BorrowedCallSources, TASK_BRIDGE_DELIVERY_WORK_BUDGET, retire_selected_task_bridge_payload,
};
pub(crate) use call_arguments::{
    PendingNativeProcessRequest, PendingProcessApply, decode_service_init_delivery,
    prepare_original_process_arguments,
    prepare_native_process_request, prepare_process_call_arguments, process_call_arguments, process_call_target,
    prepare_process_request_source, process_import_arguments, process_import_target,
    process_request_deadline, process_request_destination, process_request_resolve_error,
    ProcessRequestDestination, ProcessRequestDestinationTransfer, retire_native_home_value,
    retire_process_apply_arguments, retire_process_request_input, retire_process_request_source,
};
mod home_effects;
pub use home_effects::ProcessScopeError;
use home_effects::{TimerArmCancellationGuard, reply_from_process_home, send_from_process_home};
pub(crate) use home_effects::{
    duration_to_relative_ms, fresh_process_ref, timer_dest_to_selected, with_external_process,
};
mod mailbox;
use mailbox::drive_selected_task_bridge_delivery;
pub(crate) use mailbox::{NativeMailbox, NativeServiceMessage, TaskBridge};
mod spawn;
use spawn::raise_process_home_self_exit;
pub use spawn::{DEFAULT_THREAD_CEILING, ProcessSpec, ThreadTierPool};
pub(crate) use spawn::{
    async_spawn_factory, async_supervised_factory, fiber_supervised_factory, resolve_link_parent,
    sync_spawn_factory, thread_spawn_factory, thread_supervised_factory,
};
mod thread_ctx;
pub use thread_ctx::ThreadCtx;

/// A selected async body returns one rootless scheduler-buildable terminal.
pub(crate) type AsyncBody = Box<
    dyn FnOnce(
            AsyncCtx,
        )
            -> Pin<Box<dyn Future<Output = Result<(), SelectedNativeExitSource>> + Send>>
        + Send,
>;

/// A selected thread body returns one rootless scheduler-buildable terminal.
pub(crate) type ThreadBody =
    Box<dyn FnOnce(ThreadCtx) -> Result<(), SelectedNativeExitSource> + Send>;

/// A selected fiber body returns one rootless scheduler-buildable terminal.
pub(crate) type FiberBody =
    Box<dyn for<'y> FnOnce(&mut Fiber<'y>) -> Result<(), SelectedNativeExitSource> + Send>;

// ---------------------------------------------------------------------------
// The init handshake
// ---------------------------------------------------------------------------

/// The initialization acknowledgement a tier body sends its spawner.
pub(crate) enum InitAck {
    /// Init succeeded: the body reached its first receive or apply, called `ready`, or
    /// completed. The spawner returns the pid.
    Ready,
    /// The body raised (or panicked) BEFORE acking init: a typed init failure,
    /// distinguished from a running child that crashed (`proc_lib`'s
    /// init-failure-vs-crash distinction). `reason` is the exact BEAM reason.
    Failed {
        cleanup: Option<dreamvm_sched::StartupCloseClaim>,
    },
    /// The Rust body constructor or body panicked before initialization.
    FactoryPanicked {
        message: String,
        cleanup: Option<dreamvm_sched::StartupCloseClaim>,
    },
}

/// A fire-once latch over the init-ACK sender, shared between the ctx (which
/// fires `Ready` on first recv / ready) and the drive finalizer (which fires
/// `Ready` on completion or `Failed` on a pre-ack fault). Sending is a no-op
/// after the first fire.
enum InitAckSender {
    Blocking(StdSender<InitAck>),
    Async(tokio::sync::oneshot::Sender<InitAck>),
}

struct AckLatchState {
    sender: Mutex<Option<InitAckSender>>,
    runtime: std::sync::OnceLock<Arc<dreamvm_sched::ResidentRuntime>>,
}

#[derive(Clone)]
pub(crate) struct AckLatch {
    inner: std::sync::Arc<AckLatchState>,
}

impl AckLatch {
    pub(crate) fn new(tx: StdSender<InitAck>) -> Self {
        Self {
            inner: std::sync::Arc::new(AckLatchState {
                sender: Mutex::new(Some(InitAckSender::Blocking(tx))),
                runtime: std::sync::OnceLock::new(),
            }),
        }
    }

    pub(crate) fn new_async(tx: tokio::sync::oneshot::Sender<InitAck>) -> Self {
        Self {
            inner: std::sync::Arc::new(AckLatchState {
                sender: Mutex::new(Some(InitAckSender::Async(tx))),
                runtime: std::sync::OnceLock::new(),
            }),
        }
    }

    pub(crate) fn bind_runtime(&self, runtime: Arc<dreamvm_sched::ResidentRuntime>) {
        assert!(
            self.inner.runtime.set(runtime).is_ok(),
            "one init latch binds one exact resident runtime"
        );
    }

    /// Fire the ACK if it has not fired yet; a no-op otherwise.
    fn fire(&self, ack: InitAck) -> bool {
        if let Some(tx) = self.inner.sender.lock().expect("ack latch poisoned").take() {
            return match tx {
                InitAckSender::Blocking(tx) => tx.send(ack).is_ok(),
                InitAckSender::Async(tx) => tx.send(ack).is_ok(),
            };
        }
        false
    }

    fn fail_initialization(
        &self,
        source: SelectedNativeExitSource,
    ) -> Result<(), SelectedNativeExitSource> {
        let Some(runtime) = self.inner.runtime.get() else {
            return Err(source);
        };
        let mut sender = self.inner.sender.lock().expect("ack latch poisoned");
        let Some(tx) = sender.take() else {
            return Err(source);
        };
        let cleanup = match runtime.fail_initialization_claim(source) {
            Ok(cleanup) => cleanup,
            Err(source) => {
                *sender = Some(tx);
                return Err(source);
            }
        };
        drop(sender);
        match tx {
            InitAckSender::Blocking(tx) => {
                let _ = tx.send(InitAck::Failed {
                    cleanup: Some(cleanup),
                });
            }
            InitAckSender::Async(tx) => {
                let _ = tx.send(InitAck::Failed {
                    cleanup: Some(cleanup),
                });
            }
        }
        Ok(())
    }

    fn fail_factory(&self, message: String) -> bool {
        let Some(runtime) = self.inner.runtime.get() else {
            return false;
        };
        let mut sender = self.inner.sender.lock().expect("ack latch poisoned");
        let Some(tx) = sender.take() else {
            return false;
        };
        let cleanup = match runtime
            .fail_initialization_claim(SelectedNativeExitSource::rust_panic(&message))
        {
            Ok(cleanup) => cleanup,
            Err(source) => {
                crate::retire_selected_native_exit_source(source);
                *sender = Some(tx);
                return false;
            }
        };
        drop(sender);
        match tx {
            InitAckSender::Blocking(tx) => {
                let _ = tx.send(InitAck::FactoryPanicked {
                    message,
                    cleanup: Some(cleanup),
                });
            }
            InitAckSender::Async(tx) => {
                let _ = tx.send(InitAck::FactoryPanicked {
                    message,
                    cleanup: Some(cleanup),
                });
            }
        }
        true
    }

    async fn wait_startup_ready(&self) -> bool {
        let Some(runtime) = self.inner.runtime.get() else {
            return false;
        };
        runtime.wait_startup_ready().await
    }

    fn wait_startup_ready_blocking(&self) -> bool {
        let Some(runtime) = self.inner.runtime.get() else {
            return false;
        };
        runtime.wait_startup_ready_blocking()
    }

    fn startup_ready_now(&self) -> Option<bool> {
        self.inner
            .runtime
            .get()
            .and_then(|runtime| runtime.startup_ready_now())
    }

    fn wait_startup_ready_fiber(&self, fiber: &mut Fiber<'_>) -> bool {
        if self.startup_ready_now() == Some(true) {
            return true;
        }
        // Park once even when Closing won before this observation. Exact owner
        // cleanup then drops the suspended coroutine; its terminal destructor
        // resume returns through this frame without issuing another fiber
        // verb outside an installed scheduler channel.
        if !fiber.park_startup_terminal() {
            return false;
        }
        self.startup_ready_now() == Some(true)
    }
}

// ---------------------------------------------------------------------------
// The task-is-pid bridge
// ---------------------------------------------------------------------------

pub(crate) use dreamvm_messaging::process_import_failure;

#[cfg(test)]
mod async_effect_cancellation_tests;

/// Why an async or thread process receive deadline returned no message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvTimeout {
    /// The deadline elapsed with the mailbox empty.
    Timeout,
    /// The process or its execution context closed. The body
    /// must return promptly (the same signal as an unbounded receive returning
    /// `None`).
    Closed,
}

impl std::fmt::Display for RecvTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => f.write_str("receive timed out"),
            Self::Closed => f.write_str("process mailbox closed"),
        }
    }
}

impl std::error::Error for RecvTimeout {}

/// Why the resident owner's mailbox probe returned no delivery.
///
/// Async probes await the owner; thread probes block their admitted thread
/// for that roundtrip. Neither waits for a later arrival.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRecvError {
    /// No message is eligible at the owner cutoff. A later send may add one.
    Empty,
    /// The process or its execution context closed. Return promptly.
    Closed,
}

impl std::fmt::Display for TryRecvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("process mailbox is empty"),
            Self::Closed => f.write_str("process mailbox closed"),
        }
    }
}

impl std::error::Error for TryRecvError {}

// ---------------------------------------------------------------------------
// The async drive + finalize
// ---------------------------------------------------------------------------

type NativeBodyExitSource = SelectedNativeExitSource;

/// Render a caught panic payload to a `String` (mirrors `supervise::payload_string`).
pub(crate) fn payload_string(payload: Box<dyn std::any::Any + Send>) -> String {
    let message = if let Some(value) = payload.downcast_ref::<&str>() {
        (*value).to_owned()
    } else if let Some(value) = payload.downcast_ref::<String>() {
        value.clone()
    } else {
        "<non-string panic payload>".to_owned()
    };
    retire_native_home_value(payload);
    message
}

/// Render a caught panic payload to a bounded `String` without cloning the full un-truncated string.
pub(crate) fn bounded_payload_string(payload: Box<dyn std::any::Any + Send>) -> String {
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string panic payload>");
    let bounded = dreamvm_resources::truncate_panic_message(message).to_owned();
    retire_native_home_value(payload);
    bounded
}

// ---------------------------------------------------------------------------
// The spec
// ---------------------------------------------------------------------------
