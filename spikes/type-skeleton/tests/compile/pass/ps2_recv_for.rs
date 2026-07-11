// S2 (fiber tier) -- fib.recv_for(deadline): the fiber analog of gen_server
// {noreply, State, Timeout}. The common recv() stays argument-free; the timeout
// arm is an explicit Err(Idle). Reads cleaner than recv(Deadline::Infinity).

use dreamvm_native::demo::Inbound;
use dreamvm_native::*;

fn body(fib: &mut Fiber<'_>) -> Result<(), ExitReason> {
    loop {
        match fib.recv_for::<Inbound>(Deadline::ms(5_000)) {
            Ok(Delivery::Call { msg: _, from }) => {
                from.reply(fib.env(), true)?;
            }
            Ok(_) => {}
            Err(Idle) => {
                // idle-timeout housekeeping, then keep looping
                fib.env().checkpoint();
            }
        }
    }
}

fn main() {}
