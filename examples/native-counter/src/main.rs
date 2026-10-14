//! Typed Rust service inside a native-only DREAM VM.
//!
//! Shows a request/reply pair derived with `Request`, a typed gen server
//! (`TypedGenServer` with per-request `HandleCall<R>` impls), starting the VM
//! with `Vm::start_blocking`, spawning through `ServiceSpec::typed`, and making
//! a typed call plus a cast through the returned VM-scoped process handle.
//! Verifies graceful drain (`ShutdownOutcome::Drained`) on `Vm::stop_blocking`.
//!
//! See `README.md` for the runnable story and
//! `docs/guides/coming-from-rust.md` for choosing between typed
//! services, async processes, fibers, and threads.

use std::time::Duration;

use dreamvm_native::prelude::*;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Count)]
struct Increment {
    by: u64,
}

#[derive(Clone, Debug, Decode, Encode)]
#[term(tuple)]
struct Add {
    by: u64,
}

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(CurrentCount)]
struct Get;

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct CurrentCount {
    value: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct Count {
    value: u64,
}

struct Counter {
    value: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct RunReport {
    incremented: Count,
    current: CurrentCount,
    shutdown: ShutdownOutcome,
}

impl TypedGenServer for Counter {
    type Calls = calls![Increment, Get];
    type Cast = Add;
    type Info = NoMessage;

    fn handle_cast(&mut self, message: Add, _: &mut ServiceContext<'_>) -> TypedAction<Self> {
        self.value += message.by;
        TypedAction::Continue
    }
}

impl HandleCall<Increment> for Counter {
    fn handle_call(
        &mut self,
        request: Increment,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Count, Self> {
        self.value += request.by;
        TypedCallReply::Reply(Count { value: self.value })
    }
}

impl HandleCall<Get> for Counter {
    fn handle_call(
        &mut self,
        _request: Get,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CurrentCount, Self> {
        TypedCallReply::Reply(CurrentCount { value: self.value })
    }
}

fn run() -> Result<RunReport, Box<dyn std::error::Error>> {
    // This build contains only DREAM's native process runtime. Enable the
    // default `beam` feature when an application also needs BEAM modules.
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
