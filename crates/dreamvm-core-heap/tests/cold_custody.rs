#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_panics_doc)]

//! Cold-handle custody: a shared-table slot lives while a heap, detached row, or Rust holder
//! names it, and retires exactly once when the last one lets go.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::cold_resources::{
    ColdRef, SharedColdResourceTable, alloc_cold_handle_in_heap, read_cold_handle_in_heap,
};
use dreamvm_core_heap::ets_full::DetachedRow;
use dreamvm_core_word::RawWord;

fn counted(table: &SharedColdResourceTable, runs: &Arc<AtomicUsize>) -> ColdRef {
    let runs = Arc::clone(runs);
    table.alloc_resource_with_dtor(7u64, move |_| {
        runs.fetch_add(1, Ordering::SeqCst);
    })
}

/// Writes `cold`'s handle into `owner`'s heap, which takes its own custody.
fn put_handle(owner: &mut RegionOwner, cold: &ColdRef) -> RawWord {
    let (word, overflow) = owner
        .with_heap_mut(|heap| alloc_cold_handle_in_heap(heap, cold))
        .unwrap();
    assert!(overflow.is_none());
    word
}

#[test]
fn the_last_custody_drop_queues_the_destructor_once() {
    let table = SharedColdResourceTable::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let cold = counted(&table, &runs);
    let clone = cold.clone();
    drop(cold);
    assert_eq!(table.live_count(), 1);
    drop(clone);
    assert_eq!(table.live_count(), 0);
    assert_eq!(table.pending_count(), 1);
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "destructors run when drained"
    );
    let stats = table.drain_finalizers();
    assert_eq!(stats.drained_resources, 1);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn an_explicit_retire_followed_by_the_last_custody_drop_retires_once() {
    let table = SharedColdResourceTable::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let cold = counted(&table, &runs);
    assert!(table.retire_handle(cold.id()));
    assert!(table.custody(cold.id()).is_none());
    // A new allocation may reuse the slot under the next generation.
    let other = table.alloc_resource(1u64);
    drop(cold);
    assert_eq!(table.live_count(), 1, "the reused slot is untouched");
    let _ = table.drain_finalizers();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    drop(other);
    assert_eq!(table.live_count(), 0);
}

#[test]
fn minor_gc_keeps_reachable_handles_and_sweeps_unreachable_ones() {
    let table = SharedColdResourceTable::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let mut owner = RegionOwner::with_capacity(64, 64);
    let kept = put_handle(&mut owner, &counted(&table, &runs));
    let _dropped = put_handle(&mut owner, &counted(&table, &runs));
    assert_eq!(owner.cold.len(), 2);
    assert_eq!(table.live_count(), 2, "the heap holds both");

    let mut roots = [kept];
    let stats = owner.collect_minor(&mut roots, None);
    assert_eq!(stats.swept_cold_handles, 1);
    assert_eq!(table.live_count(), 1);
    let _ = table.drain_finalizers();
    assert_eq!(runs.load(Ordering::SeqCst), 1);

    // The survivor is now mature: the next minor GC promotes it to the old generation, and
    // later minor collections keep it without scanning old objects.
    let stats = owner.collect_minor(&mut roots, None);
    assert_eq!(stats.promoted_old_words, 2);
    let stats = owner.collect_minor(&mut [], None);
    assert_eq!(stats.swept_cold_handles, 0);
    assert_eq!(table.live_count(), 1);

    // A full collection re-marks everything, so the unreferenced old handle goes.
    let stats = owner.collect_full(&mut [], None, false);
    assert_eq!(stats.swept_cold_handles, 1);
    assert_eq!(table.live_count(), 0);
    let _ = table.drain_finalizers();
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[test]
fn dropping_a_heap_releases_its_handles() {
    let table = SharedColdResourceTable::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let mut owner = RegionOwner::with_capacity(64, 64);
    let cold = counted(&table, &runs);
    let word = put_handle(&mut owner, &cold);
    let again = put_handle(&mut owner, &cold);
    assert_eq!(owner.cold.len(), 1, "one carrier per handle per heap");
    let id = owner
        .with_heap_mut(|heap| read_cold_handle_in_heap(heap, word))
        .unwrap()
        .0;
    assert_eq!(id, Some(cold.id()));
    assert_ne!(word, again);
    drop(cold);
    assert_eq!(table.live_count(), 1);
    drop(owner);
    assert_eq!(table.live_count(), 0);
    let _ = table.drain_finalizers();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn copies_between_heaps_and_detached_rows_carry_custody() {
    let table = SharedColdResourceTable::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let mut sender = RegionOwner::with_capacity(64, 64);
    let handle = put_handle(&mut sender, &counted(&table, &runs));
    let tuple = sender
        .try_alloc_tuple2(handle, RawWord::small(1))
        .expect("tuple");

    let mut receiver = RegionOwner::with_capacity(64, 64);
    let copied = receiver.copy_term_from(&mut sender, tuple);
    // Drop the sender while only the receiving heap holds custody, so the survival
    // count below names the receiver alone.
    drop(sender);
    assert_eq!(table.live_count(), 1, "the receiving heap keeps it");

    // The detached row then takes its own custody before the heap's is dropped.
    let row = DetachedRow::from_owner(&mut receiver, copied).expect("row");
    assert_eq!(row.cold_refs.len(), 1);
    let mut roots = [copied];
    receiver.collect_minor(&mut roots, None);
    drop(receiver);
    assert_eq!(table.live_count(), 1, "the row keeps it");

    let mut reader = RegionOwner::with_capacity(64, 64);
    let (read, _) = reader
        .with_heap_mut(|heap| row.copy_to_heap(heap, row.root))
        .unwrap();
    drop(row);
    assert_eq!(table.live_count(), 1, "the reading heap keeps it");
    let mut roots = [read];
    reader.collect_minor(&mut roots, None);
    assert_eq!(table.live_count(), 1);
    reader.collect_minor(&mut [], None);
    assert_eq!(table.live_count(), 0);
    let _ = table.drain_finalizers();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn a_rust_holder_keeps_the_handle_identity_alive() {
    let table = SharedColdResourceTable::new();
    let (cold, holder) = table.alloc_resource_arc(Arc::new(5u64), None);
    let id = cold.id();
    drop(cold);
    assert_eq!(table.live_count(), 1);
    let again = table.get_resource_arc::<u64>(id.slot_idx, id.generation);
    assert!(again.is_some_and(|r| r.cold_ref().is_some_and(|c| c.id() == id)));
    assert!(holder.cold_ref().is_some_and(|c| c.id() == id));
    drop(holder);
    assert_eq!(table.live_count(), 0);
    assert!(table.custody(id).is_none());
}
