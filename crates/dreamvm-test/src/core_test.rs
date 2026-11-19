#![forbid(unsafe_code)]

//! Embedded test VM helpers for BEAM bytecode modules, typed Rust services,
//! resource lifecycles, and deterministic multi-scheduler simulations.
//!
//! Choose the test harness that matches what your test owns:
//!
//! - [`CoreTestVm`] loads `.beam` modules and evaluates exported functions in
//!   isolated per-call runtimes (`eval_mfa`, `eval_mfa_with_timeout`,
//!   `eval_mfa_caught`).
//! - [`CoreLiveTestVm`] keeps one persistent [`CoreVm`] running across multiple
//!   operations, installs a built-in `"dreamvm_test_sink"` receiver for
//!   synchronous message assertions (`receive`, `assert_received`,
//!   `assert_no_message`), and hosts typed Rust services (`spawn_service`,
//!   [`stub_server`]) alongside `.beam` modules.
//! - [`CoreSimTestVm`] runs `.beam` modules and actors inside a single-threaded,
//!   seed-deterministic multi-scheduler cluster so concurrency and timer tests
//!   reproduce identically on every run.

use core::marker::PhantomData;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::{
    CodeModule,
    beam_loader::{BeamLoadError, load_beam_module},
};
use dreamvm_core_heap::cold_resources::{FinalizerDrainStats, SharedColdResourceTable};
use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::core_host::{
    CoreApplyError, CoreBootError, CoreCallError, CoreCallReply, CoreDest, CoreNode,
    CoreProcessHandle, CoreProcessSpec, CoreScopedCtx, CoreSendError, CoreServiceCtx,
    CoreShutdownOutcome, CoreSimVm, CoreSpawnError, CoreTypedService, CoreVm, CoreVmConfig,
    decode_from_detached, encode_to_detached,
};
use dreamvm_nif::core_codec::{CoreDecodeError, CoreEncodeError};
pub use dreamvm_nif::{BeamDecode, BeamEncode};
use dreamvm_resources::core_resource::{
    CoreOnOwnerDown, CoreResource, CoreResourceOwner, NifResource, ResourceState,
    drain_shared_cold_finalizers_caught, load_count,
};
use erly_symbols::{Atom, AtomError, Pid as ErlPid};

/// Default registered atom name for [`CoreLiveTestVm`]'s built-in message sink.
pub const CORE_SINK_NAME: &str = "dreamvm_test_sink";

/// Default call and receive budget used by convenience helpers.
const DEFAULT_TEST_TIMEOUT: Duration = Duration::from_secs(2);

