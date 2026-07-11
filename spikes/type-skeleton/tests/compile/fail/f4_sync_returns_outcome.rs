// F4 -- a plain ProcessSpec::sync closure returns Outcome<S>. The immobile fiber
// spawn requires -> Result<(), ExitReason>; mobility needs sync_mobile (P4). The
// mismatched return type must be rejected.

use dreamvm_native::demo::PlannerState;
use dreamvm_native::*;

fn main() {
    let _spec = ProcessSpec::sync(
        "planner",
        |_fib: &mut Fiber| -> Result<Outcome<PlannerState>, ExitReason> {
            Ok(Outcome::Done) // ERROR: sync wants Result<(), ExitReason>
        },
    );
}
