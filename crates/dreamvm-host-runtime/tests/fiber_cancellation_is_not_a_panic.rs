//! Cancelling a parked fiber is not a body panic.
//!
//! Dropping a suspended coroutine unwinds its stack from the parked verb. That
//! unwind passes through the fiber body wrapper, which must let it continue
//! instead of reporting `native fiber panicked` for a process that never
//! panicked.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;

use dreamvm_host_runtime::{ProcessSpec, SchedulerRuntime};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

static PANIC_REPORTS: AtomicUsize = AtomicUsize::new(0);

/// Counts ERROR events that claim a fiber panicked.
struct PanicReportCounter;

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl Subscriber for PanicReportCounter {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() == Level::ERROR
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut message = Message(String::new());
        event.record(&mut message);
        if message.0.contains("native fiber panicked") {
            PANIC_REPORTS.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

#[test]
fn a_fiber_parked_in_recv_is_cancelled_without_a_panic_report() {
    tracing::subscriber::set_global_default(PanicReportCounter).expect("sole subscriber");

    #[cfg(feature = "beam")]
    let sched = common::scheduler_on_node(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
        Some("dream@127.0.0.1"),
    );
    #[cfg(not(feature = "beam"))]
    let sched = dreamvm_sched::Scheduler::new();
    let vm = SchedulerRuntime::spawn(sched).expect("scheduler runtime starts");
    let node = vm.node().clone();

    let (parked_tx, parked_rx) = channel::<()>();
    node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        parked_tx.send(()).ok();
        loop {
            fiber.recv::<i64>();
        }
    }))
    .expect("spawn fiber");
    parked_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("fiber body started");
    std::thread::sleep(Duration::from_millis(100));

    // Tearing the VM down drops the suspended coroutine.
    drop(node);
    drop(vm);

    assert_eq!(PANIC_REPORTS.load(Ordering::SeqCst), 0);
}
