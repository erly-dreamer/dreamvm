//! A real, pumped VM for the pg host-BIF test harnesses.
//!
//! # Why these tests need a scheduler
//!
//! The pg host drives `DreamSubstrateTx`, and every scope it serves is a real
//! process in a real resident Store: scope creation is a `SpawnChildRequest`
//! round-trip, member monitors and scope-name registrations are `HostOp`s, and
//! all of it needs something on the other end. With nothing draining those
//! these tests would *hang* on a reply rather than fail, and a hanging
//! preflight is far worse than a failing one. The pump is what keeps the
//! failure mode ordinary.
//!
//! It is also why members come from [`SchedulerPump::member`] rather than from
//! `mint_pid`: a monitor on a pid the Store has never heard of is answered with
//! an immediate `noproc` DOWN, so a fabricated member would be reaped the
//! instant it joined.
//!
//! # Why the pump owns the scheduler on its own thread
//!
//! `PgHostBifDispatch::dispatch` is called off any scheduler slot here, so its
//! native trap takes the `block_on` fallback and the *test* thread is the one
//! that waits. The test thread therefore cannot also be the thing calling
//! `run_one`. That is the mirror image of
//! `dreamvm-host-runtime/tests/global_name_server_roundtrip.rs`, where the
//! async side blocks and the test thread pumps: same two-thread topology, roles
//! swapped. A typed command channel lets the test thread request detached
//! wiring and member identities while the scheduler remains on that one owner
//! thread for its whole lifetime.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::thread::JoinHandle;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::PgSchedulerWiring;
use dreamvm_node_substrate::{HostOp, QuiescenceAck, QuiescenceWaitOutcome};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::{NodeIdentityReservation, Pid as DreamPid, VmIdentityDomain};
use erly_symbols::NodeName;

/// A real [`Scheduler`] with a resident Store, driven by a
/// background thread for as long as this value lives.
///
/// The scheduler is constructed, driven, and dropped by the pump thread. The
/// test thread can request only detached values, so the Store's fixed home is
/// also the only place that can mutate or observe its residents. Both the host
/// and the scheduler mint from the one identity domain, so every pid in the
/// test agrees on one authority.
pub struct SchedulerPump {
    commands: Sender<SchedulerCommand>,
    identity_domain: VmIdentityDomain,
    wiring: PgSchedulerWiring,
    thread: Option<JoinHandle<()>>,
}

enum SchedulerCommand {
    Member {
        id: u32,
        reply: SyncSender<DreamPid>,
    },
    Shutdown,
}

struct SchedulerReady {
    identity_domain: VmIdentityDomain,
    wiring: PgSchedulerWiring,
}

impl SchedulerPump {
    /// Build a scheduler bound to `node`, activate its distribution
    /// incarnation, and start pumping it.
    ///
    /// # Panics
    ///
    /// Panics when `node` is not a valid node name, when the fresh domain will
    /// not reserve or activate a distribution incarnation (it is brand new, so
    /// this means the identity machinery itself is broken), or when the pump
    /// thread cannot be spawned.
    pub fn start(node: &str) -> Self {
        let node = node.to_owned();
        let (commands, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("pg-test-scheduler-pump".to_owned())
            .spawn(move || {
                run_scheduler_owner(node, ready_tx, command_rx);
            })
            .expect("pg test scheduler pump thread spawns");

        let ready = match ready_rx.recv() {
            Ok(ready) => ready,
            Err(_) => match thread.join() {
                Ok(()) => panic!("pg test scheduler owner exited before startup"),
                Err(payload) => std::panic::resume_unwind(payload),
            },
        };

        Self {
            commands,
            identity_domain: ready.identity_domain,
            wiring: ready.wiring,
            thread: Some(thread),
        }
    }

    /// The identity authority the pumped scheduler mints from.
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// The scheduler lanes the pg host needs to give each scope a resident
    /// process in this same VM.
    ///
    /// # Panics
    ///
    /// Panics if the scheduler owner stopped before answering the request.
    pub fn wiring(&self) -> PgSchedulerWiring {
        self.wiring.clone()
    }

    /// The resident process this test calls `id`, spawning it on first use.
    ///
    /// Stable per `id`: a test that joins `member(1)` and later asserts on
    /// `member(1)` is naming one process, not two.
    ///
    /// # Panics
    ///
    /// Panics if the scheduler owner stopped before answering the request.
    pub fn member(&self, id: u32) -> DreamPid {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(SchedulerCommand::Member { id, reply })
            .expect("pg test scheduler owner accepts member request");
        response
            .recv()
            .expect("pg test scheduler owner answers member request")
    }
}

impl Drop for SchedulerPump {
    fn drop(&mut self) {
        let already_panicking = std::thread::panicking();
        let fence_outcome = if already_panicking {
            None
        } else {
            let ack = QuiescenceAck::new();
            let sent = self
                .wiring
                .host_op_tx
                .send(HostOp::QuiescenceFence { ack: ack.clone() });
            Some(sent.map(|()| ack.wait_timeout(Duration::from_secs(5))))
        };

        let _ = self.commands.send(SchedulerCommand::Shutdown);
        let joined = self.thread.take().map(JoinHandle::join);
        if already_panicking {
            return;
        }
        if let Some(Err(payload)) = joined {
            std::panic::resume_unwind(payload);
        }
        match fence_outcome {
            Some(Ok(QuiescenceWaitOutcome::Applied)) => {}
            Some(Ok(outcome)) => {
                panic!("pg test scheduler quiescence fence failed: {outcome:?}")
            }
            Some(Err(error)) => panic!("pg test scheduler quiescence fence failed: {error}"),
            None => unreachable!("normal teardown always records a quiescence outcome"),
        }
    }
}

fn run_scheduler_owner(
    node: String,
    ready: SyncSender<SchedulerReady>,
    commands: Receiver<SchedulerCommand>,
) {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let identity_domain = scheduler.vm_identity_domain().clone();
    let incarnation = identity_domain
        .begin_distribution_incarnation()
        .expect("reserve pg test incarnation");
    let mut reservation =
        NodeIdentityReservation::select(NodeName::parse(&node).expect("valid pg host node"), 4);
    identity_domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("activate pg test identity");
    ready
        .send(SchedulerReady {
            identity_domain,
            wiring: PgSchedulerWiring::from_scheduler(&scheduler),
        })
        .expect("pg test harness receives scheduler identity");

    let mut members = HashMap::new();
    'owner: loop {
        loop {
            match commands.try_recv() {
                Ok(command) => {
                    if serve_command(command, &mut scheduler, &mut members) {
                        break 'owner;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break 'owner,
            }
        }

        // `Drained` is not "nothing left to do" (see `RunResult`), it is
        // "nothing runnable right now": the reply a test waits for may still
        // be in flight on a tokio worker. Only the drained owner waits briefly;
        // runnable work returns directly to the next scheduling pass.
        if matches!(scheduler.run_one(), RunResult::Drained) {
            match commands.recv_timeout(Duration::from_millis(1)) {
                Ok(command) => {
                    if serve_command(command, &mut scheduler, &mut members) {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }
}

fn serve_command(
    command: SchedulerCommand,
    scheduler: &mut Scheduler,
    members: &mut HashMap<u32, DreamPid>,
) -> bool {
    match command {
        SchedulerCommand::Member { id, reply } => {
            let pid = members
                .entry(id)
                .or_insert_with(|| scheduler.test_admit_resident(SpawnOpts::default()))
                .clone();
            let _ = reply.send(pid);
            false
        }
        SchedulerCommand::Shutdown => true,
    }
}
