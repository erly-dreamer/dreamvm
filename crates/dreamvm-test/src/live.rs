//! Persistent test VM support.
//!
//! [`LiveVm`] keeps a scheduler running across test operations. It installs a
//! native sink process that forwards received terms to the asserting thread,
//! allowing synchronous message assertions without reading process state from
//! outside the scheduler.
//!
//! - [`LiveVm::sink`] is the name tests send to (`node.send(vm.sink(), &msg)`).
//! - [`LiveVm::receive`] and [`LiveVm::try_receive`] provide typed results.
//! - [`LiveVm::assert_received`] / [`LiveVm::assert_no_message`] are assertion
//!   sugar for tests that need a running VM.
//! - [`LiveVm::drain`] fences accepted VM ingress and waits for finite runnable
//!   scheduler work and native mailbox delivery to quiesce.
//! - [`LiveVm::kill`] terminates a local pid.

use std::path::Path;
use std::sync::mpsc::{Receiver as StdReceiver, Sender as StdSender};
use std::time::Duration;

use dreamvm_host_runtime::{ClockCapabilityError, Node, SchedulerRuntime, TestClock};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::TermRef;
use dreamvm_nif::{Decode, OwnedTerm};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_node_substrate::HostOp;
use dreamvm_node_substrate::HostOpSender;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::SelectedNativeExitSource;
use dreamvm_process::SpawnOpts;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::RootRustHostConfig;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
use dreamvm_term::{AtomIndex, Pid as DreamPid};
use erly_symbols::Atom;

/// The registered name of the facade's message sink.
const SINK_NAME: &str = "dreamvm_test_sink";

/// Default wait used by [`LiveVm::assert_received`].
const DEFAULT_RECEIVE_TIMEOUT: Duration = Duration::from_secs(1);

/// A native process that forwards every message it receives to a channel the
/// facade drains. The selected owner crosses the channel without a resident
/// process word.
struct MessageSink {
    tx: StdSender<SinkTerm>,
}

#[cfg(feature = "term-heap-kernel-migration")]
type SinkTerm = OwnedTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
type SinkTerm = OffHeapTerm;

