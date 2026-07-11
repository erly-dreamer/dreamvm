// P3 -- the two-handles pattern: fib.recv + fib.env().call + from.reply(fib.env(),
// ..) in one match arm. The From is owned data moved out of the Delivery; each
// fib.env() is a fresh disjoint reborrow.

use dreamvm_native::demo::{Inbound, Validate};
use dreamvm_native::*;

fn body(fib: &mut Fiber, peer: Pid) -> Result<(), ExitReason> {
    match fib.recv::<Inbound>() {
        Delivery::Call { msg: _, from } => {
            let ok = fib.env().call(peer, Validate { zone: 2 })?; // suspends
            from.reply(fib.env(), ok)?; // reply with the gathered value
        }
        _ => {}
    }
    Ok(())
}

fn main() {}
