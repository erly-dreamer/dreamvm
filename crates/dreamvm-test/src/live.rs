//! A persistent embedded VM for process, service, and message tests.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word;
use dreamvm_host_runtime::{
    CodePath, CoreProcessHandle, CoreProcessSpec, EvalError, HandleCall, NoMessage, Node,
    ProcessHandle, ServiceContext, ShutdownOutcome, SlicePolicyError, SpawnError, TypedCallReply,
    TypedGenServer, decode_from_detached,
};
use dreamvm_nif::{Bytes, Decode, OwnedTerm, Request};
use dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught;
use erly_symbols::{Atom, AtomError, Pid};

use crate::source::{Compiled, SourceCall};
use crate::{DEFAULT_CALL_TIMEOUT, TestVmError, Vm};

/// Summary of a [`LiveVm::drain_resource_finalizers`] pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FinalizerDrainStats {
    /// Resource destructors that completed without panicking.
    pub drained_resources: usize,
    /// Magic reference drops and native callable cleanups that completed
    /// without panicking.
    pub drained_magic_refs: usize,
    /// Finalizers whose destructor panicked and was caught.
    pub panicked_destructors: usize,
    /// Resource monitors removed during finalization.
    pub demonitored_count: usize,
}

/// Registered name of the native process that collects messages for
/// [`LiveVm::receive`].
const SINK_NAME: &str = "dreamvm_test_sink";

/// Deadline used by [`LiveVm::assert_received`].
const DEFAULT_RECEIVE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, PartialEq, Eq)]
struct LoadedCodeSnapshot {
    loaded_modules: Vec<Atom>,
    old_modules: Vec<Atom>,
    staged_module_md5s: Vec<(Atom, Vec<u8>)>,
}

impl LoadedCodeSnapshot {
    fn capture(node: &Node, staged_modules: &[Atom], deadline: Instant) -> Result<Self, EvalError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(EvalError::Timeout);
        }
        let mut loaded_modules: Vec<Atom> =
            node.eval_blocking("erlang", "loaded", &[] as &[OwnedTerm], remaining)?;
        loaded_modules.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(EvalError::Timeout);
        }
        let code_info: HashMap<Atom, OwnedTerm> =
            node.eval_blocking("dreamvm", "code_info", &[] as &[OwnedTerm], remaining)?;
        let mut old_modules = code_info
            .get(&Atom::known("old_modules"))
            .and_then(|value| value.decode::<Vec<Atom>>().ok())
            .unwrap_or_default();
        old_modules.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));

        let mut staged_module_md5s = Vec::with_capacity(staged_modules.len());
        for module in staged_modules {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(EvalError::Timeout);
            }
            let md5: Bytes = node.eval_blocking(
                "erlang",
                "get_module_info",
                &[module.clone(), Atom::known("md5")],
                remaining,
            )?;
            staged_module_md5s.push((module.clone(), md5.into_vec()));
        }

        Ok(Self {
            loaded_modules,
            old_modules,
            staged_module_md5s,
        })
    }
}

enum CodeStateCheck {
    Unchanged,
    Mutated,
    TimedOut,
    Unavailable,
}

struct CompileCacheInputs {
    library_dirs: Vec<PathBuf>,
    archive_digests: Vec<(String, String)>,
    modules_digest: [u8; 32],
    applications: Vec<String>,
    initial_code_path: Option<CodePath>,
    staged_modules: Vec<Atom>,
    expected_code_state: Mutex<Option<LoadedCodeSnapshot>>,
}

impl CompileCacheInputs {
    fn code_path_unchanged(&self, node: &Node) -> bool {
        match (&self.initial_code_path, node.code_path()) {
            (Some(initial), Some(current)) => {
                *current.read().unwrap_or_else(PoisonError::into_inner) == *initial
            }
            (None, None) => true,
            _ => false,
        }
    }

