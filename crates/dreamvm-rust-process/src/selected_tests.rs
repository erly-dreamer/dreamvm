//! Selected owned-message host and admission evidence.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_process::{ProcessStatus, ProcessTable, SpawnOpts};
use dreamvm_term::{OwnedBinaryBytes, OwnedTerm};

use crate::{
    DriveRustProcess, ExitDisposition, RustHostFatalExit, RustProcess, spawn_rust_process,
};

struct OwnedEcho;

impl RustProcess for OwnedEcho {
    fn handle_message_owned(&mut self, message: OwnedTerm) -> Vec<OwnedTerm> {
        vec![message]
    }
}

struct ExitRecorder {
    exited: Arc<AtomicBool>,
}

impl RustProcess for ExitRecorder {
    fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
        Vec::new()
    }

    fn handle_exit_owned(&mut self, _reason: OwnedTerm) -> ExitDisposition {
        self.exited.store(true, Ordering::SeqCst);
        ExitDisposition::Immediate
    }
}

fn table() -> ProcessTable {
    ProcessTable::new(Arc::new(AtomTable::default()))
}

#[test]
fn selected_spawn_publishes_one_prepared_native_resident() {
    let mut table = table();
    let (pid, _host) = spawn_rust_process(OwnedEcho, SpawnOpts::default(), &mut table)
        .expect("selected native admission");
    let process = table.get(&pid).expect("published native resident");
    assert_eq!(process.status, ProcessStatus::Runnable);
    assert!(process.flags.message_queue_data_off_heap);
    assert_eq!(table.len(), 1);
}

#[test]
fn selected_spawn_rejection_preserves_capacity_and_later_recovers() {
    let mut table = table();
    table.set_max_processes(1);
    let (_pid, _host) = spawn_rust_process(OwnedEcho, SpawnOpts::default(), &mut table)
        .expect("first native resident");
    assert!(spawn_rust_process(OwnedEcho, SpawnOpts::default(), &mut table).is_err());
    assert_eq!(table.len(), 1);
}

#[test]
fn selected_exit_callback_consumes_owned_reason_before_resource_close() {
    let exited = Arc::new(AtomicBool::new(false));
    let mut table = table();
    let (_pid, mut host) = spawn_rust_process(
        ExitRecorder {
            exited: Arc::clone(&exited),
        },
        SpawnOpts::default(),
        &mut table,
    )
    .expect("selected native admission");
    let reason = table
        .term_domain_lease()
        .build_rust_panic_reason(OwnedBinaryBytes::from_vec(b"exit fixture".to_vec()))
        .expect("owned exit reason");

    assert_eq!(
        DriveRustProcess::exit_owned(&mut host, reason),
        ExitDisposition::Immediate
    );
    assert!(exited.load(Ordering::SeqCst));
    assert!(host.is_resource_closed());
}

#[test]
fn selected_callback_panic_becomes_bounded_rootless_fatal_state() {
    let mut table = table();
    let (_pid, mut host) = spawn_rust_process(OwnedEcho, SpawnOpts::default(), &mut table)
        .expect("selected native admission");
    let payload = "selected callback panic";
    let fatal = host.exit_on_panic_selected(&payload);

    let RustHostFatalExit::RustPanic(message) = fatal else {
        panic!("a callback panic retains its selected fatal class")
    };
    assert_eq!(message.as_str(), payload);
    assert!(host.is_resource_closed());
}
