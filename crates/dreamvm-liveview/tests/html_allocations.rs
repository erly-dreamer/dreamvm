//! Allocation regression for escaped dynamic template slots.

use std::alloc::System;

use dreamvm_liveview::html::render_slot;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn render_allocations(value: &str) -> (String, usize, usize) {
    let region = Region::new(GLOBAL);
    let rendered = render_slot(value);
    let stats = region.change();
    (rendered, stats.allocations, stats.reallocations)
}

#[test]
fn escaped_text_slots_allocate_once_without_reallocation() {
    // Initialize formatting and allocator state outside the measured regions.
    drop(render_slot("warm"));

    let plain = "scheduler resident dynamic text".repeat(8);
    let (rendered, allocations, reallocations) = render_allocations(&plain);
    assert_eq!(rendered, plain);
    assert_eq!(allocations, 1);
    assert_eq!(reallocations, 0);

    let escaped = "<tag attr=\"value\">Tom & 'Ada'</tag>".repeat(8);
    let expected =
        "&lt;tag attr=&quot;value&quot;&gt;Tom &amp; &#39;Ada&#39;&lt;/tag&gt;".repeat(8);
    let (rendered, allocations, reallocations) = render_allocations(&escaped);
    assert_eq!(rendered, expected);
    assert_eq!(allocations, 1);
    assert_eq!(reallocations, 0);
}
