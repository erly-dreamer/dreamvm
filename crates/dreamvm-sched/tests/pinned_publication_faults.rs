//! Real-thread fault coverage for pinned delivery publication seams.
//!
//! Each row keeps the receiver on its admission scheduler and sends from one
//! sibling scheduler. The injected delay widens one ordinary stage, wake, or
//! ingest window without transferring resident ownership.

#![cfg(feature = "fault-inject")]

use std::sync::mpsc::{TryRecvError, channel};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_resources::fault_inject::{self, Point};
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{
    EntryPoint, RootRustHostConfig, RunResult, Scheduler, SchedulerSet, SpawnOpts,
};
use dreamvm_term::Pid as DreamPid;

static FAULT_SERIAL: Mutex<()> = Mutex::new(());

// The selected host-send lane requires an actual native attachment, not merely
// a live BEAM PID in the directory. This host remains on its admission Home.
struct PublicationSender;

impl RustProcess for PublicationSender {
    fn handle_message_owned(
        &mut self,
        _message: dreamvm_term::OwnedTerm,
    ) -> Vec<dreamvm_term::OwnedTerm> {
        Vec::new()
    }
}

struct FaultReset;

impl Drop for FaultReset {
    fn drop(&mut self) {
        fault_inject::disarm_all();
    }
}

fn receive_once_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module = atoms
        .intern(&format!("pinned_fault_recv_{suffix}"))
        .expect("intern module name");
    let function = atoms.intern("loop").expect("intern function name");
    let atom_image = dreamvm_ir::PortableModuleAtomImage::new(vec![
        module.atom().clone(),
        function.atom().clone(),
    ])
    .expect("portable parked receiver atoms");
    let module_locus = atom_image.locus_of(module.atom()).expect("module locus");
    let function_locus = atom_image
        .locus_of(function.atom())
        .expect("function locus");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut labels = LabelOffsets::new();
    for (index, instruction) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instruction {
            labels.insert(Label(*n), index);
        }
    }
    (
        DreamModule::with_defaults(
            atom_image,
            module_locus,
            vec![FunctionIr {
                name: function_locus,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            labels,
        ),
        function,
    )
}

fn spawn_parked_receiver(scheduler: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, function) = receive_once_module(scheduler.atom_table(), suffix);
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate parked receiver module");
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..32 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            break;
        }
    }
    pid
}

fn delayed_publication_still_wakes(point: Point, suffix: &str) {
    let _serial = FAULT_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fault_inject::disarm_all();
    let _reset = FaultReset;

    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    let mut receiver = schedulers.remove(0);
    let mut sender = schedulers.remove(0);
    // Resident admission and execution stay on each Store's original thread.
    let start = Arc::new(Barrier::new(3));
    let (receiver_ready_tx, receiver_ready_rx) = channel();
    let (sender_ready_tx, sender_ready_rx) = channel();
    let (publication_tx, publication_rx) = channel();
    let receiver_start = Arc::clone(&start);
    let receiver_suffix = suffix.to_owned();
    let receiver_thread = std::thread::Builder::new()
        .name(format!("pinned-fault-receiver-{suffix}"))
        .spawn(move || {
            let expected_pid = spawn_parked_receiver(&mut receiver, &receiver_suffix);
            receiver_ready_tx
                .send(expected_pid.clone())
                .expect("retain receiver admission lane");
            receiver_start.wait();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut publication_complete = false;
            loop {
                match receiver.run_one() {
                    RunResult::Exited(exited, _, value) if exited == expected_pid => {
                        assert_eq!(value.as_portable_small(), Some(37));
                        return;
                    }
                    _ => std::thread::yield_now(),
                }
                if !publication_complete {
                    publication_complete = match publication_rx.try_recv() {
                        Ok(()) => true,
                        Err(TryRecvError::Empty) => false,
                        Err(TryRecvError::Disconnected) => {
                            panic!("the sender exited before publishing the staged message")
                        }
                    };
                }
                assert!(
                    Instant::now() < deadline,
                    "the pinned receiver did not consume its staged message within the hard timeout (publication complete: {publication_complete})"
                );
            }
        })
        .expect("spawn receiver scheduler thread");

    let target = receiver_ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("receiver admission completes on its original worker");
    let sender_start = Arc::clone(&start);
    let sender_thread = std::thread::Builder::new()
        .name(format!("pinned-fault-sender-{suffix}"))
        .spawn(move || {
            let sender_pid = sender
                .admit_root_rust_host(
                    PublicationSender,
                    RootRustHostConfig::new(SpawnOpts::default(), "gen_server"),
                )
                .expect("admit the original native publication sender");
            sender_ready_tx
                .send(())
                .expect("retain sender admission lane");
            sender_start.wait();
            sender
                .host_op_sender()
                .send_selected_host_source(
                    sender_pid,
                    dreamvm_node_substrate::SendDest::LocalPid(target),
                    dreamvm_node_substrate::SelectedHostSendSource::from_typed(37_i64),
                )
                .unwrap_or_else(|_| panic!("the live sender retains its selected source"));
            // Drive the original sender's accepted preparation/publication
            // phases. Quiescence must include retained native continuations.
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if matches!(sender.run_one(), RunResult::Drained)
                    && !sender.has_runnable_work()
                    && !sender.has_pollable_traps()
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "the selected sender did not publish"
                );
                std::thread::yield_now();
            }
            publication_tx
                .send(())
                .expect("the receiver retains its publication completion lane");
        })
        .expect("spawn sender scheduler thread");

    sender_ready_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("sender admission completes on its original worker");
    // Arm only after both original residents have parked, before publication.
    fault_inject::arm(point, 8_192);
    start.wait();

    sender_thread
        .join()
        .expect("sender scheduler thread panicked");
    receiver_thread
        .join()
        .expect("receiver scheduler thread panicked");
}

#[test]
fn delayed_stage_before_wake_preserves_pinned_delivery() {
    delayed_publication_still_wakes(Point::AfterStageBeforeWake, "stage");
}

#[test]
fn delayed_status_flip_before_queue_publish_preserves_wake() {
    delayed_publication_still_wakes(Point::AfterStatusFlipBeforeWake, "status");
}

#[test]
fn delayed_wake_ingest_preserves_staged_message() {
    delayed_publication_still_wakes(Point::BeforeWakeIngest, "ingest");
}
