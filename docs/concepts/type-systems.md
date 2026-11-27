# Where the two type systems meet

Rust checks types when it compiles. The BEAM checks them when it runs, if at
all: any process may send any term to any mailbox, and finding out whether it
was the term you expected is your problem.

DREAM puts both in one runtime, so there is a line where one set of guarantees
stops and the other begins. Knowing where that line is explains the codec's
design.

## Terms are the shared currency

Everything crossing between Rust and BEAM code is a BEAM term: an atom, an
integer, a binary, a list, a tuple, a map, or a pid. Rather than serialising
into a private wire format, `Encode` and `Decode` map Rust structs and enums
directly onto shapes BEAM code already pattern-matches.

```rust,ignore
#[derive(Encode, Decode)]               // Default: BEAM map %{sku: "book", qty: 2}
struct OrderLine { sku: String, qty: u32 }

#[derive(Encode, Decode)]
#[term(tuple)]                          // Tuple: {:check_quota, 3}
struct CheckQuota { cost: u32 }
```

```elixir
# Elixir matches the exact shapes directly:
%{sku: "book", qty: qty} = order_line
{:check_quota, cost} = request
```

The derives let you choose a representation explicitly because `#[term(tuple)]`
and the default map shape determine whether BEAM code matches your data
positionally or by key.

## The map-or-tuple choice is a real tradeoff

The two representations carry the tradeoff BEAM developers already make.

A tuple is compact and matches positionally, which is precise and breaks the
moment the shape changes. A map tolerates extra keys and missing optional
fields, which survives schema growth and matches loosely.

Choose per message based on whether the protocol is a fixed record (such as a
Gleam record or Erlang tagged tuple) or an evolving interface.

## Static typing holds inside your process

Within a Rust process, the compiler does its usual work. A `Request` type
declares its reply with `#[reply(T)]`, so a call site knows its own return type
and a protocol change breaks the build rather than a production request.

The pairing is checked once, where the types are defined, rather than at every
call site.

## And stops at the mailbox

A mailbox accepts anything. Your process declared a protocol; the sender may
never have heard of it.

`Delivery::Foreign` is where DREAM makes that boundary explicit. A message that
matches neither an OTP envelope nor your protocol arrives whole, as the
original term, and your code decides what to do. Dropping it silently would
lose data, and failing the receive would turn a routine event into a crash.

Treat `Foreign` as a normal branch to write, not an error path: typed inside,
dynamic at the edge.

## Atoms are restricted by construction

`atom()` accepts only string literals. Atoms are interned and never garbage
collected, so creating them from untrusted input exhausts the atom table and
can take a VM down. Restricting the convenient constructor to literals makes
dynamic creation explicit: `Node::intern_atom` exists, returns a `Result`, and
puts the atom-limit failure somewhere you can handle it.

The same pattern recurs across the SDK: the convenient path is the safe one,
and operations with resource limits expose their failure mode directly.

## What this buys and what it costs

You get compile-time checking of your own protocols, decode errors as typed
values rather than panics, and Rust types that read like Rust rather than raw
term manipulation.

You do not get end-to-end static typing across the boundary, because the BEAM
side is dynamic. DREAM gives a precise account of where static checking stops
so your code handles the dynamic edge cleanly.

## Related

- [Messages and terms](../guides/messages-and-terms.md): the mapping in
  practice.
- [Messaging](../guides/messaging.md): `Delivery` and the receive loop.
- [Calling BEAM from Rust](../guides/calling-beam-from-rust.md): the same codec
  applied to calls into BEAM code.
