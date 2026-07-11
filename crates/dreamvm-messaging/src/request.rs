//! [`Request`] -- one call shape defined once, consumed by every caller tier.

use dreamvm_nif::{Decode, Encode};

/// A typed synchronous request: one `Request` impl per call shape, defined once
/// in the protocol crate and consumed by every caller (`env.call` fiber,
/// `ServiceClient::call` async, `Node::call` thread, `Vm::call_typed` tests) --
/// and by Elixir as a plain `GenServer.call`, since the encoding is an ordinary
/// tagged term.
///
/// `Reply` demands BOTH `Encode + Decode` (spike-adjudicated). A reply always
/// goes on the wire (the server encodes it), so `Encode` is honest; and putting
/// it on the associated type lets a generic server -- `fn serve<R: Request>(..,
/// reply: R::Reply)` -- compile bound-free where a caller-half-only trait fails
/// with a late `E0277` at the reply site. The cost is nil: a reply the Rust
/// side only ever decodes carries an unused derive.
///
/// `#[derive(Request)]` + `#[reply(Type)]` (re-exported from this crate)
/// generates the impl.
pub trait Request: Encode {
    /// The reply this request expects.
    type Reply: Encode + Decode;
}
