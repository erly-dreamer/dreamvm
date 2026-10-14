//! Allocation-lifetime regression for completed typed facade calls.

#![cfg(feature = "beam")]

use std::alloc::System;
use std::time::Duration;

use dreamvm_native::prelude::*;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(u64)]
struct Ping {
    value: u64,
}

struct Echo;

impl TypedGenServer for Echo {
    type Calls = calls![Ping];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ping> for Echo {
    fn handle_call(
        &mut self,
        request: Ping,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(request.value)
    }
}

fn run_calls(process: &ProcessHandle, count: usize) -> (isize, isize) {
    let region = Region::new(GLOBAL);
    for value in 0..count {
        assert_eq!(
            process
                .call_blocking(
                    Ping {
                        value: value as u64
                    },
                    Duration::from_secs(2)
                )
                .expect("typed call completes"),
            value as u64
        );
    }
    let stats = region.change();
    (
        stats.allocations as isize - stats.deallocations as isize,
        stats.bytes_allocated as isize - stats.bytes_deallocated as isize,
    )
}

#[test]
fn completed_public_calls_do_not_retain_allocations_per_call() {
    let vm = Vm::start_blocking(VmConfig::new().thread_ceiling(1)).expect("start VM");
    let process = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(|| Echo))
        .expect("spawn echo service");

    run_calls(&process, 2_048);
    let first = run_calls(&process, 8_192);
    let second = run_calls(&process, 8_192);
    eprintln!(
        "first: retained allocations={}, retained bytes={}; second: retained allocations={}, retained bytes={}",
        first.0, first.1, second.0, second.1
    );

    // The former detached cons fallback once retained the detached call
    // envelope and its full transitive graph: 16 allocations / 848 bytes per
    // call. A small fixed allowance avoids coupling this boundary test to an
    // unrelated one-time runtime cache while still rejecting linear growth.
    assert!(
        second.0.unsigned_abs() < 128,
        "second warmed batch had a net allocation delta of {}",
        second.0
    );
    assert!(
        second.1.unsigned_abs() < 64 * 1024,
        "second warmed batch had a net byte delta of {}",
        second.1
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