/// Errors returned while preparing or driving an embedded test VM.
#[derive(Debug, thiserror::Error)]
pub enum CoreTestError {
    /// Booting the embedded runtime failed.
    #[error("failed to start embedded test VM: {0}")]
    Boot(#[from] CoreBootError),

    /// Parsing or loading a `.beam` module failed.
    #[error("failed to load .beam module: {0:?}")]
    BeamLoad(BeamLoadError),

    /// Reading a `.beam` file from disk failed.
    #[error("I/O error reading module: {0}")]
    Io(#[from] std::io::Error),

    /// Evaluating an exported `M:F/A` failed or raised an uncaught exception.
    #[error("BEAM evaluation failed: {0}")]
    Apply(#[from] CoreApplyError),

    /// A synchronous `$gen_call` failed or timed out.
    #[error("service call failed: {0}")]
    Call(#[from] CoreCallError),

    /// Sending a message or `$gen_cast` failed.
    #[error("message send failed: {0}")]
    Send(#[from] CoreSendError),

    /// Spawning or registering a process or service failed.
    #[error("process spawn failed: {0}")]
    Spawn(#[from] CoreSpawnError),

    /// Encoding a Rust value into a BEAM term failed.
    #[error("term encode failed: {0}")]
    Encode(CoreEncodeError),

    /// Decoding a BEAM term into a Rust value failed.
    #[error("term decode failed: {0}")]
    Decode(CoreDecodeError),

    /// Validating a BEAM atom name failed.
    #[error("invalid atom name: {0}")]
    InvalidAtomName(#[from] AtomError),

    /// No message arrived at the test sink within the specified deadline.
    #[error("no message arrived on `{CORE_SINK_NAME}` within {timeout:?}")]
    ReceiveTimeout {
        /// Deadline waited before timing out.
        timeout: Duration,
    },

    /// A message arrived during an [`CoreLiveTestVm::assert_no_message`] window.
    #[error("unexpected message arrived on `{CORE_SINK_NAME}` during quiet window")]
    UnexpectedMessage,

    /// The built-in message sink process stopped before delivering a message.
    #[error("the `{CORE_SINK_NAME}` sink process has stopped")]
    SinkStopped,

    /// A deterministic simulation did not complete within `max_turns` scheduler turns.
    #[error("simulation call `{module}:{function}` did not finish within {max_turns} turns")]
    SimDidNotQuiesce {
        /// Target module name.
        module: String,
        /// Target function name.
        function: String,
        /// Maximum turn budget supplied by the caller.
        max_turns: usize,
    },

    /// A resource live-instance count assertion did not match.
    #[error("expected {expected} live `{type_name}` resource instances, observed {actual}")]
    ResourceCountMismatch {
        /// Rust type name of the resource.
        type_name: &'static str,
        /// Expected live count.
        expected: usize,
        /// Observed live count.
        actual: usize,
    },
}

impl From<BeamLoadError> for CoreTestError {
    fn from(err: BeamLoadError) -> Self {
        Self::BeamLoad(err)
    }
}

impl From<CoreEncodeError> for CoreTestError {
    fn from(err: CoreEncodeError) -> Self {
        Self::Encode(err)
    }
}

impl From<CoreDecodeError> for CoreTestError {
    fn from(err: CoreDecodeError) -> Self {
        Self::Decode(err)
    }
}

/// Caught BEAM exit or exception details returned by [`CoreTestVm::eval_mfa_caught`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaughtException {
    /// Exception class (`"error"`, `"exit"`, or `"throw"`).
    pub class: String,
    /// Resolved atom name of the reason when the reason is an atom.
    pub reason_atom: Option<String>,
}

/// Associates a typed `$gen_call` request with the reply type returned by its server.
pub trait CoreRequest {
    /// Reply value returned to callers for this request.
    type Reply;
}

// ============================================================================
// Stateless Module Test Runner (`CoreTestVm`)
// ============================================================================

/// Stateless embedded VM configuration for `.beam` module evaluation tests.
///
/// Load one or more `.beam` byte slices or files, then evaluate exported
/// functions via [`Self::eval_mfa`] or transition into a persistent
/// [`CoreLiveTestVm`] via [`Self::start_live`].
#[derive(Clone, Default)]
pub struct CoreTestVm {
    modules: Vec<Vec<u8>>,
    schedulers: usize,
}

impl CoreTestVm {
    /// Creates an empty [`CoreTestVm`] configured with 2 scheduler threads.
    #[must_use]
    pub fn new() -> Self {
        Self {
            modules: Vec::new(),
            schedulers: 2,
        }
    }

    /// Sets the scheduler worker count used when starting runtimes (minimum `1`).
    #[must_use]
    pub fn with_schedulers(mut self, count: usize) -> Self {
        self.schedulers = count.max(1);
        self
    }

    /// Validates and stages a `.beam` image from raw bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::BeamLoad`] if `bytes` is not a valid `.beam` module.
    pub fn load_beam(&mut self, bytes: &[u8]) -> Result<(), CoreTestError> {
        let probe_atoms = dreamvm_core_word::AtomTable::with_bootstrap();
        let _ = load_beam_module(bytes, &probe_atoms)?;
        self.modules.push(bytes.to_vec());
        Ok(())
    }

    /// Reads, validates, and stages a `.beam` file from `path`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::Io`] if reading fails or [`CoreTestError::BeamLoad`]
    /// if the file is not a valid `.beam` module.
    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<(), CoreTestError> {
        let bytes = std::fs::read(path)?;
        self.load_beam(&bytes)
    }

    /// Boots a fresh short-lived [`CoreVm`], evaluates `module:function(args)` with
    /// the default 2-second timeout, and shuts the VM down cleanly.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError`] if booting, argument encoding, execution, or
    /// return decoding fails.
    pub fn eval_mfa<A, R>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<R, CoreTestError>
    where
        A: BeamEncode,
        R: for<'turn> BeamDecode<'turn>,
    {
        self.eval_mfa_with_timeout(module, function, args, DEFAULT_TEST_TIMEOUT)
    }

    /// Boots a fresh short-lived [`CoreVm`] and evaluates `module:function(args)`
    /// within `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError`] if booting, encoding, execution, or decoding fails.
    pub fn eval_mfa_with_timeout<A, R>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<R, CoreTestError>
    where
        A: BeamEncode,
        R: for<'turn> BeamDecode<'turn>,
    {
        let vm = self.boot_ephemeral_vm()?;
        let out = vm
            .node()
            .eval_beam_blocking(module, function, args, timeout)
            .map_err(CoreTestError::from);
        let _ = vm.stop();
        out
    }

    /// Evaluates `module:function(args)` and captures raised BEAM exceptions as
    /// `Ok(Err(CaughtException))` instead of failing the call.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError`] if VM boot, argument encoding, or normal-return
    /// decoding fails.
    pub fn eval_mfa_caught<A, R>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<Result<R, CaughtException>, CoreTestError>
    where
        A: BeamEncode,
        R: for<'turn> BeamDecode<'turn>,
    {
        match self.eval_mfa_with_timeout(module, function, args, timeout) {
            Ok(value) => Ok(Ok(value)),
            Err(CoreTestError::Apply(CoreApplyError::Caught {
                class, reason_atom, ..
            })) => Ok(Err(CaughtException { class, reason_atom })),
            Err(other) => Err(other),
        }
    }

    /// Evaluates `module:function(args)` deterministically on a single-threaded
    /// [`CoreSimTestVm`] seeded with `seed`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError`] if module loading, encoding, execution, or decoding fails.
    pub fn eval_mfa_deterministic<A, R>(
        &self,
        seed: u64,
        module: &str,
        function: &str,
        args: &[A],
        max_turns: usize,
    ) -> Result<R, CoreTestError>
    where
        A: BeamEncode,
        R: for<'turn> BeamDecode<'turn>,
    {
        let mut sim = CoreSimTestVm::new(self.schedulers.max(1), seed);
        for bytes in &self.modules {
            let _ = sim.load_beam(bytes)?;
        }
        sim.eval_mfa(module, function, args, max_turns)
    }

    /// Starts a persistent [`CoreLiveTestVm`] preloaded with all staged `.beam` modules.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError`] if the runtime or sink process cannot start.
    pub fn start_live(&self) -> Result<CoreLiveTestVm, CoreTestError> {
        CoreLiveTestVm::from_test_vm(self)
    }

    fn build_config(&self) -> CoreVmConfig {
        let mut cfg = CoreVmConfig::new().schedulers(self.schedulers.max(1));
        for bytes in &self.modules {
            cfg = cfg.with_beam_bytes(bytes.clone());
        }
        cfg
    }

    fn boot_ephemeral_vm(&self) -> Result<CoreVm, CoreTestError> {
        CoreVm::start(self.build_config()).map_err(CoreTestError::from)
    }
}

/// Evaluates `module:function(args)` on `vm` with `timeout`.
///
/// Convenience free function mirroring [`CoreTestVm::eval_mfa_with_timeout`].
///
/// # Errors
///
/// Returns [`CoreTestError`] if booting, encoding, execution, or decoding fails.
pub fn eval_mfa<A, R>(
    vm: &CoreTestVm,
    module: &str,
    function: &str,
    args: &[A],
    timeout: Duration,
) -> Result<R, CoreTestError>
where
    A: BeamEncode,
    R: for<'turn> BeamDecode<'turn>,
{
    vm.eval_mfa_with_timeout(module, function, args, timeout)
}

// ============================================================================
// Persistent Multi-Process Test VM (`CoreLiveTestVm`)
// ============================================================================

/// Persistent embedded VM for stateful service, protocol, and mailbox assertions.
///
/// Starts a [`CoreVm`] and registers an asynchronous message sink under
/// [`CORE_SINK_NAME`] (`"dreamvm_test_sink"`). Both `.beam` processes and native
/// Rust services can send messages to `live.sink_pid()` or `"dreamvm_test_sink"`,
/// and the test thread asserts on received messages with [`Self::receive`],
/// [`Self::assert_received`], or [`Self::assert_no_message`].
pub struct CoreLiveTestVm {
    vm: Option<CoreVm>,
    node: CoreNode,
    sink_handle: CoreProcessHandle,
    sink_rx: Receiver<DetachedTerm>,
    managed_pids: std::sync::Mutex<Vec<RawWord>>,
}

impl CoreLiveTestVm {
    /// Boots an empty persistent [`CoreLiveTestVm`] with no preloaded `.beam` modules.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError`] if the runtime or message sink fails to start.
    pub fn new() -> Result<Self, CoreTestError> {
        Self::from_config(CoreVmConfig::new())
    }

    /// Boots a persistent [`CoreLiveTestVm`] from an explicit [`CoreVmConfig`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError`] if booting or sink registration fails.
    pub fn from_config(config: CoreVmConfig) -> Result<Self, CoreTestError> {
        let vm = CoreVm::start(config)?;
        let node = vm.node().clone();
        let (tx, rx) = mpsc::channel();
        let sink_handle = node.spawn_process(
            CoreProcessSpec::async_fn(move |ctx| async move {
                loop {
                    let det = ctx.recv_raw().await;
                    if tx.send(det).is_err() {
                        break;
                    }
                }
            })
            .named(CORE_SINK_NAME),
        )?;
        Ok(Self {
            vm: Some(vm),
            node,
            sink_handle,
            sink_rx: rx,
            managed_pids: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// Boots a persistent [`CoreLiveTestVm`] from a staged [`CoreTestVm`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError`] if booting or sink registration fails.
    pub fn from_test_vm(test_vm: &CoreTestVm) -> Result<Self, CoreTestError> {
        Self::from_config(test_vm.build_config())
    }

    /// Borrows the cloneable [`CoreNode`] handle for spawning processes, sending
    /// messages, and making `$gen_call` requests.
    #[inline(always)]
    #[must_use]
    pub const fn node(&self) -> &CoreNode {
        &self.node
    }

    /// Returns the registered atom name of the built-in message sink (`"dreamvm_test_sink"`).
    #[inline(always)]
    #[must_use]
    pub const fn sink_name(&self) -> &'static str {
        CORE_SINK_NAME
    }

    /// Returns the [`CoreProcessHandle`] of the built-in message sink.
    #[inline(always)]
    #[must_use]
    pub const fn sink_handle(&self) -> &CoreProcessHandle {
        &self.sink_handle
    }

    /// Returns the canonical [`erly_symbols::Pid`] of the built-in message sink.
    #[must_use]
    pub fn sink_pid(&self) -> ErlPid {
        self.sink_handle.pid().clone()
    }

    /// Returns the immediate `RawWord` PID of the built-in message sink.
    #[must_use]
    pub fn sink_raw_pid(&self) -> RawWord {
        self.sink_handle.raw_pid()
    }

    /// Sends `msg` directly to the built-in message sink.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::Send`] if encoding or delivery fails.
    pub fn send_to_sink<M: BeamEncode>(&self, msg: &M) -> Result<(), CoreTestError> {
        self.node
            .send(CORE_SINK_NAME, msg)
            .map_err(CoreTestError::from)
    }

    /// Waits up to `timeout` for the next message on `"dreamvm_test_sink"` and decodes it as `M`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::ReceiveTimeout`] on timeout, [`CoreTestError::SinkStopped`]
    /// if the sink exited, or [`CoreTestError::Decode`] if the message shape differs from `M`.
    pub fn receive<M>(&self, timeout: Duration) -> Result<M, CoreTestError>
    where
        M: for<'turn> BeamDecode<'turn>,
    {
        let det = match self.sink_rx.recv_timeout(timeout) {
            Ok(det) => det,
            Err(RecvTimeoutError::Timeout) => {
                return Err(CoreTestError::ReceiveTimeout { timeout });
            }
            Err(RecvTimeoutError::Disconnected) => return Err(CoreTestError::SinkStopped),
        };
        decode_from_detached(&det, self.node.atoms(), Some(self.node.resource_table()))
            .map_err(CoreTestError::Decode)
    }

    /// Attempts to dequeue and decode an already-delivered sink message without blocking.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::SinkStopped`] if the sink exited or
    /// [`CoreTestError::Decode`] if decoding fails.
    pub fn try_receive<M>(&self) -> Result<Option<M>, CoreTestError>
    where
        M: for<'turn> BeamDecode<'turn>,
    {
        match self.sink_rx.try_recv() {
            Ok(det) => {
                decode_from_detached(&det, self.node.atoms(), Some(self.node.resource_table()))
                    .map(Some)
                    .map_err(CoreTestError::Decode)
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(CoreTestError::SinkStopped),
        }
    }

    /// Asserts that a message of type `M` arrives within the default 2-second timeout.
    ///
    /// # Panics
    ///
    /// Panics if no message arrives in time or if decoding as `M` fails.
    #[must_use]
    pub fn assert_received<M>(&self) -> M
    where
        M: for<'turn> BeamDecode<'turn>,
    {
        self.assert_received_within(DEFAULT_TEST_TIMEOUT)
    }

    /// Asserts that a message of type `M` arrives within `timeout`.
    ///
    /// # Panics
    ///
    /// Panics if no message arrives within `timeout` or if decoding as `M` fails.
    #[must_use]
    pub fn assert_received_within<M>(&self, timeout: Duration) -> M
    where
        M: for<'turn> BeamDecode<'turn>,
    {
        self.receive(timeout)
            .unwrap_or_else(|err| panic!("expected sink message within {timeout:?}: {err}"))
    }

    /// Verifies that no message arrives on the sink during `window`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::UnexpectedMessage`] if a message arrives before `window` elapses.
    pub fn ensure_no_message(&self, window: Duration) -> Result<(), CoreTestError> {
        match self.sink_rx.recv_timeout(window) {
            Ok(_) => Err(CoreTestError::UnexpectedMessage),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => Ok(()),
        }
    }

    /// Panics if any message arrives on the sink during `window`.
    ///
    /// # Panics
    ///
    /// Panics if a message is received before `window` elapses.
    pub fn assert_no_message(&self, window: Duration) {
        if let Err(err) = self.ensure_no_message(window) {
            panic!("{err}");
        }
    }

    /// Evaluates a loaded `.beam` `module:function(args)` on this running VM.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::Apply`] if execution fails or raises an exception.
    pub fn eval_mfa<A, R>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<R, CoreTestError>
    where
        A: BeamEncode,
        R: for<'turn> BeamDecode<'turn>,
    {
        self.node
            .eval_beam_blocking(module, function, args, timeout)
            .map_err(CoreTestError::from)
    }

    /// Spawns a typed [`CoreTypedService`] actor on this VM, optionally registered under `name`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::Spawn`] if initialization or name registration fails.
    pub fn spawn_service<S: CoreTypedService>(
        &self,
        state: S,
        name: Option<&str>,
    ) -> Result<CoreProcessHandle, CoreTestError> {
        let handle = self
            .node
            .spawn_service(state, name)
            .map_err(CoreTestError::from)?;
        self.managed_pids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(handle.raw_pid());
        Ok(handle)
    }

    /// Starts a closure-backed typed `$gen_call` stub server registered under `name`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::InvalidAtomName`] if `name` is not a valid atom or
    /// [`CoreTestError::Spawn`] if registration fails.
    pub fn stub_server<Req, F>(
        &self,
        name: &str,
        handler: F,
    ) -> Result<CoreProcessHandle, CoreTestError>
    where
        Req: CoreRequest + for<'turn> BeamDecode<'turn> + Send + 'static,
        Req::Reply: BeamEncode + Send + 'static,
        F: FnMut(Req) -> Req::Reply + Send + 'static,
    {
        stub_server(self, name, handler)
    }

    /// Lends a caller-stack [`CoreScopedCtx`] process (`!Send + !'static` allowed)
    /// and drains any queued resource finalizers as soon as the scope exits.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::Spawn`] if the VM has already stopped.
    pub fn with_scoped_process<F, R>(&self, f: F) -> Result<R, CoreTestError>
    where
        F: FnOnce(&mut CoreScopedCtx<'_, '_>) -> R,
    {
        let res = self.node.with_process(f)?;
        let _ = self.drain_resource_finalizers();
        Ok(res)
    }

    /// Drains any pending resource destructors in this VM's [`SharedColdResourceTable`].
    #[must_use]
    pub fn drain_resource_finalizers(&self) -> FinalizerDrainStats {
        drain_shared_cold_finalizers_caught(self.node.resource_table())
    }

    /// Explicitly stops and joins all scheduler and worker threads, returning
    /// [`CoreShutdownOutcome`].
    pub fn stop(mut self) -> CoreShutdownOutcome {
        self.terminate_managed_actors();
        match self.vm.take() {
            Some(vm) => vm.stop(),
            None => CoreShutdownOutcome::Drained,
        }
    }

    fn terminate_managed_actors(&self) {
        let pids: Vec<RawWord> = core::mem::take(
            &mut *self
                .managed_pids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for raw_pid in pids {
            let _ = self.node.exit_raw(raw_pid, "kill");
        }
        let _ = self.sink_handle.exit("kill");
    }
}

impl Drop for CoreLiveTestVm {
    fn drop(&mut self) {
        self.terminate_managed_actors();
        if let Some(vm) = self.vm.take() {
            let _ = vm.stop();
        }
    }
}

// ============================================================================
// Closure-Backed `stub_server` (`CoreTypedService`)
// ============================================================================

struct ClosureStubService<Req, F> {
    handler: F,
    _marker: PhantomData<fn(Req)>,
}

impl<Req, F> CoreTypedService for ClosureStubService<Req, F>
where
    Req: CoreRequest + for<'turn> BeamDecode<'turn> + Send + 'static,
    Req::Reply: BeamEncode + Send + 'static,
    F: FnMut(Req) -> Req::Reply + Send + 'static,
{
    type CallReq = Req;
    type CallReply = Req::Reply;
    type CastMsg = ();

    fn handle_call(
        &mut self,
        _from: dreamvm_host_runtime::core_host::GenCallFrom,
        request: Self::CallReq,
        _ctx: &mut CoreServiceCtx<'_>,
    ) -> CoreCallReply<Self::CallReply> {
        CoreCallReply::Reply((self.handler)(request))
    }
}

/// Starts a typed closure-backed `$gen_call` server in `vm` registered under `name`.
///
/// Any `.beam` process or Rust caller (`node.call_blocking(name, &req, timeout)`)
/// can invoke the stub using standard OTP `$gen_call` semantics.
///
/// # Errors
///
/// Returns [`CoreTestError::InvalidAtomName`] if `name` exceeds BEAM atom limits,
/// or [`CoreTestError::Spawn`] if `name` is already registered or the VM is stopped.
pub fn stub_server<Req, F>(
    vm: &CoreLiveTestVm,
    name: &str,
    handler: F,
) -> Result<CoreProcessHandle, CoreTestError>
where
    Req: CoreRequest + for<'turn> BeamDecode<'turn> + Send + 'static,
    Req::Reply: BeamEncode + Send + 'static,
    F: FnMut(Req) -> Req::Reply + Send + 'static,
{
    let _validated = name.parse::<Atom>()?;
    vm.spawn_service(
        ClosureStubService {
            handler,
            _marker: PhantomData,
        },
        Some(name),
    )
}

// ============================================================================
// Resource Lifecycle & Owner-Down Test Helpers
// ============================================================================

/// Returns the current process-wide live instance count for resource type `T`.
#[inline]
#[must_use]
pub fn live_resource_count<T: NifResource>() -> usize {
    load_count(T::live_count())
}

/// Verifies that `live_resource_count::<T>()` equals `expected`.
///
/// # Errors
///
/// Returns [`CoreTestError::ResourceCountMismatch`] when the observed live count
/// differs from `expected`.
pub fn check_resource_live_count<T: NifResource>(expected: usize) -> Result<(), CoreTestError> {
    let actual = load_count(T::live_count());
    if actual == expected {
        Ok(())
    } else {
        Err(CoreTestError::ResourceCountMismatch {
            type_name: std::any::type_name::<T>(),
            expected,
            actual,
        })
    }
}

/// Asserts that `live_resource_count::<T>()` equals `expected`.
///
/// # Panics
///
/// Panics if the observed live count for `T` differs from `expected`.
pub fn assert_resource_live_count<T: NifResource>(expected: usize) {
    if let Err(err) = check_resource_live_count::<T>(expected) {
        panic!("{err}");
    }
}

/// Runs `f`, then asserts that `live_resource_count::<T>()` changed by `expected_delta`.
///
/// Useful for verifying zero leaks (`expected_delta == 0`) across a scope that
/// allocates, encodes, decodes, and drops [`CoreResource<T>`] handles.
///
/// # Panics
///
/// Panics if `(after as isize) - (before as isize) != expected_delta`.
pub fn assert_resource_live_delta<T: NifResource, R>(
    expected_delta: isize,
    f: impl FnOnce() -> R,
) -> R {
    let before = load_count(T::live_count());
    let out = f();
    let after = load_count(T::live_count());
    let actual_delta = (after as isize) - (before as isize);
    assert_eq!(
        actual_delta,
        expected_delta,
        "expected `{}` live count delta of {}, observed {} (before={}, after={})",
        std::any::type_name::<T>(),
        expected_delta,
        actual_delta,
        before,
        after,
    );
    out
}

/// Allocates a [`CoreResource<T>`] bound to `owner` so [`CoreOnOwnerDown::on_owner_down`]
/// runs automatically when `owner`'s process exits.
///
/// # Errors
///
/// Returns [`dreamvm_resources::core_resource::ResourceOwnerError`] if `owner` has
/// already exited.
pub fn alloc_owned_resource<T>(
    value: T,
    owner: &CoreResourceOwner,
) -> Result<CoreResource<T>, dreamvm_resources::core_resource::ResourceOwnerError>
where
    T: ResourceState + CoreOnOwnerDown,
{
    CoreResource::new_owned(value, owner)
}

// ============================================================================
// Deterministic Multi-Scheduler Simulation (`CoreSimTestVm`)
// ============================================================================

/// Seed-deterministic single-threaded test VM wrapping [`CoreSimVm`].
///
/// Given the same `seed`, `num_schedulers`, and `.beam` inputs, scheduler
/// interleavings, PID assignments, and timer wakeups execute identically on
/// every run.
pub struct CoreSimTestVm {
    sim: CoreSimVm,
    resources: Arc<SharedColdResourceTable>,
}

impl CoreSimTestVm {
    /// Creates a deterministic [`CoreSimTestVm`] with `num_schedulers` shards and `seed`.
    #[must_use]
    pub fn new(num_schedulers: usize, seed: u64) -> Self {
        Self {
            sim: CoreSimVm::new(num_schedulers.max(1), seed),
            resources: Arc::new(SharedColdResourceTable::new()),
        }
    }

    /// Borrows the underlying [`CoreSimVm`].
    #[inline(always)]
    #[must_use]
    pub const fn inner(&self) -> &CoreSimVm {
        &self.sim
    }

    /// Mutably borrows the underlying [`CoreSimVm`].
    #[inline(always)]
    #[must_use]
    pub fn inner_mut(&mut self) -> &mut CoreSimVm {
        &mut self.sim
    }

    /// Parses and loads `.beam` bytes (running any `-on_load` hook) into the simulated cluster.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::BeamLoad`] if `bytes` is invalid.
    pub fn load_beam(&mut self, bytes: &[u8]) -> Result<Arc<CodeModule>, CoreTestError> {
        self.sim.load_beam_bytes(bytes).map_err(CoreTestError::from)
    }

    /// Reads and loads a `.beam` file from disk into the simulated cluster.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError::Io`] or [`CoreTestError::BeamLoad`] on failure.
    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<Arc<CodeModule>, CoreTestError> {
        let bytes = std::fs::read(path)?;
        self.load_beam(&bytes)
    }

    /// Advances the simulated cluster's virtual timer wheels to `target_ms` and wakes
    /// any expired timers without sleeping on wall-clock time.
    pub fn advance_timers_to(&mut self, target_ms: u64) {
        self.sim.cluster.virtual_ms = self.sim.cluster.virtual_ms.max(target_ms);
        for shard in &mut self.sim.cluster.shards {
            shard.advance_timers_to(target_ms);
        }
    }

    /// Drives the simulated cluster until quiescent or `max_turns` turns execute.
    pub fn run_until_quiescent(&mut self, max_turns: usize) -> usize {
        self.sim.run_until_quiescent(max_turns)
    }

    /// Spawns `module:function(args)` on the simulated cluster, runs up to `max_turns`
    /// turns, and decodes the return value as `R`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreTestError`] if encoding, execution, quiescence, or decoding fails.
    pub fn eval_mfa<A, R>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
        max_turns: usize,
    ) -> Result<R, CoreTestError>
    where
        A: BeamEncode,
        R: for<'turn> BeamDecode<'turn>,
    {
        let mut det_args = Vec::with_capacity(args.len());
        for arg in args {
            det_args.push(encode_to_detached(
                arg,
                &self.sim.cluster.atoms,
                Some(&self.resources),
            )?);
        }
        let pid = self.sim.cluster.spawn_beam_mfa(module, function, &det_args);
        let _ = self.sim.run_until_quiescent(max_turns);
        let Some(done) = self.sim.cluster.completed_record(pid) else {
            return Err(CoreTestError::SimDidNotQuiesce {
                module: module.to_owned(),
                function: function.to_owned(),
                max_turns,
            });
        };
        if let Some(ret_det) = done.normal_return {
            return decode_from_detached(&ret_det, &self.sim.cluster.atoms, Some(&self.resources))
                .map_err(CoreTestError::Decode);
        }
        let reason_det = done
            .uncaught_exception
            .map(|(_, det)| det)
            .unwrap_or(done.exit_reason);
        let reason_atom = reason_det
            .as_atom()
            .and_then(|id| self.sim.cluster.atoms.resolve(id));
        Err(CoreTestError::Apply(CoreApplyError::Caught {
            class: "error".to_owned(),
            reason_atom,
            reason: reason_det,
        }))
    }
}

/// Runs `scenario` twice for each seed in `seeds` and asserts that both runs of
/// the same seed produce equal results AND all seeds agree on the returned outcome `R`.
///
/// Returns the common result from the first seed.
///
/// # Panics
///
/// Panics if `seeds` is empty, if re-running the same seed diverges, or if any
/// seed produces a different `R`.
pub fn assert_deterministic_across_seeds<R, F>(
    seeds: &[u64],
    num_schedulers: usize,
    mut scenario: F,
) -> R
where
    R: PartialEq + core::fmt::Debug,
    F: FnMut(&mut CoreSimTestVm) -> R,
{
    let Some((&first_seed, rest)) = seeds.split_first() else {
        panic!("assert_deterministic_across_seeds requires at least one seed");
    };
    let expected = {
        let mut sim_a = CoreSimTestVm::new(num_schedulers, first_seed);
        let out_a = scenario(&mut sim_a);
        let mut sim_b = CoreSimTestVm::new(num_schedulers, first_seed);
        let out_b = scenario(&mut sim_b);
        assert_eq!(
            out_a, out_b,
            "same-seed replay diverged for seed {first_seed:#x}"
        );
        out_a
    };
    for &seed in rest {
        let mut sim_a = CoreSimTestVm::new(num_schedulers, seed);
        let out_a = scenario(&mut sim_a);
        let mut sim_b = CoreSimTestVm::new(num_schedulers, seed);
        let out_b = scenario(&mut sim_b);
        assert_eq!(out_a, out_b, "same-seed replay diverged for seed {seed:#x}");
        assert_eq!(
            out_a, expected,
            "outcome for seed {seed:#x} differed from baseline seed {first_seed:#x}"
        );
    }
    expected
}

/// Convenience re-export of destination addressing (`ErlPid`, `RawWord`, `&str`, `String`).
pub type TestDest = CoreDest;
