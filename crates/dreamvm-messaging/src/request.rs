//! Associate a typed call request with its reply type.

use dreamvm_nif::{Decode, Encode};

/// A synchronous request whose expected reply is known at compile time.
///
/// Define the protocol once and use it from fibers, `Node`, typed services, or
/// tests. Erlang and Elixir callers see the ordinary encoded term and may use
/// `gen_server:call` without a separate bridge protocol.
///
/// `#[derive(Request)]` with `#[reply(Type)]` generates the implementation. The
/// reply implements both [`Encode`] and [`Decode`] because servers encode it and
/// Rust callers decode it.
pub trait Request: Encode {
    /// The reply this request expects.
    type Reply: Encode + Decode;
}