impl RustProcess for MessageSink {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_message(&mut self, msg: Term) -> Vec<Term> {
        let _ = self.tx.send(OffHeapTerm::detach(&msg));
        Vec::new()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm> {
        let _ = self.tx.send(msg);
        Vec::new()
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_sink_message<T: Decode>(term: SinkTerm) -> Result<T, crate::TestVmError> {
    T::decode(TermRef::new(term.as_term())).map_err(crate::TestVmError::Decode)
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn decode_sink_message<T: Decode>(term: SinkTerm) -> Result<T, crate::TestVmError> {
    let mut session = OwnedDecodeSession::<T>::new(term);
    loop {
        match session.resume(64) {
            OwnedDecodeProgress::Pending {
                session: pending, ..
            } => session = pending,
            OwnedDecodeProgress::NeedCapacity {
                session: pending,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = pending
                    .reserve_cursor_capacity(required)
                    .map_err(|_failure| {
                        crate::TestVmError::OwnedDecode(dreamvm_nif::OwnedDecodeRejection::Storage)
                    })?;
            }
            OwnedDecodeProgress::NeedCapacity { .. } => {
                return Err(crate::TestVmError::OwnedDecode(
                    dreamvm_nif::OwnedDecodeRejection::Storage,
                ));
            }
            OwnedDecodeProgress::Ready { value, .. } => return Ok(value),
            OwnedDecodeProgress::Failed {
                rejection: dreamvm_nif::OwnedDecodeRejection::Typed(error),
                ..
            } => return Err(crate::TestVmError::Decode(error)),
            OwnedDecodeProgress::Failed { rejection, .. } => {
                return Err(crate::TestVmError::OwnedDecode(rejection));
            }
        }
    }
}

/// A persistent DREAM VM for process, protocol, and message tests.
///
/// Unlike [`Vm`](crate::Vm), one scheduler remains alive across operations, so
/// registered services and process state survive between calls. Use
/// [`Self::node`] for application-facing calls and sends, [`crate::stub_server`]
/// for a small typed dependency, and the sink methods for message assertions.
/// Dropping the value stops and joins the scheduler runtime.
pub struct LiveVm {
    vm: SchedulerRuntime,
    sink_rx: StdReceiver<SinkTerm>,
    sink_name: Atom,
    sink_pid: DreamPid,
    host_op_tx: HostOpSender,
    /// The clock handle, `Some` only when this VM was started
    /// virtual-clock capable. Captured before the scheduler moves onto its
    /// thread so [`Self::clock`] answers without touching the running scheduler.
    test_clock: Option<TestClock>,
}

impl Default for LiveVm {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveVm {
    /// Create a persistent VM with no loaded modules or OTP code path.
    ///
    /// This is sufficient for native services and [`Node`] operations.
    /// [`Default::default`] is equivalent.
    ///
    /// # Panics
    ///
    /// Panics if the empty VM unexpectedly has a module-activation failure, if
    /// the scheduler cannot admit the facade's required message-sink process,
    /// or if the scheduler runtime thread cannot be started. These conditions
    /// violate the construction invariants of an empty test VM.
    pub fn new() -> Self {
        Self::start(crate::Vm::new()).expect("an empty test VM has no portable activation input")
    }

    /// Create a persistent VM whose code path can resolve installed OTP modules.
    ///
    /// Discovery follows [`Vm::with_otp`](crate::Vm::with_otp):
    /// `DREAM_OTP_ROOT`, then `erl` on `PATH`.
    ///
    /// Inline eval autoloads its entry modules from the code path.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::NoOtpRoot`](crate::TestVmError::NoOtpRoot) when
    /// discovery fails or
    /// [`TestVmError::EmptyOtpRoot`](crate::TestVmError::EmptyOtpRoot) when the
    /// selected root contains no usable code directories.
    pub fn with_otp() -> Result<Self, crate::TestVmError> {
        Self::start(crate::Vm::with_otp()?)
    }

    /// Create a persistent VM whose OTP code path comes from an explicit
    /// installation root.
    ///
    /// This is the persistent counterpart to [`crate::Vm::with_otp_root`]. It
    /// avoids environment and `PATH` discovery, which is useful for hermetic
    /// tests and toolchain-managed builds.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::EmptyOtpRoot`](crate::TestVmError::EmptyOtpRoot)
    /// when `root` contains no usable OTP code directories.
    pub fn with_otp_root(root: impl AsRef<Path>) -> Result<Self, crate::TestVmError> {
        Self::start(crate::Vm::with_otp_root(root)?)
    }

    /// Create a persistent VM whose code path can resolve installed OTP and
    /// Elixir modules.
    ///
    /// # Errors
    ///
    /// Returns the discovery errors documented by [`crate::Vm::with_elixir`].
    pub fn with_elixir() -> Result<Self, crate::TestVmError> {
        Self::start(crate::Vm::with_elixir()?)
    }

    /// Create a persistent VM using explicit OTP and Elixir installation roots.
    ///
    /// This is the persistent counterpart to [`crate::Vm::with_elixir_roots`].
    /// It does not consult environment variables or `PATH`.
    ///
    /// # Errors
    ///
    /// Returns the explicit-root errors documented by
    /// [`crate::Vm::with_elixir_roots`].
    pub fn with_elixir_roots(
        otp_root: impl AsRef<Path>,
        elixir_root: impl AsRef<Path>,
    ) -> Result<Self, crate::TestVmError> {
        Self::start(crate::Vm::with_elixir_roots(otp_root, elixir_root)?)
    }

    /// Start a persistent runtime from a configured test [`Vm`](crate::Vm).
    ///
    /// Use this when a [`Vm`](crate::Vm) already has an explicit runtime root or
    /// loaded modules. Those modules remain available in the running VM:
    ///
    /// ```no_run
    /// use std::time::Duration;
    /// use dreamvm_test::{LiveVm, Vm};
    ///
    /// let mut configured = Vm::new();
    /// let beam = std::fs::read("tests/fixtures/counter.beam")?;
    /// configured.load_beam(&beam)?;
    /// let live = LiveVm::start(configured)?;
    /// let value: i64 = live.node().eval_blocking(
    ///     "counter",
    ///     "value",
    ///     &[] as &[i64],
    ///     Duration::from_secs(1),
    /// )?;
    /// assert_eq!(value, 0);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Vm`](crate::TestVmError::Vm) when the configured
    /// module batch cannot be activated atomically.
    pub fn start(vm: crate::Vm) -> Result<Self, crate::TestVmError> {
        Ok(Self::start_scheduler(
            vm.into_inner().build_persistent_scheduler()?,
        ))
    }

    /// Start a persistent runtime from a configured test [`Vm`](crate::Vm) with
    /// the virtual-clock test capability granted.
    ///
    /// [`Self::clock`] then returns a [`TestClock`] whose freeze/advance/unfreeze
    /// verbs drive this VM's virtual time, so a `receive ... after` deadline (or
    /// any `erlang:monotonic_time` / `os:system_time` read) advances only when
    /// the test says so. A 30-second timeout can be tested in microseconds,
    /// deterministically. The default [`Self::start`] and the plain constructors
    /// leave the capability off, so production-shaped VMs read the real clock.
    ///
    /// ```no_run
    /// use std::time::Duration;
    /// use dreamvm_test::{LiveVm, Vm};
    ///
    /// let live = LiveVm::start_with_virtual_clock(Vm::with_otp()?)?;
    /// let clock = live.clock().expect("virtual-clock capable");
    /// clock.freeze();
    /// clock.advance(Duration::from_secs(30));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Vm`](crate::TestVmError::Vm) when the configured
    /// module batch cannot be activated atomically.
    pub fn start_with_virtual_clock(vm: crate::Vm) -> Result<Self, crate::TestVmError> {
        // ADR 0036: the `clock` construction capability both admits the
        // `dreamvm_test` clock verbs into the BIF table and installs the virtual
        // clock. `start_scheduler` then captures the handle via `test_clock`.
        let mut inner = vm.into_inner();
        inner.enable_test_capability("clock");
        Ok(Self::start_scheduler(inner.build_persistent_scheduler()?))
    }

    fn start_scheduler(mut scheduler: dreamvm_sched::Scheduler) -> Self {
        // Install the sink BEFORE the scheduler moves onto its thread: mint its
        // pid, register its name, and wire it to be driven each slot.
        let (sink_tx, sink_rx) = std::sync::mpsc::channel();
        let sink_pid = scheduler
            .admit_root_rust_host(
                MessageSink { tx: sink_tx },
                RootRustHostConfig::new(SpawnOpts::default(), "test"),
            )
            .expect("live test VM process capacity");
        let sink_name = SINK_NAME.parse::<Atom>().expect("valid atom");
        let _ = scheduler.register_name(AtomIndex::pack(sink_name.clone(), 0, 0), sink_pid.clone());

        // The kill path reaches the live scheduler off-thread through its
        // host-operation channel.
        let host_op_tx = scheduler.host_op_sender();
        // Pillar-3: capture the clock control handle when this VM was built
        // virtual-clock capable (ADR 0036: the `clock` construction capability
        // installed it during seed build). `test_clock` is `Ok` iff capable.
        let test_clock = scheduler.test_clock().ok();

        let vm = SchedulerRuntime::spawn(scheduler).expect("test scheduler runtime starts");
        Self {
            vm,
            sink_rx,
            sink_name,
            sink_pid,
            host_op_tx,
            test_clock,
        }
    }

    /// The [`TestClock`] for this VM.
    ///
    /// Freeze, advance, or unfreeze this VM's virtual time to test timeouts
    /// deterministically. Available only when the VM was started with
    /// [`Self::start_with_virtual_clock`]; the plain constructors leave the
    /// capability off and this returns [`ClockCapabilityError`].
    ///
    /// # Errors
    ///
    /// Returns [`ClockCapabilityError`] when this VM lacks the virtual-clock
    /// capability.
    pub fn clock(&self) -> Result<TestClock, ClockCapabilityError> {
        self.test_clock.clone().ok_or(ClockCapabilityError)
    }

    /// The [`Node`] handle into the running VM.
    pub fn node(&self) -> &Node {
        self.vm.node()
    }

    /// Return the assertion sink's pid.
    pub fn sink_pid(&self) -> DreamPid {
        self.sink_pid.clone()
    }

    /// Return the registered destination used by the message assertions.
    pub fn sink(&self) -> Atom {
        self.sink_name.clone()
    }

    /// Consume work accepted by this test VM before the call and wait until
    /// finite runnable scheduler work and native mailbox delivery quiesce.
    ///
    /// `LiveVm` currently owns one scheduler. The same ingress marker also has
    /// an applied-quiescence contract when a runtime is wired as a scheduler
    /// set. Parked processes, future timers, and long-lived idle services do not
    /// hold the barrier open.
    ///
    /// # Panics
    ///
    /// Panics when the scheduler stops before acknowledging the barrier.
    pub fn drain(&self) {
        assert!(
            self.vm.quiesce(),
            "LiveVm::drain: scheduler stopped before acknowledging quiescence"
        );
    }

    /// Receive the next sink message and decode it as `T`.
    ///
    /// This is the fallible counterpart to [`Self::assert_received`]. Use it
    /// when a test needs to inspect timeout, shutdown, or conversion failures.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::ReceiveTimeout`](crate::TestVmError::ReceiveTimeout)
    /// when `timeout` elapses,
    /// [`TestVmError::SinkStopped`](crate::TestVmError::SinkStopped) when the
    /// sink has stopped, or [`TestVmError::Decode`](crate::TestVmError::Decode)
    /// when the message does not match `T`.
    pub fn receive<T: Decode>(&self, timeout: Duration) -> Result<T, crate::TestVmError> {
        let term = self
            .sink_rx
            .recv_timeout(timeout)
            .map_err(|error| match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => {
                    crate::TestVmError::ReceiveTimeout { timeout }
                }
                std::sync::mpsc::RecvTimeoutError::Disconnected => crate::TestVmError::SinkStopped,
            })?;
        decode_sink_message(term)
    }

    /// Receive the next sink message and decode it as `T`.
    ///
    /// # Panics
    ///
    /// Panics when no message arrives within one second, the sink has stopped,
    /// or the term cannot be decoded as `T`. Use [`Self::assert_received_within`]
    /// to choose another deadline or [`Self::receive`] to inspect the error.
    pub fn assert_received<T: Decode>(&self) -> T {
        self.assert_received_within(DEFAULT_RECEIVE_TIMEOUT)
    }

    /// Receive the next sink message before `timeout` and decode it as `T`.
    ///
    /// # Panics
    ///
    /// Panics with the structured [`TestVmError`](crate::TestVmError) message
    /// when the deadline elapses, the sink has stopped, or decoding fails.
    pub fn assert_received_within<T: Decode>(&self, timeout: Duration) -> T {
        self.receive(timeout)
            .unwrap_or_else(|error| panic!("LiveVm::assert_received: {error}"))
    }

    /// Decode and return the next pending sink message.
    ///
    /// Returns `Ok(None)` when no message is pending. A stopped sink is an
    /// error, so an empty mailbox cannot be confused with a stopped VM. Call
    /// [`Self::drain`] first when a delivery may still be in flight.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::SinkStopped`](crate::TestVmError::SinkStopped)
    /// when the sink has stopped or
    /// [`TestVmError::Decode`](crate::TestVmError::Decode) when a pending
    /// message does not match `T`.
    pub fn try_receive<T: Decode>(&self) -> Result<Option<T>, crate::TestVmError> {
        let term = match self.sink_rx.try_recv() {
            Ok(term) => term,
            Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(None),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                return Err(crate::TestVmError::SinkStopped);
            }
        };
        decode_sink_message(term).map(Some)
    }

    /// Assert that the sink has no pending message.
    ///
    /// Call [`Self::drain`] first when a delivery may still be in flight.
    ///
    /// # Panics
    ///
    /// Panics when a message is pending or the sink has stopped.
    pub fn assert_no_message(&self) {
        match self.sink_rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Ok(term) => panic!("assert_no_message: an unexpected message arrived: {term:?}"),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                panic!("assert_no_message: the sink is gone (VM shut down)")
            }
        }
    }

