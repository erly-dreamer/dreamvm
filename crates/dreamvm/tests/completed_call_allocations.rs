//! Allocation-lifetime regression for completed typed facade calls.

#![cfg(feature = "beam-std")]

use std::alloc::System;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use dreamvm::prelude::*;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(u64)]
struct Ping {
    value: u64,
}

#[derive(Default)]
struct CallbackGate {
    paused: Mutex<bool>,
    changed: Condvar,
}

impl CallbackGate {
    fn enter(&self) {
        let mut paused = self.paused.lock().expect("callback gate lock");
        *paused = true;
        self.changed.notify_all();
        let (paused, _) = self
            .changed
            .wait_timeout_while(paused, Duration::from_secs(2), |paused| *paused)
            .expect("callback gate release");
        assert!(!*paused, "test releases the paused callback");
    }

    fn pause(&self, process: &ProcessHandle) {
        process.cast_blocking(true).expect("pause echo callback");
        let (paused, _) = self
            .changed
            .wait_timeout_while(
                self.paused.lock().expect("callback gate lock"),
                Duration::from_secs(2),
                |paused| !*paused,
            )
            .expect("callback gate entry");
        assert!(*paused, "echo callback enters the gate");
        drop(paused);

        // The callback has completed its previous receive cleanup and cannot
        // publish another host effect while gated. The scheduler answers this
        // query after draining those preceding effects on the same home.
        assert!(
            process
                .summary_blocking()
                .expect("drain echo effects")
                .is_some()
        );
    }

    fn release(&self) {
        *self.paused.lock().expect("callback gate lock") = false;
        self.changed.notify_all();
    }
}

struct Echo {
    gate: Arc<CallbackGate>,
}

impl TypedGenServer for Echo {
    type Calls = calls![Ping];
    type Cast = bool;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        _pause: bool,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        self.gate.enter();
        TypedAction::Continue
    }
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

fn run_calls(process: &ProcessHandle, count: usize) {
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
}

fn measure_calls(process: &ProcessHandle, gate: &CallbackGate, count: usize) -> (isize, isize) {
    // Both snapshots retain the same paused callback and its cast source.
    // Replies alone do not finish the native body's next receive prompt.
    let region = Region::new(GLOBAL);
    gate.release();
    run_calls(process, count);
    gate.pause(process);
    let stats = region.change();
    (
        stats.allocations as isize - stats.deallocations as isize,
        stats.bytes_allocated as isize - stats.bytes_deallocated as isize,
    )
}

#[test]
fn completed_public_calls_do_not_retain_allocations_per_call() {
    // Pin to one scheduler so its lazy `65,536`-slot `FlightRing` (`256` x `8 KiB`
    // chunks) warms completely in `first` rather than trickling across 32 shards.
    let vm = Vm::start_blocking(VmConfig::new().schedulers(1).thread_ceiling(1)).expect("start VM");
    let gate = Arc::new(CallbackGate::default());
    let service_gate = Arc::clone(&gate);
    let process = vm
        .node()
        .spawn_service_blocking(ServiceSpec::typed(move || Echo {
            gate: Arc::clone(&service_gate),
        }))
        .expect("spawn echo service");

    run_calls(&process, 2_048);
    gate.pause(&process);
    let first = measure_calls(&process, &gate, 16_384);
    let second = measure_calls(&process, &gate, 8_192);
    gate.release();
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
