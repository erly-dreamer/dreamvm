// E3 -- Request::Reply: Encode + Decode. Payoff: a GENERIC server over any
// R: Request can reply with R::Reply and needs NO extra `where R::Reply: Encode`
// bound -- the obligation lives on the trait. (Under the old `Reply: Decode`
// trait, `serve` below would not compile without adding that where-clause.)

use dreamvm_native::demo::{GetQuote, Validate};
use dreamvm_native::*;

// Bound-free generic server handler. The reply's Encode comes from the trait.
fn serve<R: Request>(fib: &mut Fiber<'_>, from: ReplyTo, reply: R::Reply) -> Result<(), ExitReason> {
    from.reply(fib.env(), reply)?; // needs R::Reply: Encode -- supplied by the trait
    Ok(())
}

// Instantiate it at two concrete Request types to prove it monomorphizes.
fn use_it(fib: &mut Fiber<'_>, a: ReplyTo, b: ReplyTo) -> Result<(), ExitReason> {
    serve::<Validate>(fib, a, true)?;
    serve::<GetQuote>(fib, b, dreamvm_native::demo::Quote { price: 1 })?;
    Ok(())
}

fn main() {}
