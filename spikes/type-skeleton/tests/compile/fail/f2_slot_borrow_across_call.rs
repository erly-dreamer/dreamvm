// F2 -- the borrow law's forbidden case (03). A slot-backed borrow (&str tied to
// &Env) held across env.call: the suspend needs &mut Env, the borrow checker
// refuses. The escape is .to_owned() (see P2).

use dreamvm_native::demo::Notify;
use dreamvm_native::*;

fn process_str(_s: &str) {}

fn body(env: &mut Env<'_, CanSuspend>, peer: Pid) -> Result<(), ExitReason> {
    let name: &str = env.arg_ref(0)?; // borrows &Env (slot backing)
    env.call(peer, Notify { who: 1 })?; // ERROR: name still borrows env
    process_str(name); // force name to outlive the call
    Ok(())
}

fn main() {}
