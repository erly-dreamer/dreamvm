#![forbid(unsafe_code)]

//! Layout-hash survival vs stale-generation quarantine on `ColdResourceTable` and `CoreResource<T>`.

use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_resources::{NifResource, Resource, ResourceError, register_dev_resource_layout};

struct LayoutTrackedState {
    total: Mutex<i64>,
}

static LIVE_TRACKED: AtomicUsize = AtomicUsize::new(0);

impl NifResource for LayoutTrackedState {
    const RESOURCE_NAME: &'static str = "layout_tracked_state";
    const LAYOUT_HASH: u64 = 0xA1B2_C3D4_E5F6_0718;

    fn live_count() -> &'static AtomicUsize {
        &LIVE_TRACKED
    }
}

#[test]
fn unchanged_layout_hash_survives_across_dylib_generations_while_changed_hash_quarantines() {
    let rust_ty = std::any::type_name::<LayoutTrackedState>();
    register_dev_resource_layout(
        rust_ty,
        LayoutTrackedState::RESOURCE_NAME,
        LayoutTrackedState::LAYOUT_HASH,
        1,
        None,
    );

    let mut table = ColdResourceTable::new();
    let res_g1 = Resource::new(LayoutTrackedState {
        total: Mutex::new(10),
    });
    let handle_id = res_g1.alloc_in_cold_table(&mut table);
    let initial_slot_gen = handle_id.generation;
    assert_ne!(initial_slot_gen, 0);

    // Advance to dylib_gen = 2 with the EXACT SAME layout_hash: handle must survive!
    register_dev_resource_layout(
        rust_ty,
        LayoutTrackedState::RESOURCE_NAME,
        LayoutTrackedState::LAYOUT_HASH,
        2,
        None,
    );

    let recovered_g2 = Resource::<LayoutTrackedState>::from_cold_table(&table, handle_id)
        .expect("unchanged layout_hash survives dylib_gen 1 -> 2");
    recovered_g2
        .with_value(|st| {
            let mut g = st.total.lock().unwrap();
            *g += 32;
        })
        .expect("mutate surviving resource");

    let observed = res_g1
        .with_value(|st| *st.total.lock().unwrap())
        .expect("read original handle");
    assert_eq!(observed, 42);

    // Advance to dylib_gen = 3 with a CHANGED layout_hash: downcast MUST be refused before Any::downcast!
    register_dev_resource_layout(
        rust_ty,
        LayoutTrackedState::RESOURCE_NAME,
        LayoutTrackedState::LAYOUT_HASH ^ 0xFFFF,
        3,
        None,
    );

    let stale_err = Resource::<LayoutTrackedState>::from_cold_table(&table, handle_id)
        .expect_err("changed layout_hash must refuse downcast");
    assert_eq!(
        stale_err,
        ResourceError::StaleDevResource {
            type_name: "layout_tracked_state",
            old_gen: 1,
            new_gen: 3,
        }
    );

    // The retained handle ID still carries its original slot generation:
    // three dylib generations passed without the slot being retired and
    // re-issued, so the ID was never aliased.
    assert_eq!(handle_id.generation, initial_slot_gen);
    let _ = table.retire(handle_id.slot_idx, handle_id.generation);
    drop(recovered_g2);
    drop(res_g1);
}
