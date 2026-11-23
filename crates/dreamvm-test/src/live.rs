//! A persistent embedded VM for process, service, and message tests.

use std::marker::PhantomData;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_heap::cold_resources::FinalizerDrainStats;
use dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word;
use dreamvm_host_runtime::{
    CoreProcessHandle, CoreProcessSpec, HandleCall, NoMessage, Node, ProcessHandle, ServiceContext,
    ServiceStart, ShutdownOutcome, SpawnError, TypedCallReply, TypedGenServer,
    decode_from_detached,
};
use dreamvm_nif::{Decode, OwnedTerm, Request};
use dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught;
use erly_symbols::{Atom, AtomError, Pid};

use crate::source::{Compiled, SourceCall};
use crate::{TestVmError, Vm};

/// Registered name of the native process that collects messages for
/// [`LiveVm::receive`].
const SINK_NAME: &str = "dreamvm_test_sink";

/// Deadline used by [`LiveVm::assert_received`].
const DEFAULT_RECEIVE_TIMEOUT: Duration = Duration::from_secs(1);

/// A persistent VM for process and message tests.
///
/// Processes, registered names, loaded modules, and services stay alive until
/// the `LiveVm` is dropped or [stopped](LiveVm::stop). Each `LiveVm` starts a
/// native sink process registered as `dreamvm_test_sink`; BEAM code and Rust
/// services send to it, and the test reads those messages back with
/// [`LiveVm::receive`] and the assertion helpers.
///
/// ```no_run
/// use std::time::Duration;
/// use dreamvm_test::LiveVm;
///
/// let vm = LiveVm::new();
/// vm.node().send_blocking(vm.sink(), 42_i64)?;
/// assert_eq!(vm.assert_received::<i64>(), 42);
/// vm.assert_no_message(Duration::from_millis(20));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct LiveVm {
    sink_rx: Receiver<DetachedTerm>,
    sink: CoreProcessHandle,
    node: Node,
    code_path_fingerprint: Option<[u8; 32]>,
    vm: Option<dreamvm_host_runtime::Vm>,
}

impl Default for LiveVm {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveVm {
    /// Start a persistent VM with no preloaded modules and no OTP code path.
    ///
    /// # Panics
    ///
    /// Panics if the runtime cannot start. Use
    /// [`LiveVm::start`]`(`[`Vm::new`]`())` to receive the failure as a value.
    #[must_use]
    pub fn new() -> Self {
        Self::start(Vm::new()).unwrap_or_else(|error| panic!("start test VM: {error}"))
    }

    /// Start a persistent VM whose code path resolves installed OTP modules.
    ///
    /// # Errors
    ///
    /// As [`Vm::with_otp`] and [`LiveVm::start`].
    pub fn with_otp() -> Result<Self, TestVmError> {
        Self::start(Vm::with_otp()?)
    }

    /// Start a persistent VM over an explicit OTP installation root.
    ///
    /// # Errors
    ///
    /// As [`Vm::with_otp_root`] and [`LiveVm::start`].
    pub fn with_otp_root(root: impl AsRef<Path>) -> Result<Self, TestVmError> {
        Self::start(Vm::with_otp_root(root)?)
    }

    /// Start a persistent VM whose code path resolves installed OTP and Elixir
    /// modules, with the `elixir` application started so `defmodule` works.
    ///
    /// # Errors
    ///
    /// As [`Vm::with_elixir`] and [`LiveVm::start`].
    pub fn with_elixir() -> Result<Self, TestVmError> {
        Self::start(Vm::with_elixir()?.start_application("elixir"))
    }

    /// Start a persistent VM over explicit OTP and Elixir installation roots,
    /// with the `elixir` application started.
    ///
    /// # Errors
    ///
    /// As [`Vm::with_elixir_roots`] and [`LiveVm::start`].
    pub fn with_elixir_roots(
        otp_root: impl AsRef<Path>,
        elixir_root: impl AsRef<Path>,
    ) -> Result<Self, TestVmError> {
        Self::start(Vm::with_elixir_roots(otp_root, elixir_root)?.start_application("elixir"))
    }

