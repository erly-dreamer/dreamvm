// P5 -- a Decode-bound generic handler runs UNCHANGED against two tiers' decode
// sources (02 tier-portability). The bound is `T: Decode` (owned output); the
// same function body serves a fiber-tier source and an async-tier source.

use dreamvm_native::Waypoint;
use dreamvm_native::*;

// The portable handler: bound only on Decode, no tier knowledge.
fn handle<T: Decode>(src: TermRef<'_>) -> Result<T, ConvError> {
    T::decode(src)
}

// Fiber tier: decode from a message-backed view.
fn on_fiber(d: &Delivery<Raw>) -> Result<Waypoint, ConvError> {
    let view: TermRef<'_> = d.borrow()?;
    handle(view)
}

// Async tier: decode from a detached OwnedTerm's view. Same generic, unchanged.
fn on_async(t: &OwnedTerm) -> Result<Waypoint, ConvError> {
    handle(t.as_ref())
}

fn main() {}
