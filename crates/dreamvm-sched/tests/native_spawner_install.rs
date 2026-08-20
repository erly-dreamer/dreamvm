//! Behavioral coverage for scheduler-owned native-spawner installation.

use std::sync::Arc;

use dreamvm_bif_traits::{NativeSpawnError, NativeSpawnFuture, NativeSpawnOrigin, NativeSpawner};
use dreamvm_process::{ProcessTable, ResidentOps};
use dreamvm_sched::Scheduler;
use dreamvm_term::OffHeapTerm;
use erly_symbols::Atom;

struct NamedSpawner(&'static str);

impl NativeSpawner for NamedSpawner {
    fn request_spawn(
        &self,
        _origin: NativeSpawnOrigin,
        _ty: &str,
        _init_args: OffHeapTerm,
        _name: Option<Atom>,
    ) -> Result<NativeSpawnFuture, NativeSpawnError> {
        Err(NativeSpawnError::NotSupported)
    }

    fn types(&self) -> Vec<String> {
        vec![self.0.to_owned()]
    }
}

#[cfg(feature = "beam")]
fn scheduler() -> Scheduler {
    Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
}

#[cfg(not(feature = "beam"))]
fn scheduler() -> Scheduler {
    Scheduler::new()
}

fn native_types(table: &mut ProcessTable) -> Vec<String> {
    ResidentOps::bind(table, None).native_types()
}

#[test]
fn scheduler_installs_and_replaces_the_single_native_spawner() {
    let mut scheduler = scheduler();
    assert!(!scheduler.has_native_spawner());
    assert!(native_types(scheduler.process_table_mut()).is_empty());

    scheduler.install_native_spawner(Arc::new(NamedSpawner("first")));
    assert!(scheduler.has_native_spawner());
    assert_eq!(
        native_types(scheduler.process_table_mut()),
        vec!["first".to_owned()]
    );

    scheduler.install_native_spawner(Arc::new(NamedSpawner("replacement")));
    assert!(scheduler.has_native_spawner());
    assert_eq!(
        native_types(scheduler.process_table_mut()),
        vec!["replacement".to_owned()]
    );
}