    /// Start a persistent hermetic VM backed by the build-time embedded OTP
    /// archive (`feature = "embedded-otp"`).
    ///
    /// # Errors
    ///
    /// As [`LiveVm::start`].
    #[cfg(feature = "embedded-otp")]
    pub fn with_embedded_otp() -> Result<Self, TestVmError> {
        Self::start(Vm::with_embedded_otp())
    }

    /// Start a persistent hermetic VM backed by the build-time embedded OTP and
    /// Elixir archives, with the `elixir` application started
    /// (`feature = "embedded-elixir"`).
    ///
    /// # Errors
    ///
    /// As [`LiveVm::start`].
    #[cfg(feature = "embedded-elixir")]
    pub fn with_embedded_elixir() -> Result<Self, TestVmError> {
        Self::start(Vm::with_embedded_elixir().start_application("elixir"))
    }

    /// Start a persistent VM with the modules and code path configured on `vm`.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Boot`] when the runtime or a staged module cannot
    /// start, and [`TestVmError::Spawn`] when the message sink cannot register.
    pub fn start(vm: Vm) -> Result<Self, TestVmError> {
        let code_path_fingerprint = vm.code_path_fingerprint();
        let runtime = dreamvm_host_runtime::Vm::start_blocking(vm.runtime_config())
            .map_err(|error| TestVmError::Boot(Box::new(error)))?;
        let node = runtime.node().clone();
        let (tx, sink_rx) = mpsc::channel();
        let sink = node
            .core()
            .spawn_process(
                CoreProcessSpec::async_fn(move |ctx| async move {
                    loop {
                        if tx.send(ctx.recv_raw().await).is_err() {
                            break;
                        }
                    }
                })
                .named(SINK_NAME),
            )
            .map_err(|error| TestVmError::Spawn(format!("{SINK_NAME}: {error}")))?;
        Ok(Self {
            sink_rx,
            sink,
            node,
            code_path_fingerprint,
            vm: Some(runtime),
        })
    }

    /// Start a minimal [`LiveVm`], pass it to `f`, stop it cleanly, and return
    /// the closure's result.
    ///
    /// This is the expansion target of `#[dreamvm_test::test]` on `&mut LiveVm`.
    ///
    /// # Panics
    ///
    /// Panics if the runtime cannot start.
    pub fn boot_test<R>(f: impl FnOnce(&mut Self) -> R) -> R {
        let mut vm = Self::new();
        let out = f(&mut vm);
        let _ = vm.stop();
        out
    }

    /// Start an OTP-backed [`LiveVm`], pass it to `f`, stop it cleanly, and
    /// return the closure's result.
    ///
    /// This is the expansion target of `#[dreamvm_test::test(otp)]` on
    /// `&mut LiveVm`.
    ///
    /// # Panics
    ///
    /// Panics if [`LiveVm::with_otp`] cannot locate a usable OTP installation
    /// or start the runtime.
    pub fn boot_test_otp<R>(f: impl FnOnce(&mut Self) -> R) -> R {
        let mut vm = Self::with_otp().unwrap_or_else(|error| panic!("boot test VM: {error}"));
        let out = f(&mut vm);
        let _ = vm.stop();
        out
    }

    /// Start an OTP + Elixir-backed [`LiveVm`], pass it to `f`, stop it
    /// cleanly, and return the closure's result.
    ///
    /// This is the expansion target of `#[dreamvm_test::test(elixir)]` on
    /// `&mut LiveVm`.
    ///
    /// # Panics
    ///
    /// Panics if [`LiveVm::with_elixir`] cannot locate usable OTP and Elixir
    /// installations or start the runtime.
    pub fn boot_test_elixir<R>(f: impl FnOnce(&mut Self) -> R) -> R {
        let mut vm = Self::with_elixir().unwrap_or_else(|error| panic!("boot test VM: {error}"));
        let out = f(&mut vm);
        let _ = vm.stop();
        out
    }

