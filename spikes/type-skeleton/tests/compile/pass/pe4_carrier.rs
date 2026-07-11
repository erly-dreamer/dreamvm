// E4 -- the CanSuspend pole now carries a real Yielder<'a> (a &mut-borrow-shaped
// coroutine handle) INSIDE Env, and the suspend verbs park through it. This case
// documents that the carrier does NOT re-entangle the borrow law: a message
// borrow is still held across a real parking verb (sleep parks via the carrier),
// because the owned Delivery borrows nothing from the fiber/Env.

use dreamvm_native::demo::Inbound;
use dreamvm_native::*;

fn process(_b: &[u8]) {}

fn body(fib: &mut Fiber<'_>) -> Result<(), ExitReason> {
    let d = fib.recv::<Inbound>(); // owned; borrows nothing
    let body: &[u8] = d.borrow()?; // ties to d
    fib.sleep(5); // parks THROUGH the Yielder carrier (&mut Env); d disjoint
    process(body); // still valid after resume
    Ok(())
}

fn main() {}
