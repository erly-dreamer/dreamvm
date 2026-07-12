//! The persistent-VM test facade cluster (v0.8 C3): boot a live DREAM VM and
//! make assertions about what its processes RECEIVE, over a real running
//! scheduler.
//!
//! The stateless [`Vm`](crate::Vm) (a throwaway scheduler per `call`) cannot
//! answer "did this process receive that message?" -- there is no live mailbox
//! to read. [`LiveVm`] boots a persistent
//! [`SchedulerRuntime`](dreamvm_host_runtime::SchedulerRuntime) and installs a native
//! message-SINK process: every term delivered to the sink's mailbox is detached
//! off-heap and forwarded to a channel the facade drains. That turns an
//! off-thread mailbox read (which the sink pid's real mailbox would need) into a
//! plain channel receive.
//!
//! - [`LiveVm::sink`] is the name tests send to (`node.send(vm.sink(), &msg)`).
//! - [`LiveVm::assert_received`] / [`LiveVm::assert_no_message`] read the sink.
//! - [`LiveVm::drain`] waits for the scheduler to quiesce so a just-sent message
//!   has been delivered before an assertion.
//! - [`LiveVm::kill`] terminates a pid (owner-down sweep) via
//!   [`HostOp::TerminateLocal`].

use std::sync::mpsc::{Receiver as StdReceiver, Sender as StdSender};
use std::time::Duration;

use dreamvm_host_runtime::{Node, SchedulerRuntime};
use dreamvm_nif::{Decode, OwnedTerm, TermRef};
use dreamvm_node_substrate::HostOp;
use dreamvm_process::SpawnOpts;
use dreamvm_rust_process::{RustProcess, spawn_rust_process};
use dreamvm_term::{AtomIndex, OffHeapTerm, Term};
use erly_symbols::{Atom, Pid};

/// The registered name of the facade's message sink.
const SINK_NAME: &str = "dreamvm_test_sink";

/// How long [`LiveVm::assert_received`] waits for a message before failing.
const RECV_TIMEOUT: Duration = Duration::from_secs(1);

/// A native process that forwards every message it receives to a channel the
/// facade drains. The term is detached off-heap (heap-independent, `Send`)
/// before it crosses the channel to the asserting thread.
struct MessageSink {
    tx: StdSender<OffHeapTerm>,
}

impl RustProcess for MessageSink {
    fn handle_message(&mut self, msg: Term) -> Vec<Term> {
        let _ = self.tx.send(OffHeapTerm::detach(&msg));
        Vec::new()
    }
}

/// A live, persistent DREAM VM with the facade's assertion cluster.
///
/// Dropping it stops the VM (see [`SchedulerRuntime`]).
pub struct LiveVm {
    vm: SchedulerRuntime,
    sink_rx: StdReceiver<OffHeapTerm>,
    sink_name: Atom,
    sink_pid: Pid,
    host_op_tx: StdSender<HostOp>,
}

impl Default for LiveVm {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveVm {
    /// Boot a persistent VM with an EMPTY module set (no OTP, no `.beam`) --
    /// enough for a native-only surface (a Rust gen_server + `Node` calls). The
    /// convenient form of `LiveVm::start(dreamvm::Vm::new())`, so a consumer
    /// needs no `dreamvm` dependency of its own. [`Default::default`] is
    /// equivalent.
    pub fn new() -> Self {
        Self::start(dreamvm::Vm::new())
    }

    /// Boot a persistent VM with an OTP code path -- the stdlib profile the
    /// inline-source helpers need ([`LiveVm::eval_erl`], [`LiveVm::load_erl`]).
    ///
    /// Same OTP-root discovery as [`Vm::with_otp`](crate::Vm::with_otp)
    /// (`DREAM_OTP_ROOT`, else the `erl` on `PATH`), and the same self-skip
    /// contract: [`TestVmError::NoOtpRoot`](crate::TestVmError::NoOtpRoot) on a
    /// box with no toolchain.
    ///
    /// Unlike the stateless VM, nothing needs pre-loading here: the eval path
    /// autoloads its entry module from the code path.
    ///
    /// # Errors
    ///
    /// [`TestVmError::NoOtpRoot`](crate::TestVmError::NoOtpRoot) /
    /// [`TestVmError::EmptyOtpRoot`](crate::TestVmError::EmptyOtpRoot).
    pub fn with_otp() -> Result<Self, crate::TestVmError> {
        let vm = crate::Vm::with_otp()?;
        Ok(Self::start(vm.into_inner()))
    }