    /// Start a hermetic OTP-backed [`LiveVm`] via [`LiveVm::with_embedded_otp`],
    /// pass it to `f`, stop it cleanly, and return the closure's result
    /// (`feature = "embedded-otp"`).
    ///
    /// This is the expansion target of `#[dreamvm_test::test(embedded_otp)]` on
    /// `&mut LiveVm`.
    ///
    /// # Panics
    ///
    /// Panics if [`LiveVm::with_embedded_otp`] fails to start.
    #[cfg(feature = "embedded-otp")]
    pub fn boot_test_embedded_otp<R>(f: impl FnOnce(&mut Self) -> R) -> R {
        let mut vm =
            Self::with_embedded_otp().unwrap_or_else(|error| panic!("boot test VM: {error}"));
        let out = f(&mut vm);
        let _ = vm.stop();
        out
    }

    /// Start a hermetic OTP + Elixir-backed [`LiveVm`] via
    /// [`LiveVm::with_embedded_elixir`], pass it to `f`, stop it cleanly, and
    /// return the closure's result (`feature = "embedded-elixir"`).
    ///
    /// This is the expansion target of `#[dreamvm_test::test(embedded_elixir)]`
    /// on `&mut LiveVm`.
    ///
    /// # Panics
    ///
    /// Panics if [`LiveVm::with_embedded_elixir`] fails to start.
    #[cfg(feature = "embedded-elixir")]
    pub fn boot_test_embedded_elixir<R>(f: impl FnOnce(&mut Self) -> R) -> R {
        let mut vm =
            Self::with_embedded_elixir().unwrap_or_else(|error| panic!("boot test VM: {error}"));
        let out = f(&mut vm);
        let _ = vm.stop();
        out
    }

    /// The node handle for sending, calling, spawning processes, starting
    /// services, and evaluating loaded functions.
    #[must_use]
    pub fn node(&self) -> &Node {
        &self.node
    }

    /// The registered name of the message sink.
    #[must_use]
    pub fn sink(&self) -> Atom {
        Atom::known(SINK_NAME)
    }

    /// The pid of the message sink.
    #[must_use]
    pub fn sink_pid(&self) -> Pid {
        self.sink.pid()
    }

    /// Wait up to `timeout` for the next sink message and decode it as `T`.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ReceiveTimeout`] when nothing arrives in time,
    /// [`TestVmError::SinkStopped`] when the sink process has exited, and
    /// [`TestVmError::Decode`] when the message does not match `T`.
    pub fn receive<T>(&self, timeout: Duration) -> Result<T, TestVmError>
    where
        T: for<'a> Decode<'a>,
    {
        match self.sink_rx.recv_timeout(timeout) {
            Ok(message) => self.decode_message(&message),
            Err(RecvTimeoutError::Timeout) => Err(TestVmError::ReceiveTimeout { timeout }),
            Err(RecvTimeoutError::Disconnected) => Err(TestVmError::SinkStopped),
        }
    }

    /// Take a sink message that has already arrived, without waiting.
    ///
    /// Returns `Ok(None)` only when the sink is alive and currently empty.
    ///
    /// # Errors
    ///
    /// [`TestVmError::SinkStopped`] when the sink process has exited and
    /// [`TestVmError::Decode`] when the message does not match `T`.
    pub fn try_receive<T>(&self) -> Result<Option<T>, TestVmError>
    where
        T: for<'a> Decode<'a>,
    {
        match self.sink_rx.try_recv() {
            Ok(message) => self.decode_message(&message).map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(TestVmError::SinkStopped),
        }
    }

