// P4 -- sync_mobile returning Ok(Outcome::Handoff(state)) (05). The mobile
// closure's distinct return type carries the handoff; a plain sync closure
// could not express this (see F4).

use dreamvm_native::demo::PlannerState;
use dreamvm_native::*;

// In an uncalled fn: trybuild RUNS pass binaries, and the skeleton bodies are
// todo!() -- so main must not execute one. We test that this type-checks.
fn build() {
    let _spec = ProcessSpec::sync_mobile(
        "planner",
        |_fib: &mut Fiber, state: PlannerState| -> Result<Outcome<PlannerState>, ExitReason> {
            Ok(Outcome::Handoff(state)) // yield state; runtime owns the move
        },
    );
}

fn main() {}
