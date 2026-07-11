// P1 -- the borrow-law blessed case (winning shape: flat Delivery + whole-enum
// borrow). A message-backed borrow held across a suspend is SOUND: the borrow
// ties to the owned Delivery, disjoint from the &mut Fiber behind env().

use dreamvm_native::demo::{Inbound, Validate};
use dreamvm_native::*;

fn process(_body: &[u8]) {}

fn body(fib: &mut Fiber<'_>, peer: Pid) -> Result<(), ExitReason> {
    let d = fib.recv::<Inbound>(); // Delivery owns its backing
    let body: &[u8] = d.borrow()?; // borrows &Delivery, not fib/env
    fib.env().call(peer, Validate { zone: 1 })?; // ok -- AND sound (suspends)
    process(body); // still valid after resume
    Ok(())
}

fn main() {}
