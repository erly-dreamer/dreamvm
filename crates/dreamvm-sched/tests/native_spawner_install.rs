//! Behavioral coverage for scheduler-owned native-spawner installation.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::sync::Arc;

use dreamvm_bif_traits::{NativeSpawnError, NativeSpawnFuture, NativeSpawnOrigin, NativeSpawner};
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

fn native_types(scheduler: &mut Scheduler) -> Vec<String> {
    scheduler.test_with_resident_ops(|residents| residents.native_types())
}

#[test]
fn scheduler_installs_and_replaces_the_single_native_spawner() {
    let mut scheduler = scheduler();
    assert!(!scheduler.has_native_spawner());
    assert!(native_types(&mut scheduler).is_empty());

    scheduler.install_native_spawner(Arc::new(NamedSpawner("first")));
    assert!(scheduler.has_native_spawner());
    assert_eq!(native_types(&mut scheduler), vec!["first".to_owned()]);

    scheduler.install_native_spawner(Arc::new(NamedSpawner("replacement")));
    assert!(scheduler.has_native_spawner());
    assert_eq!(native_types(&mut scheduler), vec!["replacement".to_owned()]);
}
