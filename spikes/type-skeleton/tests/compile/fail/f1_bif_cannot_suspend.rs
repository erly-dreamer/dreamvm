// F1 -- a #[bif]-shaped fn holds &mut BifEnv (the NoSuspend pole) and tries to
// call a suspend verb. The typestate forbids it: NoSuspend does not implement
// IsSuspendable. Expect the #[diagnostic::on_unimplemented] hint to fire.

use dreamvm_native::demo::Validate;
use dreamvm_native::*;

// Shape of a #[bif] body: receives &mut BifEnv, returns Result<_, Exception>.
fn my_bif(env: &mut BifEnv, peer: Pid) -> Result<u32, Exception> {
    env.call(peer, Validate { zone: 1 }); // ERROR: a BIF cannot suspend
    Ok(0)
}

fn main() {}
