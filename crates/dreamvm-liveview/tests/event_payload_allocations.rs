//! Allocation regression for borrowed client event payload decoding.

use std::alloc::System;
use std::sync::Mutex;

use dreamvm_liveview::LiveEvent;
use dreamvm_liveview::event::{LiveEvent as _, Payload};
use dreamvm_native::bif::Term;
use dreamvm_native::codec::{DecodeRef, TermRef};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;
static ALLOC_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, PartialEq, LiveEvent)]
enum NumericEvent {
    Set { value: i64 },
}

fn payload_term(extra_fields: usize) -> Term {
    let mut pairs = vec![(Term::binary(b"value".to_vec()), Term::int(41))];
    pairs.extend((0..extra_fields).map(|index| {
        (
            Term::binary(format!("unused_{index}").into_bytes()),
            Term::int(index as i64),
        )
    }));
    Term::map_from_pairs(pairs)
}

fn decode_allocations(term: &Term) -> (NumericEvent, usize) {
    let region = Region::new(GLOBAL);
    let payload = Payload::decode_ref(TermRef::new(term)).expect("payload map");
    let event = NumericEvent::decode_event("set", &payload).expect("event");
    let stats = region.change();
    (event, stats.allocations + stats.reallocations)
}

#[test]
fn event_fields_decode_directly_from_flat_and_hamt_payloads() {
    let _guard = ALLOC_LOCK.lock().unwrap();
    let flat = payload_term(0);
    let hamt = payload_term(64);

    let _ = decode_allocations(&flat);
    let _ = decode_allocations(&hamt);

    let (flat_event, flat_allocations) = decode_allocations(&flat);
    let (hamt_event, hamt_allocations) = decode_allocations(&hamt);
    assert_eq!(flat_event, NumericEvent::Set { value: 41 });
    assert_eq!(hamt_event, flat_event);
    assert_eq!(flat_allocations, 0);
    assert_eq!(hamt_allocations, 0);
}
