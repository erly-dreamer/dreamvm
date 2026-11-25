//! Host entry point for the typed Rust counter service inside DREAM.
//!
//! Starts DREAM with `Vm::start_blocking`, spawns the `Counter` service from
//! `src/counter.rs` via `ServiceSpec::typed`, makes typed calls and a cast
//! through the VM-scoped process handle, and verifies `ShutdownOutcome::Drained`
//! on `Vm::stop_blocking`.
//!
//! See `README.md` for the runnable story and
//! `docs/guides/coming-from-rust.md` for choosing between typed
//! services, async processes, fibers, and threads.

mod counter;

use std::time::Duration;

use counter::{Add, Count, Counter, CurrentCount, Get, Increment};
use dreamvm::prelude::*;

#[derive(Debug, PartialEq, Eq)]
struct RunReport {
    incremented: Count,
    current: CurrentCount,
    shutdown: ShutdownOutcome,
}

fn run() -> Result<RunReport, Box<dyn std::error::Error>> {
    // This build uses DREAM's `actors` profile. Enable the default `full`
    // profile when an application also needs BEAM modules.
    let vm = Vm::start_blocking(VmConfig::new())?;
    let node = vm.node();
    // The handle remembers which VM owns this process, so calls cannot
    // accidentally reach the same pid value in another VM. `pid()` exposes
    // the ordinary BEAM pid when a protocol needs it.
    let counter = node.spawn_service_blocking(ServiceSpec::typed(|| Counter { value: 0 }))?;
    let incremented = counter.call_blocking(Increment { by: 42 }, Duration::from_secs(2))?;
    counter.cast_blocking(Add { by: 8 })?;
    let current = counter.call_blocking(Get, Duration::from_secs(2))?;

    let shutdown = vm.stop_blocking();
    Ok(RunReport {
        incremented,
        current,
        shutdown,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let report = run()?;
    if report.shutdown != ShutdownOutcome::Drained {
        return Err(std::io::Error::other(format!(
            "DREAM stopped without a clean drain: {:?}",
            report.shutdown
        ))
        .into());
    }

    println!("count: {}", report.current.value);
    println!("shutdown: {:?}", report.shutdown);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_counter_runs_through_the_public_sdk() {
        assert_eq!(
            run().expect("example runs"),
            RunReport {
                incremented: Count { value: 42 },
                current: CurrentCount { value: 50 },
                shutdown: ShutdownOutcome::Drained,
            }
        );
    }
}
