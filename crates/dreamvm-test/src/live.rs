//! The persistent-VM test facade cluster (v0.8 C3): boot a live DREAM VM and
//! make assertions about what its processes RECEIVE, over a real running
//! scheduler.
//!
//! The stateless [`Vm`](crate::Vm) (a throwaway scheduler per `call`) cannot
//! answer "did this process receive that message?" -- there is no live mailbox
//! to read. [`LiveVm`] boots a persistent
//! [`HeadlessVm`](dreamvm_host_runtime::HeadlessVm) and installs a native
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

use dreamvm_host_runtime::{HeadlessVm, Node};
use dreamvm_nif::{Decode, TermRef};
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
/// Dropping it stops the VM (see [`HeadlessVm`]).
pub struct LiveVm {
    vm: HeadlessVm,
    sink_rx: StdReceiver<OffHeapTerm>,
    sink_name: Atom,
    sink_pid: Pid,
    host_op_tx: StdSender<HostOp>,
}

impl LiveVm {
    /// Boot a persistent VM with an EMPTY module set (no OTP, no `.beam`) --
    /// enough for a native-only surface (a Rust gen_server + `Node` calls). The
    /// convenience over `LiveVm::start(dreamvm::Vm::new())` so a consumer needs no
    /// `dreamvm` dependency of its own.
    pub fn headless() -> Self {
        Self::start(dreamvm::Vm::new())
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

        let vm = HeadlessVm::spawn(scheduler);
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
}
