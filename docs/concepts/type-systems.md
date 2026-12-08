# Where the two type systems meet

A Rust sender can name the type of reply it expects. An Elixir receiver can
match the same request as a tuple or a map. The two sides agree on the shape
of a BEAM value, so neither needs a second message format.

## Terms are the shared currency

A *term* is a BEAM value, such as a number, a binary, a tuple, or a map.
DREAM's `Encode` and `Decode` traits translate between terms and Rust values.
Here two Rust declarations choose shapes an Elixir process can match directly.

```rust
use dreamvm::prelude::*;

#[derive(Encode, Decode)]
struct OrderLine {
    sku: String,
    qty: u32,
}

#[derive(Encode, Decode)]
#[term(tuple)]
struct CheckQuota {
    cost: u32,
}
```

```elixir
%{sku: "book", qty: qty} = order_line
{:check_quota, cost} = request
```

The first pattern reads a quantity by its key. The second reads the value
after the `:check_quota` tag, which the Rust derive takes from the type name.

## The map-or-tuple choice is a real tradeoff

Use a tagged tuple when both sides agree on a fixed record. The decoder
checks the tag and the number of fields before reading them in order.

A map gives each field a name and leaves room to add another one. The derived
Rust decoder ignores extra keys. A field declared as `Option<T>` can be
absent, so an older sender can still talk to a receiver that has added an
optional field.

## Static typing holds inside your process

A Rust request that derives `Request` declares its reply with `#[reply(T)]`.
The compiler then knows which type a successful call returns. If the reply
type changes, call sites that use the old type get a compile-time error.

## And stops at the mailbox

A mailbox can also receive a term from a sender that knows nothing about the
Rust declaration. In a typed receive loop DREAM recognizes standard process
messages and tries to decode application messages. If a term matches neither,
`Delivery::Foreign` gives you the whole term, including the envelope of an
unrecognized call. You can inspect it, log it, or handle another protocol.

## Atoms are restricted by construction

A BEAM atom is a name such as `:check_quota`. Once interned in a VM, it stays
in the atom table for that VM's lifetime. Rust's `atom()` takes a string with
a static lifetime, such as a literal. For a name you obtain at runtime,
`Node::intern_atom` returns a result so you can handle a full table. Use a
string or binary for open-ended values such as customer names.

## What this buys and what it costs

You can change a Rust request and let the compiler find affected Rust
callers. On the BEAM side, the tuple tag, arity (number of elements), or map
keys are the contract. To check a change across languages, send the new value
through the existing receiver and check that its pattern still matches and
its reply still decodes.

## Related

- [Messages and terms](../guides/messages-and-terms.md) walks through the codec.
- [Messaging](../guides/messaging.md) shows how to handle each delivery in a receive loop.
- [Calling BEAM from Rust](../guides/calling-beam-from-rust.md) uses the same codec for function arguments and results.