    /// Assert that a sink message of type `T` arrives within one second.
    ///
    /// # Panics
    ///
    /// Panics with the typed failure when no message arrives or it does not
    /// decode as `T`.
    #[must_use]
    pub fn assert_received<T>(&self) -> T
    where
        T: for<'a> Decode<'a>,
    {
        self.assert_received_within(DEFAULT_RECEIVE_TIMEOUT)
    }

    /// Assert that a sink message of type `T` arrives within `timeout`.
    ///
    /// # Panics
    ///
    /// Panics with the typed failure when no message arrives or it does not
    /// decode as `T`.
    #[must_use]
    pub fn assert_received_within<T>(&self, timeout: Duration) -> T
    where
        T: for<'a> Decode<'a>,
    {
        self.receive(timeout)
            .unwrap_or_else(|error| panic!("expected a sink message within {timeout:?}: {error}"))
    }

    /// Assert that no sink message arrives during `window`.
    ///
    /// A stopped sink counts as quiet. Choose a window long enough for any
    /// delivery the test expects to rule out.
    ///
    /// # Panics
    ///
    /// Panics when a message arrives before `window` elapses.
    pub fn assert_no_message(&self, window: Duration) {
        if self.sink_rx.recv_timeout(window).is_ok() {
            panic!("a sink message arrived during the {window:?} quiet window");
        }
    }

    /// Send an exit signal with reason `kill` to a local process.
    ///
    /// The signal is asynchronous; the process may still be exiting when this
    /// returns.
    ///
    /// # Errors
    ///
    /// [`TestVmError::NotLocalPid`] when `pid` does not belong to this VM, and
    /// [`TestVmError::SchedulerStopped`] when the VM can no longer accept the
    /// signal.
    pub fn kill(&self, pid: &Pid) -> Result<(), TestVmError> {
        if pid.node().as_str() != self.node.name().as_str() {
            return Err(TestVmError::NotLocalPid(pid.clone()));
        }
        let raw = erly_pid_to_local_raw_word(pid, pid.node().as_str(), pid.creation())
            .ok_or_else(|| TestVmError::NotLocalPid(pid.clone()))?;
        if self.node.core().exit_raw(raw, "kill") {
            Ok(())
        } else {
            Err(TestVmError::SchedulerStopped)
        }
    }

    /// Load a `.beam` image into the running VM and return its module name.
    ///
    /// # Errors
    ///
    /// [`TestVmError::Eval`] when the image fails validation or the VM stopped.
    pub fn load_beam(&self, bytes: &[u8]) -> Result<Atom, TestVmError> {
        Ok(self.node.load_beam_bytes(bytes)?)
    }

    /// Apply an exported `module:function` on the persistent VM with typed
    /// [`crate::CallArgs`] and decode the return value as `R`.
    ///
    /// Uses the default 60 second deadline; see [`LiveVm::call_typed_with_timeout`]
    /// for an explicit timeout.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Encode`], [`TestVmError::Decode`],
    /// [`TestVmError::CallTimeout`], or [`TestVmError::Eval`].
    pub fn call_typed<Args, R>(
        &self,
        module: &str,
        function: &str,
        args: Args,
    ) -> Result<R, TestVmError>
    where
        Args: crate::CallArgs,
        R: for<'a> Decode<'a>,
    {
        self.call_typed_with_timeout(module, function, args, crate::DEFAULT_CALL_TIMEOUT)
    }

    /// [`LiveVm::call_typed`] with an explicit deadline.
    ///
    /// # Errors
    ///
    /// As [`LiveVm::call_typed`].
    pub fn call_typed_with_timeout<Args, R>(
        &self,
        module: &str,
        function: &str,
        args: Args,
        timeout: Duration,
    ) -> Result<R, TestVmError>
    where
        Args: crate::CallArgs,
        R: for<'a> Decode<'a>,
    {
        let encoded = args.into_owned_terms()?;
        let out = self
            .node
            .eval_blocking::<OwnedTerm, OwnedTerm>(module, function, &encoded, timeout)
            .map_err(|error| match error {
                dreamvm_host_runtime::EvalError::Timeout => TestVmError::CallTimeout { timeout },
                other => TestVmError::Eval(other),
            })?;
        Ok(out.decode()?)
    }

