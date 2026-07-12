use dreamvm_native::prelude::*;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Count)]
enum CounterRequest {
    #[term(tuple)]
    Increment {
        by: u64,
    },
    Get,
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
    type Call = CounterRequest;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_call(&mut self, request: Self::Call) -> TypedCallReply<Count> {
        match request {
            CounterRequest::Increment { by } => self.value += by,
            CounterRequest::Get => {}
        }
        TypedCallReply::Reply(Count { value: self.value })
    }

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

fn run() -> Result<(Count, Count), Box<dyn std::error::Error>> {
    // The headless profile is enough for native processes; no OTP code path is
    // needed until the application calls a BEAM module.
    let dream = Dream::start(DreamConfig::headless())?;
    let node = dream.node();
    let name = Atom::from_utf8(b"counter").expect("counter is a valid atom");

    // The service receives a normal BEAM pid. That same value is accepted by
    // the typed call API without an adapter or internal VM identity type.
    let pid = node.spawn_typed_gen_server(name, Counter { value: 0 })?;
    let incremented = node.call_blocking(pid.clone(), CounterRequest::Increment { by: 42 })?;
    let current = node.call_blocking(pid, CounterRequest::Get)?;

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
            (Count { value: 42 }, Count { value: 42 })
        );
    }
}
