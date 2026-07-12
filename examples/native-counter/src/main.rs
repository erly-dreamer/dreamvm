use dreamvm_native::prelude::*;

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Count)]
struct Increment {
    by: u64,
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
    type Call = Increment;
    type Cast = Increment;
    type Info = Increment;

    fn init(_args: EtfTerm) -> Result<Self, EtfTerm> {
        Ok(Self { value: 0 })
    }

    fn handle_call(&mut self, request: Self::Call) -> TypedCallReply<Count> {
        self.value += request.by;
        TypedCallReply::Reply(Count { value: self.value })
    }

    fn handle_cast(&mut self, request: Self::Cast) -> TypedAction {
        self.value += request.by;
        TypedAction::Continue
    }

    fn handle_info(&mut self, request: Self::Info) -> TypedAction {
        self.value += request.by;
        TypedAction::Continue
    }

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

fn run() -> Result<Count, Box<dyn std::error::Error>> {
    // The headless profile is enough for native processes; no OTP code path is
    // needed until the application calls a BEAM module.
    let dream = Dream::start(DreamConfig::headless())?;
    let node = dream.node();
    let name = Atom::from_utf8(b"counter").expect("counter is a valid atom");

    // The service receives a normal BEAM pid. That same value is accepted by
    // the typed call API without an adapter or internal VM identity type.
    let pid = node.spawn_typed_gen_server::<Counter>(name, EtfTerm::Nil)?;
    let count = node.call_blocking(pid, Increment { by: 42 })?;

    dream.stop();
    Ok(count)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let count = run()?;
    println!("count: {}", count.value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_counter_runs_through_the_public_sdk() {
        assert_eq!(run().expect("example runs"), Count { value: 42 });
    }
}