    fn check_loaded_code(&self, node: &Node, deadline: Instant) -> CodeStateCheck {
        let expected = self
            .expected_code_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(expected) = expected else {
            return CodeStateCheck::Unavailable;
        };
        match LoadedCodeSnapshot::capture(node, &self.staged_modules, deadline) {
            Ok(current) if current == expected => CodeStateCheck::Unchanged,
            Ok(_) => CodeStateCheck::Mutated,
            Err(EvalError::Timeout) => CodeStateCheck::TimedOut,
            Err(_) => CodeStateCheck::Unavailable,
        }
    }

    fn refresh_loaded_code(&self, node: &Node) {
        let deadline = dreamvm_core_actor::instant_after(Duration::from_secs(5));
        let refreshed = LoadedCodeSnapshot::capture(node, &self.staged_modules, deadline).ok();
        *self
            .expected_code_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = refreshed;
    }
}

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
    compile_cache_inputs: Option<CompileCacheInputs>,
    dynamic_code_mutated: AtomicBool,
    vm_stopped: Arc<AtomicBool>,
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

    /// Start a persistent VM with the modules and code path configured on `vm`.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Boot`] when the runtime or a staged module cannot
    /// start, and [`TestVmError::Spawn`] when the message sink cannot register.
    pub fn start(vm: Vm) -> Result<Self, TestVmError> {
        let has_code_path = vm.has_code_path();
        let cache_library_dirs = vm.library_dirs.clone();
        let cache_archive_digests: Vec<(String, String)> = vm
            .embedded_archives
            .iter()
            .map(|archive| (archive.root().to_owned(), archive.sha256()))
            .collect();
        let cache_modules_digest = vm.modules_digest();
        let cache_applications = vm.applications.clone();
        let mut staged_modules: Vec<Atom> = vm
            .modules
            .iter()
            .filter_map(|(name, _)| name.parse::<Atom>().ok())
            .collect();
        staged_modules.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
        staged_modules.dedup();
        let runtime = dreamvm_host_runtime::Vm::start_blocking(vm.runtime_config())
            .map_err(|error| TestVmError::Boot(Box::new(error)))?;
        let vm_stopped = Arc::new(AtomicBool::new(false));
        {
            let stopped = Arc::clone(&vm_stopped);
            dreamvm_host_runtime::internal_seams::vm_core(&runtime).on_vm_stop(move || {
                stopped.store(true, Ordering::Release);
            });
        }
        let node = runtime.node().clone();
        let compile_cache_inputs = if has_code_path {
            let initial_code_path = node
                .code_path()
                .map(|cp| cp.read().unwrap_or_else(PoisonError::into_inner).clone());
            let initial_code_state = LoadedCodeSnapshot::capture(
                &node,
                &staged_modules,
                dreamvm_core_actor::instant_after(Duration::from_secs(5)),
            )
            .ok();
            Some(CompileCacheInputs {
                library_dirs: cache_library_dirs,
                archive_digests: cache_archive_digests,
                modules_digest: cache_modules_digest,
                applications: cache_applications,
                initial_code_path,
                staged_modules,
                expected_code_state: Mutex::new(initial_code_state),
            })
        } else {
            None
        };
        let (tx, sink_rx) = mpsc::channel();
        let sink = dreamvm_host_runtime::internal_seams::node_core(&node)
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
            compile_cache_inputs,
            dynamic_code_mutated: AtomicBool::new(false),
            vm_stopped,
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
    #[doc(hidden)]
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
    #[doc(hidden)]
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
    #[doc(hidden)]
    pub fn boot_test_elixir<R>(f: impl FnOnce(&mut Self) -> R) -> R {
        let mut vm = Self::with_elixir().unwrap_or_else(|error| panic!("boot test VM: {error}"));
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
    /// [`TestVmError::ReceiveMismatch`] with the original term and decode error
    /// when the message does not match `T`.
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
    /// [`TestVmError::ReceiveMismatch`] with the original term and decode error
    /// when the message does not match `T`.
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
    /// Choose a window long enough for any delivery the test expects to rule out.
    ///
    /// # Panics
    ///
    /// Panics when a message arrives or the sink stops before `window` elapses.
    pub fn assert_no_message(&self, window: Duration) {
        match self.sink_rx.recv_timeout(window) {
            Ok(message) => {
                let term =
                    dreamvm_host_runtime::internal_seams::detached_to_owned(&self.node, &message);
                panic!(
                    "a sink message arrived during the {window:?} quiet window: {}",
                    term.display_limited(200),
                );
            }
            Err(RecvTimeoutError::Disconnected) => panic!("{}", TestVmError::SinkStopped),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }

    /// Send an exit signal with reason `kill` to a local process.
    ///
    /// The signal is asynchronous; the process may still be exiting when this
    /// returns. Matches OTP's `exit(Pid, kill)` contract: killing an already
    /// dead local process belonging to this VM incarnation is a no-op returning
    /// `Ok(())`.
    ///
    /// # Errors
    ///
    /// [`TestVmError::NotLocalPid`] when `pid` does not belong to this VM's
    /// node name and creation, and [`TestVmError::SchedulerStopped`] when the
    /// VM itself has stopped.
    pub fn kill(&self, pid: &Pid) -> Result<(), TestVmError> {
        let local_node = self.node.name().as_str();
        let local_creation = self.sink.pid().creation();
        if pid.node().as_str() != local_node || pid.creation() != local_creation {
            return Err(TestVmError::NotLocalPid(pid.clone()));
        }
        let raw = erly_pid_to_local_raw_word(pid, local_node, local_creation)
            .ok_or_else(|| TestVmError::NotLocalPid(pid.clone()))?;
        if dreamvm_host_runtime::internal_seams::node_core(&self.node).exit_raw(raw, "kill") {
            return Ok(());
        }
        if self.is_vm_stopped() {
            return Err(TestVmError::SchedulerStopped);
        }
        Ok(())
    }

    fn is_vm_stopped(&self) -> bool {
        self.vm.is_none()
            || self.vm_stopped.load(Ordering::Acquire)
            || matches!(
                self.node.set_slice_policy(self.node.slice_policy()),
                Err(SlicePolicyError::VmStopped)
            )
    }

    /// Read and load a `.beam` file into the running VM, returning its module
    /// name.
    ///
    /// # Errors
    ///
    /// [`TestVmError::BeamRead`] when the file cannot be read, or
    /// [`TestVmError::Eval`] when the image fails validation or the VM stopped.
    pub fn load(&self, path: impl AsRef<Path>) -> Result<Atom, TestVmError> {
        let bytes = std::fs::read(path).map_err(TestVmError::BeamRead)?;
        self.load_beam(&bytes)
    }

    /// Load a `.beam` image into the running VM and return its module name.
    ///
    /// # Errors
    ///
    /// [`TestVmError::Eval`] when the image fails validation or the VM stopped.
    pub fn load_beam(&self, bytes: &[u8]) -> Result<Atom, TestVmError> {
        let loaded = self.node.load_beam_bytes_blocking(bytes)?;
        self.dynamic_code_mutated.store(true, Ordering::Release);
        Ok(loaded)
    }

    /// Apply an exported `module:function` on the persistent VM and return its
    /// [`OwnedTerm`] result.
    ///
    /// Uses the default 60 second deadline; see [`LiveVm::call_with_timeout`]
    /// for an explicit timeout.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::CallTimeout`] or [`TestVmError::Eval`].
    pub fn call(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
    ) -> Result<OwnedTerm, TestVmError> {
        self.call_with_timeout(module, function, args, DEFAULT_CALL_TIMEOUT)
    }

    /// [`LiveVm::call`] with an explicit deadline.
    ///
    /// # Errors
    ///
    /// As [`LiveVm::call`].
    pub fn call_with_timeout(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
        timeout: Duration,
    ) -> Result<OwnedTerm, TestVmError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        self.call_until(module, function, args, deadline, timeout)
    }

    fn call_until(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
        deadline: Instant,
        timeout: Duration,
    ) -> Result<OwnedTerm, TestVmError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(TestVmError::CallTimeout { timeout });
        }
        self.dynamic_code_mutated.store(true, Ordering::Release);
        self.node
            .eval_blocking::<OwnedTerm>(module, function, args, remaining)
            .map_err(|error| match error {
                dreamvm_host_runtime::EvalError::Timeout => TestVmError::CallTimeout { timeout },
                other => TestVmError::Eval(other),
            })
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
        self.call_typed_with_timeout(module, function, args, DEFAULT_CALL_TIMEOUT)
    }

    /// [`LiveVm::call_typed`] with an explicit deadline.
    ///
    /// `timeout` starts before encoding `args` and covers evaluation.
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
        let deadline = dreamvm_core_actor::instant_after(timeout);
        if Instant::now() >= deadline {
            return Err(TestVmError::CallTimeout { timeout });
        }
        let mut encoder = crate::NodeCallArgEncoder(&self.node);
        let encoded = args.encode_with(&mut encoder)?;
        let out = self.call_until(module, function, &encoded, deadline, timeout)?;
        Ok(out.decode()?)
    }

    /// Compile inline Erlang module source inside this VM without loading it.
    ///
    /// When this VM was started with an OTP code path and has not dynamically
    /// loaded or evaluated code or mutated its code path since boot,
    /// successful compilations are cached in memory by content and environment
    /// hash across tests in the same binary.
    ///
    /// # Errors
    ///
    /// As [`Vm::compile_erl`], plus [`TestVmError::CallTimeout`].
    pub fn compile_erl(&self, source: &str, timeout: Duration) -> Result<Compiled, TestVmError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        if !self.dynamic_code_mutated.load(Ordering::Acquire)
            && let Some(inputs) = &self.compile_cache_inputs
            && inputs.code_path_unchanged(&self.node)
            && let Some(fp) = crate::compile_fingerprint_from_parts(
                &inputs.library_dirs,
                &inputs.archive_digests,
                inputs.modules_digest,
                &inputs.applications,
            )
        {
            match inputs.check_loaded_code(&self.node, deadline) {
                CodeStateCheck::Unchanged => {
                    let key = crate::compile_erl_cache_key(fp, source);
                    if let Some(cached) = crate::compile_erl_cache_get(&key) {
                        return Ok(cached);
                    }
                    let compiled = SourceCall::with_deadline(&self.node, timeout, deadline)
                        .compile_erl(source)?;
                    // `compile_erl` lazily loads OTP compiler modules from the
                    // unchanged code path without loading the compiled user
                    // module; refresh the expected snapshot so repeated
                    // `compile_erl` calls remain cache-eligible.
                    if inputs.code_path_unchanged(&self.node)
                        && !self.dynamic_code_mutated.load(Ordering::Acquire)
                    {
                        inputs.refresh_loaded_code(&self.node);
                    }
                    crate::compile_erl_cache_insert(key, compiled.clone());
                    return Ok(compiled);
                }
                CodeStateCheck::Mutated => {
                    self.dynamic_code_mutated.store(true, Ordering::Release);
                }
                CodeStateCheck::TimedOut => {
                    return Err(TestVmError::CallTimeout { timeout });
                }
                CodeStateCheck::Unavailable => {}
            }
        }
        SourceCall::with_deadline(&self.node, timeout, deadline).compile_erl(source)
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

    /// Evaluate an Erlang expression sequence inside this VM using the default
    /// 60 second deadline, so it can call registered processes and native
    /// services.
    ///
    /// Use [`LiveVm::eval_erl_with_timeout`] for an explicit deadline.
    ///
    /// # Errors
    ///
    /// As [`Vm::eval_erl`], plus [`TestVmError::CallTimeout`].
    pub fn eval_erl(&self, source: &str) -> Result<OwnedTerm, TestVmError> {
        self.eval_erl_with_timeout(source, DEFAULT_CALL_TIMEOUT)
    }

    /// [`LiveVm::eval_erl`] with an explicit deadline.
    ///
    /// # Errors
    ///
    /// As [`LiveVm::eval_erl`].
    pub fn eval_erl_with_timeout(
        &self,
        source: &str,
        timeout: Duration,
    ) -> Result<OwnedTerm, TestVmError> {
        self.eval_erl_with(source, &[], timeout)
    }

    /// [`LiveVm::eval_erl`] with Rust-supplied variables bound and an explicit
    /// deadline.
    ///
    /// # Errors
    ///
    /// As [`LiveVm::eval_erl`], plus [`TestVmError::ErlEval`] if `bindings`
    /// contains duplicate variable names.
    pub fn eval_erl_with(
        &self,
        source: &str,
        bindings: &[(&str, OwnedTerm)],
        timeout: Duration,
    ) -> Result<OwnedTerm, TestVmError> {
        self.dynamic_code_mutated.store(true, Ordering::Release);
        SourceCall::new(&self.node, timeout).eval_erl(source, bindings)
    }

    /// Evaluate an Elixir expression inside this VM using the default 60 second
    /// deadline.
    ///
    /// Use [`LiveVm::eval_ex_with_timeout`] for an explicit deadline.
    ///
    /// # Errors
    ///
    /// As [`Vm::eval_ex`], plus [`TestVmError::CallTimeout`].
    pub fn eval_ex(&self, source: &str) -> Result<OwnedTerm, TestVmError> {
        self.eval_ex_with_timeout(source, DEFAULT_CALL_TIMEOUT)
    }

    /// [`LiveVm::eval_ex`] with an explicit deadline.
    ///
    /// # Errors
    ///
    /// As [`LiveVm::eval_ex`].
    pub fn eval_ex_with_timeout(
        &self,
        source: &str,
        timeout: Duration,
    ) -> Result<OwnedTerm, TestVmError> {
        self.eval_ex_with(source, &[], timeout)
    }

    /// [`LiveVm::eval_ex`] with Rust-supplied variables bound and an explicit
    /// deadline.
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
        self.dynamic_code_mutated.store(true, Ordering::Release);
        SourceCall::new(&self.node, timeout).eval_ex(source, bindings)
    }

    /// Run the destructors of resources whose last handle has been dropped.
    ///
    /// Call this before asserting a resource count after dropping handles.
    pub fn drain_resource_finalizers(&self) -> FinalizerDrainStats {
        let core = dreamvm_host_runtime::internal_seams::node_core(&self.node);
        let stats = drain_shared_cold_finalizers_caught(core.resource_table());
        FinalizerDrainStats {
            drained_resources: stats.drained_resources,
            drained_magic_refs: stats.drained_magic_refs,
            panicked_destructors: stats.panicked_destructors,
            demonitored_count: stats.demonitored.len(),
        }
    }

    /// Stop the VM, draining its processes, and report how shutdown ended.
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
        let core = dreamvm_host_runtime::internal_seams::node_core(&self.node);
        match decode_from_detached(message, core.atoms(), Some(core.resource_table())) {
            Ok(value) => Ok(value),
            Err(source) => {
                let term =
                    dreamvm_host_runtime::internal_seams::detached_to_owned(&self.node, message);
                Err(TestVmError::ReceiveMismatch { term, source })
            }
        }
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
        .spawn_service_once_with_blocking(
            Stub::<R, _> {
                handler,
                request: PhantomData,
            },
            dreamvm_host_runtime::OnceServiceOptions::named(atom),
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
