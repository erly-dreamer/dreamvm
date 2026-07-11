// P6 -- the defer-discipline blessed shape (04 reentrancy law): call_nb to fire
// the outbound work non-blocking, STASH the From, return to the loop, reply when
// the answer arrives. Never block a callback holding an un-replied From.

use dreamvm_native::demo::{GetQuote, Inbound, Quote};
use dreamvm_native::*;

fn body(fib: &mut Fiber, peer: Pid) -> Result<(), ExitReason> {
    let mut stash: Vec<(ReplyTo, PendingReply<Quote>)> = Vec::new();

    // serve A: do NOT block on the outbound call while holding From
    match fib.recv::<Inbound>() {
        Delivery::Call { msg: _, from } => {
            let pending = fib.env().call_nb(peer, GetQuote { sku: 3 }); // scatter, non-blocking
            stash.push((from, pending)); // stash the From, return to loop
        }
        _ => {}
    }

    // later: the gathered reply arrives; answer the stashed caller
    if let Some((from, pending)) = stash.pop() {
        let refs = [pending.reply_ref];
        let _got = fib.recv_refs(&refs, Deadline::ms(500))?;
        from.reply(fib.env(), Quote { price: 42 })?;
    }
    Ok(())
}

fn main() {}