    /// Request normal termination of a local `pid`.
    ///
    /// The request is asynchronous. Call [`Self::drain`] before asserting on
    /// process cleanup.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::SchedulerStopped`](crate::TestVmError::SchedulerStopped)
    /// when the scheduler can no longer accept the request.
    pub fn kill(&self, pid: DreamPid) -> Result<(), crate::TestVmError> {
        request_termination(&self.host_op_tx, pid)
    }

    // -----------------------------------------------------------------------
    // Inline source against the persistent VM
    // -----------------------------------------------------------------------

    /// Evaluate an Erlang expression sequence inside the running VM.
    ///
    /// ```no_run
    /// # use std::time::Duration;
    /// # use dreamvm_test::LiveVm;
    /// # let vm = LiveVm::with_otp().unwrap();
    /// // ... a native Rust gen_server is registered as `adder` ...
    /// let sum = vm
    ///     .eval_erl(
    ///         "gen_server:call(adder, {add, 2, 40}).",
    ///         Duration::from_secs(1),
    ///     )
    ///     .unwrap();
    /// ```
    ///
    /// Requires an OTP code path ([`LiveVm::with_otp`] or
    /// [`LiveVm::with_otp_root`]).
    ///
    /// `timeout` covers parsing and every VM call needed to evaluate the
    /// expression.
    ///
    /// This is intended for short test expressions, not benchmarks. See
    /// [`Vm::eval_erl`](crate::Vm::eval_erl).
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlSyntax`](crate::TestVmError::ErlSyntax) /
    /// [`TestVmError::ErlEval`](crate::TestVmError::ErlEval), or
    /// [`TestVmError::Eval`](crate::TestVmError::Eval) if the expression raised.
    pub fn eval_erl(
        &self,
        src: &str,
        timeout: Duration,
    ) -> Result<dreamvm::VmRunValue, crate::TestVmError> {
        crate::source::eval_erl(&mut LiveCall::new(self, timeout), src, &[])
    }

    /// [`LiveVm::eval_erl`] with Rust-supplied variables pre-bound (hand the
    /// snippet a pid or a payload term you already hold).
    ///
    /// # Errors
    ///
    /// As [`LiveVm::eval_erl`].
    pub fn eval_erl_with(
        &self,
        src: &str,
        #[cfg(not(feature = "term-heap-kernel-migration"))] bindings: &[(&str, Term)],
        #[cfg(feature = "term-heap-kernel-migration")] bindings: &[(&str, OwnedTerm)],
        timeout: Duration,
    ) -> Result<dreamvm::VmRunValue, crate::TestVmError> {
        crate::source::eval_erl(&mut LiveCall::new(self, timeout), src, bindings)
    }

    /// Evaluate an Elixir expression inside the running VM.
    ///
    /// ```no_run
    /// # use std::time::Duration;
    /// # use dreamvm_test::LiveVm;
    /// # let vm = LiveVm::with_elixir().unwrap();
    /// let sum = vm
    ///     .eval_ex(
    ///         "GenServer.call(:adder, {:add, 2, 40})",
    ///         Duration::from_secs(1),
    ///     )
    ///     .unwrap();
    /// ```
    ///
    /// Requires [`LiveVm::with_elixir`]. Expressions only; see
    /// [`Vm::eval_ex`](crate::Vm::eval_ex) for the `defmodule` limitation.
    /// `timeout` covers parsing and every VM call needed to evaluate the
    /// expression.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlEval`](crate::TestVmError::ErlEval) /
    /// [`TestVmError::Eval`](crate::TestVmError::Eval).
    pub fn eval_ex(
        &self,
        src: &str,
        timeout: Duration,
    ) -> Result<dreamvm::VmRunValue, crate::TestVmError> {
        crate::source::eval_ex(&mut LiveCall::new(self, timeout), src, &[])
    }

