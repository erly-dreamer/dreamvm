//! Allocation regression for `ViewCtx` server-push message encoding.

use std::alloc::System;

use dreamvm_native::bif::{Term, encode_return};
use dreamvm_native::codec::OwnedTerm;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

const RUNS: usize = 32;

fn direct_message(message: &[i64]) -> Term {
    encode_return(message)
}

fn detached_message(message: &[i64]) -> Term {
    encode_return(OwnedTerm::encode(message))
}

fn allocations_for(mut encode: impl FnMut() -> Term) -> usize {
    let region = Region::new(GLOBAL);
    for _ in 0..RUNS {
        std::hint::black_box(encode());
    }
    let stats = region.change();
    stats.allocations + stats.reallocations
}

#[test]
fn server_push_message_encoding_avoids_intermediate_detached_owner() {
    let message = (0..64).collect::<Vec<_>>();

    assert_eq!(direct_message(&message), detached_message(&message));

    // Warm both term construction paths before measuring allocator events.
    let _ = direct_message(&message);
    let _ = detached_message(&message);

    let direct = allocations_for(|| direct_message(&message));
    let detached = allocations_for(|| detached_message(&message));

    assert!(
        direct < detached,
        "direct encoding allocated {direct} times, detached encoding allocated \
         {detached} times"
    );
}
