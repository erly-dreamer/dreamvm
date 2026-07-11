// E1 -- Deref/DerefMut<Target = Env<CanSuspend>> on Fiber. Test that the Env
// surface is reached with NO shim methods, and the reply forms compile.

use dreamvm_native::demo::{GetQuote, Inbound, Quote, Validate};
use dreamvm_native::*;

fn process(_b: &[u8]) {}

fn body(fib: &mut Fiber<'_>, peer: Pid) -> Result<(), ExitReason> {
    // (a) fib.call(..) via auto-deref, no shim
    let _ok: bool = fib.call(peer, Validate { zone: 1 })?;
    let _p: PendingReply<Quote> = fib.call_nb(peer, GetQuote { sku: 2 });
    fib.sleep(5); // suspend verb via deref
    let _pid = fib.self_pid(); // common Env verb via deref

    // P1 soundness under deref: message-backed borrow held across a deref-call
    let d = fib.recv::<Inbound>();
    let bytes: &[u8] = d.borrow()?;
    fib.call(peer, Validate { zone: 3 })?; // suspends via deref; owned d disjoint
    process(bytes); // still valid after resume

    // (b) reply forms
    match fib.recv::<Inbound>() {
        Delivery::Call { msg: _, from } => {
            from.reply(&mut *fib, true)?; // explicit reborrow-deref
        }
        _ => {}
    }
    match fib.recv::<Inbound>() {
        Delivery::Call { msg: _, from } => {
            from.reply(fib, true)?; // deref COERCION on the &mut Fiber arg
        }
        _ => {}
    }
    Ok(())
}

fn main() {}
