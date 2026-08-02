//! Allocation meter for the boxed match-context unique projection.

use std::alloc::System;
use std::sync::Arc;

use dreamvm_term::{BinaryMatchContext, FieldFlags, Term};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, Stats, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[derive(Debug)]
struct ProjectionMeasurement {
    before_payload: usize,
    projected_payload: usize,
    after_payload: usize,
    extracted: Term,
    bit_pos: usize,
    stats: Stats,
}

fn payload_address(term: &Term) -> usize {
    let context = term
        .as_match_context()
        .expect("term remains a match context");
    std::ptr::from_ref(context).addr()
}

fn measure_unique_projection() -> ProjectionMeasurement {
    let context = BinaryMatchContext::from_bytes(Arc::from([0x01, 0x02, 0x03, 0x04]));
    let mut term = Term::match_context(context);
    let before_payload = payload_address(&term);

    let region = Region::new(GLOBAL);
    let (projected_payload, extracted) = {
        let context = term
            .match_context_mut_unique()
            .expect("fresh match context has one outer owner");
        let projected_payload = std::ptr::from_ref(&*context).addr();
        let extracted = context
            .get_integer(32, FieldFlags::default())
            .expect("source contains one complete field");
        (projected_payload, extracted)
    };
    let stats = region.change();

    ProjectionMeasurement {
        before_payload,
        projected_payload,
        after_payload: payload_address(&term),
        extracted,
        bit_pos: term
            .as_match_context()
            .expect("term remains a match context")
            .bit_pos(),
        stats,
    }
}

fn assert_projection_semantics(measurement: &ProjectionMeasurement) {
    assert_eq!(measurement.extracted, Term::int(0x0102_0304));
    assert_eq!(measurement.bit_pos, 32);
    assert_eq!(measurement.projected_payload, measurement.after_payload);
    assert_eq!(measurement.stats.reallocations, 0);
}

#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
#[test]
fn arena_unique_projection_reboxes_the_outer_match_context() {
    let measurement = measure_unique_projection();

    assert_projection_semantics(&measurement);
    assert_ne!(measurement.before_payload, measurement.after_payload);
    assert_eq!(measurement.stats.allocations, 1);
    assert_eq!(measurement.stats.deallocations, 1);
}

#[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
#[test]
fn independently_owned_unique_projection_keeps_the_outer_match_context() {
    let measurement = measure_unique_projection();

    assert_projection_semantics(&measurement);
    assert_eq!(measurement.before_payload, measurement.after_payload);
    assert_eq!(measurement.stats.allocations, 0);
    assert_eq!(measurement.stats.deallocations, 0);
}
