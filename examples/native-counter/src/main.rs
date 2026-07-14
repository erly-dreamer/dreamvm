use std::time::Duration;

use dreamvm_native::prelude::*;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Count)]
struct Increment {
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
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<Increment> for Counter {
    fn handle_call(&mut self, request: Increment) -> TypedCallReply<Count> {
        self.value += request.by;
        TypedCallReply::Reply(Count { value: self.value })
    }
}

impl HandleCall<Get> for Counter {
    fn handle_call(&mut self, _request: Get) -> TypedCallReply<CurrentCount> {
        TypedCallReply::Reply(CurrentCount { value: self.value })
    }
}

fn run() -> Result<RunReport, Box<dyn std::error::Error>> {
    // This build contains only DREAM's native process runtime. Enable the
    // default `beam` feature when an application also needs BEAM modules.
    let dream = Dream::start_blocking(DreamConfig::new())?;
    let node = dream.node();
    let name = Atom::from_utf8(b"counter").expect("counter is a valid atom");

    // The handle keeps off-VM routing attached to this DREAM instance. Its
    // `pid()` remains the canonical pid encoded into process protocols.
    let counter = node.spawn_typed_gen_server_blocking(name, Counter { value: 0 })?;
    let incremented = counter.call_blocking(Increment { by: 42 }, Duration::from_secs(2))?;
    let current = counter.call_blocking(Get, Duration::from_secs(2))?;

    let shutdown = dream.stop_blocking();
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
                current: CurrentCount { value: 42 },
                shutdown: ShutdownOutcome::Drained,
            }
        );
    }
}
