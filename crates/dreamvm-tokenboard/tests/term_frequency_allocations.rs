//! Allocation regression for repetitive term-frequency input.

use std::alloc::System;
use std::sync::Mutex;

use dreamvm_resources::cancel::CancelToken;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, Stats, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;
static ALLOC_LOCK: Mutex<()> = Mutex::new(());

const CANCEL_CHECK_BYTES: usize = dreamvm_tokenboard::CANCEL_CHECK_BYTES;

#[path = "../src/tokenizer.rs"]
mod tokenizer;

fn frequency_allocations(doc: &[u8]) -> (usize, Stats) {
    let token = CancelToken::never();
    let region = Region::new(GLOBAL);
    let counts = tokenizer::term_frequencies(doc, &token).expect("not cancelled");
    let stats = region.change();
    (counts.len(), stats)
}

#[test]
fn duplicate_terms_do_not_add_owned_key_allocations() {
    let _guard = ALLOC_LOCK.lock().unwrap();

    drop(tokenizer::term_frequencies(
        b"warm allocator state",
        &CancelToken::never(),
    ));

    let short = b"Fox ".repeat(8);
    let repeated = b"Fox ".repeat(4_096);

    let (short_terms, short_stats) = frequency_allocations(&short);
    let (repeated_terms, repeated_stats) = frequency_allocations(&repeated);

    assert_eq!(short_terms, 1);
    assert_eq!(repeated_terms, 1);
    assert_eq!(short_stats.allocations, 3);
    assert_eq!(short_stats.reallocations, 0);
    assert_eq!(repeated_stats.allocations, short_stats.allocations);
    assert_eq!(repeated_stats.reallocations, short_stats.reallocations);
}