    /// [`LiveVm::with_otp`] plus Elixir on the code path, so [`LiveVm::eval_ex`]
    /// works (inline Elixir against the running VM -- e.g. `GenServer.call`ing a
    /// native Rust process).
    ///
    /// # Errors
    ///
    /// [`TestVmError::NoOtpRoot`](crate::TestVmError::NoOtpRoot) /
    /// [`TestVmError::NoElixirRoot`](crate::TestVmError::NoElixirRoot).
    pub fn with_elixir() -> Result<Self, crate::TestVmError> {
        let vm = crate::Vm::with_elixir()?;
        Ok(Self::start(vm.into_inner()))
    }

    /// Boot a persistent VM from a loaded [`dreamvm::Vm`], installing the message
    /// sink under a well-known registered name.
    pub fn start(vm: dreamvm::Vm) -> Self {
        let mut scheduler = vm.build_persistent_scheduler();

        // Install the sink BEFORE the scheduler moves onto its thread: mint its
        // pid, register its name, and wire it to be driven each slot.
        let (sink_tx, sink_rx) = std::sync::mpsc::channel();
        let (sink_pid, host) = spawn_rust_process(
            MessageSink { tx: sink_tx },
            SpawnOpts::default(),
            scheduler.process_table_mut(),
        );
        let sink_name = SINK_NAME.parse::<Atom>().expect("valid atom");
        let _ = scheduler
            .process_table_mut()
            .register_name(AtomIndex::pack(sink_name.clone(), 0, 0), sink_pid.clone());
        scheduler.install_rust_host(Box::new(host), "test");

        // The kill path reaches the live scheduler off-thread through its
        // first-party HostOp lane.
        let host_op_tx = scheduler.host_op_sender();

        let vm = SchedulerRuntime::spawn(scheduler);
        Self {
            vm,
            sink_rx,
            sink_name,
            sink_pid,
            host_op_tx,
        }
    }

    /// The [`Node`] handle into the running VM.
    pub fn node(&self) -> &Node {
        self.vm.node()
    }

    /// The message sink's pid (e.g. to [`Self::kill`] it in a facade test).
    pub fn sink_pid(&self) -> Pid {
        self.sink_pid.clone()
    }

    /// The registered name of the message sink -- the destination a test sends to
    /// so the facade can assert on the delivery (`node.send(vm.sink(), &msg)`).
    pub fn sink(&self) -> Atom {
        self.sink_name.clone()
    }

    /// Wait (bounded) for the scheduler to quiesce, so a just-sent message has
    /// been delivered to the sink before the next assertion. The scheduler drains
    /// pending ops + runs the sink within a slot; this bounded wait covers the
    /// hand-off latency without racing the assertion.
    pub fn drain(&self) {
        std::thread::sleep(Duration::from_millis(50));
    }

    /// Assert the sink received a message and decode it as `T`. Fails if none
    /// arrives within the timeout.
    pub fn assert_received<T: Decode>(&self) -> T {
        let term = self
            .sink_rx
            .recv_timeout(RECV_TIMEOUT)
            .expect("assert_received: no message arrived within the timeout");
        T::decode(TermRef::new(term.as_term()))
            .expect("assert_received: message did not decode into the requested type")
    }

    /// A non-panicking read: the next sink message decoded as `T`, or `None` if
    /// none is pending (empty) or the sink is gone (disconnected). Pair with
    /// [`Self::drain`] first so an in-flight delivery has landed.
    pub fn try_received<T: Decode>(&self) -> Option<T> {
        let term = self.sink_rx.try_recv().ok()?;
        Some(
            T::decode(TermRef::new(term.as_term()))
                .expect("try_received: message did not decode into the requested type"),
        )
    }

