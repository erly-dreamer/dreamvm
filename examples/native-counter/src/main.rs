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

fn run() -> Result<(Count, CurrentCount), Box<dyn std::error::Error>> {
    // Native processes need no OTP code path. Add one only when the application
    // calls BEAM modules.
    let dream = Dream::start(DreamConfig::new())?;
    let node = dream.node();
    let name = Atom::from_utf8(b"counter").expect("counter is a valid atom");

    // The handle keeps off-VM routing attached to this DREAM instance. Its
    // `pid()` remains the ordinary canonical BEAM pid used on the wire.
    let counter = node.spawn_typed_gen_server(name, Counter { value: 0 })?;
    let incremented = counter.call_blocking(Increment { by: 42 })?;
    let current = counter.call_blocking(Get)?;

    dream.stop();
    Ok((incremented, current))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (_, current) = run()?;
    println!("count: {}", current.value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_counter_runs_through_the_public_sdk() {
        assert_eq!(
            run().expect("example runs"),
            (Count { value: 42 }, CurrentCount { value: 42 })
        );
    }
}