    /// [`LiveVm::eval_ex`] with Rust-supplied variables pre-bound.
    ///
    /// # Errors
    ///
    /// As [`LiveVm::eval_ex`].
    pub fn eval_ex_with(
        &self,
        src: &str,
        #[cfg(not(feature = "term-heap-kernel-migration"))] bindings: &[(&str, Term)],
        #[cfg(feature = "term-heap-kernel-migration")] bindings: &[(&str, OwnedTerm)],
        timeout: Duration,
    ) -> Result<dreamvm::VmRunValue, crate::TestVmError> {
        crate::source::eval_ex(&mut LiveCall::new(self, timeout), src, bindings)
    }

    /// Compile an Erlang module and load it into the running VM.
    ///
    /// The compiler modules run inside DREAM. The resulting module is loaded
    /// with `erlang:load_module/2` and is immediately available to live
    /// processes and [`LiveVm::eval_erl`].
    /// `timeout` is shared by the complete compile-and-load operation.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlSyntax`](crate::TestVmError::ErlSyntax) /
    /// [`TestVmError::ErlCompile`](crate::TestVmError::ErlCompile), or
    /// [`TestVmError::Eval`](crate::TestVmError::Eval) if the load was rejected.
    pub fn load_erl(
        &self,
        src: &str,
        timeout: Duration,
    ) -> Result<crate::Compiled, crate::TestVmError> {
        let mut call = LiveCall::new(self, timeout);
        let compiled = crate::source::compile_erl(&mut call, src)?;
        crate::source::load_module(&mut call, &compiled)?;
        Ok(compiled)
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn request_termination(host_op_tx: &HostOpSender, pid: DreamPid) -> Result<(), crate::TestVmError> {
    host_op_tx
        .send(HostOp::TerminateLocal { pid, reason: None })
        .map_err(|_| crate::TestVmError::SchedulerStopped)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn request_termination(host_op_tx: &HostOpSender, pid: DreamPid) -> Result<(), crate::TestVmError> {
    host_op_tx
        .send_selected_native_exit_source(pid, SelectedNativeExitSource::normal())
        .map_err(|_| crate::TestVmError::SchedulerStopped)
}

/// `TermCall` over a live VM. Each apply runs in a transient process through
/// `Node::eval_terms_blocking`. Entry modules autoload from the code path.
struct LiveCall<'a> {
    vm: &'a LiveVm,
    started: std::time::Instant,
    timeout: Duration,
}

impl<'a> LiveCall<'a> {
    fn new(vm: &'a LiveVm, timeout: Duration) -> Self {
        Self {
            vm,
            started: std::time::Instant::now(),
            timeout,
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl crate::source::TermCall for LiveCall<'_> {
    fn call_terms(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<Term>,
    ) -> Result<Term, crate::TestVmError> {
        let args = args.iter().map(OwnedTerm::from_raw).collect();
        let remaining = self.timeout.saturating_sub(self.started.elapsed());
        self.vm
            .node()
            .eval_terms_blocking(module, function, args, remaining)
            .map(OwnedTerm::into_raw)
            .map_err(crate::TestVmError::Eval)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl crate::source::TermCall for LiveCall<'_> {
    fn call_terms(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<crate::source::SourceArg>,
    ) -> Result<OwnedTerm, crate::TestVmError> {
        let remaining = self.timeout.saturating_sub(self.started.elapsed());
        // Each argument has the same local encoder type, while its payload
        // retains the distinct syntax or exact owned role required by OTP.
        let args = args
            .into_iter()
            .map(|arg| {
                dreamvm_nif::SelectedEncodeSource::from_owned(crate::source::SourceEncode(arg))
            })
            .collect::<Vec<_>>();
        self.vm
            .node()
            .eval_selected_sources_blocking(module, function, args, remaining)
            .map_err(crate::TestVmError::Eval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    use dreamvm_host_runtime::SchedulerRuntimeService;
    use dreamvm_sched::Scheduler;

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    struct NoopRuntimeService;

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    impl SchedulerRuntimeService for NoopRuntimeService {
        fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

        fn begin_shutdown(
            &mut self,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }

        fn finish_shutdown(
            self: Box<Self>,
            _scheduler: &mut Scheduler,
            _runtime: &tokio::runtime::Handle,
        ) {
        }
    }

    struct SlowHost {
        started: Option<std::sync::mpsc::Sender<()>>,
    }

    impl RustProcess for SlowHost {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
            if let Some(started) = self.started.take() {
                let _ = started.send(());
            }
            std::thread::sleep(Duration::from_millis(200));
            Vec::new()
        }

        #[cfg(feature = "term-heap-kernel-migration")]
        fn handle_message_owned(&mut self, _msg: OwnedTerm) -> Vec<OwnedTerm> {
            if let Some(started) = self.started.take() {
                let _ = started.send(());
            }
            std::thread::sleep(Duration::from_millis(200));
            Vec::new()
        }
    }

    #[test]
    fn drain_waits_for_an_accepted_delivery_behind_saturated_host_work() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let slow_pid = scheduler
            .admit_root_rust_host(
                SlowHost {
                    started: Some(started_tx),
                },
                RootRustHostConfig::new(SpawnOpts::default(), "test_slow"),
            )
            .expect("test process capacity");

        let vm = LiveVm::start_scheduler(scheduler);
        let node = vm.node().clone();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime builds");

        rt.block_on(
            node.send(
                node.try_assume_pid_scope(slow_pid.to_erly())
                    .expect("spawned PID belongs to this VM"),
                "occupy scheduler".to_owned(),
            ),
        )
        .expect("slow-host send accepted");
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("slow host entered its saturated work");
        rt.block_on(node.send(vm.sink(), &42_i64))
            .expect("sink delivery accepted before the barrier");

        vm.drain();
        assert_eq!(
            vm.try_receive::<i64>().expect("sink remains connected"),
            Some(42),
            "drain must not return while an accepted sink delivery is blocked behind host work"
        );
    }

    #[test]
    fn drain_repeatedly_fences_an_immediate_idle_vm_send() {
        let scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let vm = LiveVm::start_scheduler(scheduler);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime builds");

        for value in 0_i64..256 {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            rt.block_on(vm.node().send(vm.sink(), &value))
                .expect("idle-VM sink send accepted before fence");
            #[cfg(feature = "term-heap-kernel-migration")]
            rt.block_on(vm.node().send(vm.sink(), value))
                .expect("idle-VM sink send accepted before fence");
            vm.drain();
            assert_eq!(
                vm.try_receive::<i64>().expect("sink remains connected"),
                Some(value),
                "fence returned before accepted send {value} was delivered"
            );
        }
    }

    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn drain_does_not_wait_for_a_future_timer_or_idle_process() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let idle_pid = scheduler.test_admit_resident(SpawnOpts::default());
        let vm = SchedulerRuntime::spawn_with_service(scheduler, move |scheduler, _runtime| {
            let dest = Term::pid(idle_pid.clone());
            scheduler
                .test_with_resident_mut_rescheduled(&idle_pid, |process| {
                    process.status = dreamvm_process::ProcessStatus::Waiting;
                })
                .expect("idle process alive on its scheduler owner");
            scheduler
                .test_with_resident_ops(|residents| {
                    residents.arm_native_timer(&dest, 10_000, &Term::int(1), false)
                })
                .expect("future timer arms on its scheduler owner");
            Ok::<_, std::convert::Infallible>(NoopRuntimeService)
        })
        .expect("test scheduler runtime starts");

        let started = std::time::Instant::now();
        assert!(vm.quiesce(), "the scheduler acknowledges quiescence");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "future timers and idle processes are outside quiescence"
        );
    }

    #[test]
    fn termination_reports_a_stopped_scheduler() {
        let vm = LiveVm::new();
        let host_op_tx = vm.host_op_tx.clone();
        let pid = vm.sink_pid();
        drop(vm);

        assert!(matches!(
            request_termination(&host_op_tx, pid),
            Err(crate::TestVmError::SchedulerStopped)
        ));
    }

    #[test]
    fn try_receive_reports_a_disconnected_sink() {
        let mut vm = LiveVm::new();
        let (sink_tx, sink_rx) = std::sync::mpsc::channel();
        drop(sink_tx);
        vm.sink_rx = sink_rx;

        assert!(matches!(
            vm.try_receive::<i64>(),
            Err(crate::TestVmError::SinkStopped)
        ));
    }
}
