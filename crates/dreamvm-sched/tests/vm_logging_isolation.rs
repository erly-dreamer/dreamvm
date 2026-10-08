//! Cross-VM isolation for the logger backend and crashdump log snapshot.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_logging::{Backend, CrashDump, Level, LogEvent, LogHandler, Threshold};
use dreamvm_sched::Scheduler;

struct CountingHandler {
    id: &'static str,
    count: Arc<AtomicUsize>,
}

impl LogHandler for CountingHandler {
    fn id(&self) -> &str {
        self.id
    }

    fn handle(&self, _event: &LogEvent) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }
}

fn scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock")
}

fn emit_current(level: Level, marker: &str) {
    if dreamvm_logging::backend::allow(level, None) {
        dreamvm_logging::backend::emit(LogEvent::new(level, marker, Vec::new()));
    }
}

fn dump_for(backend: &Backend, slogan: &str) -> CrashDump {
    let mut dump = CrashDump::new(slogan, "now", "dream-test");
    dump.capture_recent_log_from(backend);
    dump
}

#[test]
fn two_vms_isolate_thresholds_handlers_rings_and_recreation() {
    let a = scheduler();
    let b = scheduler();
    let backend_a = a.logging_backend();
    let backend_b = b.logging_backend();

    backend_a.configure(8, Threshold::Level(Level::Error));
    backend_b.configure(8, Threshold::Level(Level::Debug));
    backend_a.set_module_level("special", Threshold::Level(Level::Debug));
    backend_a.register_handler_config("beam-a", Threshold::Level(Level::Warning));
    backend_b.register_handler_config("beam-b", Threshold::All);
    assert!(backend_a.allow(Level::Debug, Some("special")));
    assert!(!backend_a.allow(Level::Info, None));
    assert!(backend_b.allow(Level::Info, None));
    assert_eq!(
        backend_a.handler_config("beam-a"),
        Some(Threshold::Level(Level::Warning))
    );
    assert_eq!(backend_a.handler_config("beam-b"), None);
    assert_eq!(backend_b.handler_config("beam-b"), Some(Threshold::All));

    let count_a = Arc::new(AtomicUsize::new(0));
    let count_b = Arc::new(AtomicUsize::new(0));
    backend_a.add_handler(Box::new(CountingHandler {
        id: "handler-a",
        count: Arc::clone(&count_a),
    }));
    backend_b.add_handler(Box::new(CountingHandler {
        id: "handler-b",
        count: Arc::clone(&count_b),
    }));

    dreamvm_bif_erlang::set_current_vm(a.vm_registries());
    emit_current(Level::Info, "a-filtered");
    emit_current(Level::Error, "marker-a");
    dreamvm_bif_erlang::set_current_vm(b.vm_registries());
    emit_current(Level::Info, "marker-b");
    dreamvm_bif_erlang::clear_current_vm();

    assert_eq!(count_a.load(Ordering::SeqCst), 1);
    assert_eq!(count_b.load(Ordering::SeqCst), 1);
    assert_eq!(
        backend_a
            .recent_events()
            .iter()
            .map(|event| event.message.as_str())
            .collect::<Vec<_>>(),
        ["marker-a"]
    );
    assert_eq!(
        backend_b
            .recent_events()
            .iter()
            .map(|event| event.message.as_str())
            .collect::<Vec<_>>(),
        ["marker-b"]
    );

    let dump_a = dump_for(&backend_a, "a");
    let dump_b = dump_for(&backend_b, "b");
    assert_eq!(dump_a.recent_log.len(), 1);
    assert_eq!(dump_a.recent_log[0].message, "marker-a");
    assert_eq!(dump_b.recent_log.len(), 1);
    assert_eq!(dump_b.recent_log[0].message, "marker-b");

    drop(a);
    drop(backend_a);
    let recreated = scheduler();
    let backend_c = recreated.logging_backend();
    assert_eq!(backend_c.primary_level(), Threshold::default());
    assert!(backend_c.recent_events().is_empty());
    assert_eq!(backend_c.handler_count(), 0);
    assert_eq!(backend_c.handler_config("beam-a"), None);
}
