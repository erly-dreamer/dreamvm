// P2 -- the .to_owned() escape for F2's slot-borrow case (03). The visible copy
// severs the borrow of Env, so the following suspend is legal.

use dreamvm_native::demo::Notify;
use dreamvm_native::*;

fn process_str(_s: &str) {}

fn body(env: &mut Env<'_, CanSuspend>, peer: Pid) -> Result<(), ExitReason> {
    let name: &str = env.arg_ref(0)?; // borrows &Env (slot backing)
    let name = name.to_owned(); // the visible copy -- severs the borrow
    env.call(peer, Notify { who: 7 })?; // ok now
    process_str(&name);
    Ok(())
}

fn main() {}