    /// Compile inline Erlang module source inside this VM without loading it.
    ///
    /// When this VM was started with an OTP code path, successful compilations
    /// are cached in memory by content hash across tests in the same binary.
    ///
    /// # Errors
    ///
    /// As [`Vm::compile_erl`], plus [`TestVmError::CallTimeout`].
    pub fn compile_erl(&self, source: &str, timeout: Duration) -> Result<Compiled, TestVmError> {
        if let Some(fp) = self.code_path_fingerprint {
            let key = crate::compile_erl_cache_key(fp, source);
            if let Some(cached) = crate::compile_erl_cache_get(&key) {
                return Ok(cached);
            }
            let compiled = SourceCall::new(&self.node, timeout).compile_erl(source)?;
            crate::compile_erl_cache_insert(key, compiled.clone());
            return Ok(compiled);
        }
        SourceCall::new(&self.node, timeout).compile_erl(source)
    }

    /// Compile inline Erlang module source inside this VM and load it.
    ///
    /// All compiler stages share `timeout`.
    ///
    /// # Errors
    ///
    /// As [`Vm::compile_erl`], plus [`TestVmError::CallTimeout`] and
    /// [`TestVmError::Eval`] when the image cannot be loaded.
    pub fn load_erl(&self, source: &str, timeout: Duration) -> Result<Compiled, TestVmError> {
        let compiled = self.compile_erl(source, timeout)?;
        self.load_beam(&compiled.bytes)?;
        Ok(compiled)
    }

    /// Evaluate an Erlang expression sequence inside this VM, so it can call
    /// registered processes and native services.
    ///
    /// # Errors
    ///
    /// As [`Vm::eval_erl`], plus [`TestVmError::CallTimeout`].
    pub fn eval_erl(&self, source: &str, timeout: Duration) -> Result<OwnedTerm, TestVmError> {
        self.eval_erl_with(source, &[], timeout)
    }

    /// [`LiveVm::eval_erl`] with Rust-supplied variables bound.
    ///
    /// # Errors
    ///
    /// As [`LiveVm::eval_erl`].
    pub fn eval_erl_with(
        &self,
        source: &str,
        bindings: &[(&str, OwnedTerm)],
        timeout: Duration,
    ) -> Result<OwnedTerm, TestVmError> {
        SourceCall::new(&self.node, timeout).eval_erl(source, bindings)
    }

    /// Evaluate an Elixir expression inside this VM.
    ///
    /// # Errors
    ///
    /// As [`Vm::eval_ex`], plus [`TestVmError::CallTimeout`].
    pub fn eval_ex(&self, source: &str, timeout: Duration) -> Result<OwnedTerm, TestVmError> {
        self.eval_ex_with(source, &[], timeout)
    }

    /// [`LiveVm::eval_ex`] with Rust-supplied variables bound.
    ///
    /// # Errors
    ///
    /// As [`LiveVm::eval_ex`].
    pub fn eval_ex_with(
        &self,
        source: &str,
        bindings: &[(&str, OwnedTerm)],
        timeout: Duration,
    ) -> Result<OwnedTerm, TestVmError> {
        SourceCall::new(&self.node, timeout).eval_ex(source, bindings)
    }

    /// Run the destructors of resources whose last handle has been dropped.
    ///
    /// Call this before asserting a resource count after dropping handles.
    pub fn drain_resource_finalizers(&self) -> FinalizerDrainStats {
        drain_shared_cold_finalizers_caught(self.node.core().resource_table())
    }

    /// Stop the VM, draining its processes, and report how shutdown ended.
    #[must_use]
    pub fn stop(mut self) -> ShutdownOutcome {
        let _ = self.sink.exit("kill");
        match self.vm.take() {
            Some(vm) => vm.stop_blocking(),
            None => ShutdownOutcome::Drained,
        }
    }