    /// Assert the sink has NO pending message. Pair with [`Self::drain`] first so
    /// any in-flight delivery has landed.
    pub fn assert_no_message(&self) {
        match self.sink_rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Ok(term) => panic!("assert_no_message: an unexpected message arrived: {term:?}"),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                panic!("assert_no_message: the sink is gone (VM shut down)")
            }
        }
    }

    /// Terminate `pid` (the owner-down sweep). Routes a [`HostOp::TerminateLocal`]
    /// onto the live scheduler; a `None` reason is a normal exit.
    pub fn kill(&self, pid: Pid) {
        let _ = self
            .host_op_tx
            .send(HostOp::TerminateLocal { pid, reason: None });
    }

    // -----------------------------------------------------------------------
    // Inline Erlang source against the LIVE VM (v0.8 QoL rungs 3/4)
    // -----------------------------------------------------------------------

    /// Evaluate an inline Erlang expression sequence against the RUNNING VM --
    /// the one that makes inline BEAM code worth having, because the snippet can
    /// see the VM's live processes:
    ///
    /// ```no_run
    /// # use dreamvm_test::LiveVm;
    /// # let vm = LiveVm::with_otp().unwrap();
    /// // ... a native Rust gen_server is registered as `adder` ...
    /// let sum = vm.eval_erl("gen_server:call(adder, {add, 2, 40}).").unwrap();
    /// ```
    ///
    /// Requires the OTP boot profile ([`LiveVm::with_otp`]).
    ///
    /// **Test-ergonomics only, never a perf path** -- see
    /// [`Vm::eval_erl`](crate::Vm::eval_erl) for the double-interp tax.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlSyntax`](crate::TestVmError::ErlSyntax) /
    /// [`TestVmError::ErlEval`](crate::TestVmError::ErlEval), or
    /// [`TestVmError::Eval`](crate::TestVmError::Eval) if the expression raised.
    pub fn eval_erl(&self, src: &str) -> Result<Term, crate::TestVmError> {
        crate::source::eval_erl(&mut LiveCall(self), src, &[])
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
        bindings: &[(&str, Term)],
    ) -> Result<Term, crate::TestVmError> {
        crate::source::eval_erl(&mut LiveCall(self), src, bindings)
    }

    /// Evaluate an inline **Elixir** expression against the RUNNING VM -- so the
    /// snippet can `GenServer.call` a native Rust process:
    ///
    /// ```no_run
    /// # use dreamvm_test::LiveVm;
    /// # let vm = LiveVm::with_elixir().unwrap();
    /// let sum = vm.eval_ex("GenServer.call(:adder, {:add, 2, 40})").unwrap();
    /// ```
    ///
    /// Requires [`LiveVm::with_elixir`]. Expressions only -- see
    /// [`Vm::eval_ex`](crate::Vm::eval_ex) for why `defmodule` needs a boot
    /// profile DREAM's test facade does not yet have.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlEval`](crate::TestVmError::ErlEval) /
    /// [`TestVmError::Eval`](crate::TestVmError::Eval).
    pub fn eval_ex(&self, src: &str) -> Result<Term, crate::TestVmError> {
        crate::source::eval_ex(&mut LiveCall(self), src, &[])
    }

    /// [`LiveVm::eval_ex`] with Rust-supplied variables pre-bound.
    ///
    /// # Errors
    ///
    /// As [`LiveVm::eval_ex`].
    pub fn eval_ex_with(
        &self,
        src: &str,
        bindings: &[(&str, Term)],
    ) -> Result<Term, crate::TestVmError> {
        crate::source::eval_ex(&mut LiveCall(self), src, bindings)
    }

    /// Compile inline Erlang module source with DREAM's hosted OTP compiler and
    /// load it into the RUNNING VM via `erlang:load_module/2` -- so a subsequent
    /// [`LiveVm::eval_erl`] (or any live process) can call it.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlSyntax`](crate::TestVmError::ErlSyntax) /
    /// [`TestVmError::ErlCompile`](crate::TestVmError::ErlCompile), or
    /// [`TestVmError::Eval`](crate::TestVmError::Eval) if the load was rejected.
    pub fn load_erl(&self, src: &str) -> Result<crate::Compiled, crate::TestVmError> {
        let mut call = LiveCall(self);
        let compiled = crate::source::compile_erl(&mut call, src)?;
        crate::source::load_module(&mut call, &compiled)?;
        Ok(compiled)
    }
}

/// [`TermCall`](crate::source::TermCall) over a live VM: every apply rides
/// `Node::eval_blocking_terms` with detached owners (a crash-isolated transient
/// process). Unlike the stateless VM, the entry module AUTOLOADS from the code
/// path, so there is no pre-load step.
struct LiveCall<'a>(&'a LiveVm);

impl crate::source::TermCall for LiveCall<'_> {
    fn call_terms(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<Term>,
    ) -> Result<Term, crate::TestVmError> {
        let args = args.iter().map(OwnedTerm::from_raw).collect();
        self.0
            .node()
            .eval_blocking_terms(module, function, args)
            .map(OwnedTerm::into_raw)
            .map_err(crate::TestVmError::Eval)
    }
}