    fn decode_message<T>(&self, message: &DetachedTerm) -> Result<T, TestVmError>
    where
        T: for<'a> Decode<'a>,
    {
        let core = self.node.core();
        Ok(decode_from_detached(
            message,
            core.atoms(),
            Some(core.resource_table()),
        )?)
    }
}

impl Drop for LiveVm {
    fn drop(&mut self) {
        if let Some(vm) = self.vm.take() {
            let _ = self.sink.exit("kill");
            let _ = vm.stop_blocking();
        }
    }
}

/// Why [`stub_server`] could not start a server.
#[derive(Debug, thiserror::Error)]
pub enum StubServerError {
    /// The registered name exceeds the BEAM atom length limit.
    #[error("invalid stub server name: {source}")]
    InvalidName {
        /// The atom validation failure.
        #[source]
        source: AtomError,
    },

    /// DREAM could not register or start the server.
    #[error("could not start stub server {name:?}: {source}")]
    Spawn {
        /// The requested registered name.
        name: String,
        /// The runtime spawn failure.
        #[source]
        source: SpawnError,
    },
}

/// Start a typed test server in `vm` under the registered `name`.
///
/// Calls use the normal gen-server mailbox, registration, monitor, and reply
/// paths; only the callback is reduced to a closure. `R` is the same
/// [`Request`] type application services use, so its reply type determines both
/// the closure result and what [`ProcessHandle::call_blocking`] decodes. BEAM
/// code reaches the server with `gen_server:call(Name, Request)`.
///
/// The closure may keep state between calls. It runs on the VM's service task
/// and must therefore be `Send + 'static`.
///
/// ```no_run
/// use dreamvm_test::{Decode, Encode, LiveVm, Request, stub_server};
///
/// #[derive(Decode, Encode)]
/// struct Double(i64);
///
/// impl Request for Double {
///     type Reply = i64;
/// }
///
/// let vm = LiveVm::new();
/// let doubler = stub_server::<Double>(&vm, "doubler", |request| request.0 * 2)?;
///
/// assert_eq!(
///     doubler.call_blocking(Double(21), std::time::Duration::from_secs(2))?,
///     42
/// );
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// [`StubServerError::InvalidName`] when `name` is too long for a BEAM atom,
/// and [`StubServerError::Spawn`] when the VM has stopped or the name is
/// already registered.
pub fn stub_server<R>(
    vm: &LiveVm,
    name: &str,
    handler: impl FnMut(R) -> R::Reply + Send + 'static,
) -> Result<ProcessHandle, StubServerError>
where
    R: Request + for<'a> Decode<'a> + Send + 'static,
    R::Reply: Send + 'static,
{
    let atom = name
        .parse::<Atom>()
        .map_err(|source| StubServerError::InvalidName { source })?;
    vm.node()
        .spawn_service_once_blocking(
            ServiceStart::typed(Stub::<R, _> {
                handler,
                request: PhantomData,
            })
            .registered(atom),
        )
        .map_err(|source| StubServerError::Spawn {
            name: name.to_owned(),
            source,
        })
}

struct Stub<R, F> {
    handler: F,
    request: PhantomData<fn(R)>,
}

impl<R, F> HandleCall<R> for Stub<R, F>
where
    R: Request + for<'a> Decode<'a> + Send + 'static,
    R::Reply: Send + 'static,
    F: FnMut(R) -> R::Reply + Send + 'static,
{
    fn handle_call(
        &mut self,
        request: R,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<R::Reply, Self> {
        TypedCallReply::Reply((self.handler)(request))
    }
}

impl<R, F> TypedGenServer for Stub<R, F>
where
    R: Request + for<'a> Decode<'a> + Send + 'static,
    R::Reply: Send + 'static,
    F: FnMut(R) -> R::Reply + Send + 'static,
{
    type Calls = R;
    type Cast = NoMessage;
    type Info = NoMessage;
}
