# Where the two type systems meet

Rust checks types when it compiles. The BEAM checks them when it runs, if at
all: any process may send any term to any mailbox, and finding out whether it
was the term you expected is your problem.

DREAM puts both in one runtime, so there is a line where one set of guarantees
stops and the other begins. Knowing where that line is explains most of the
codec's design.

## Terms are the shared currency

Everything crossing between Rust and BEAM code is a BEAM term: an atom, an
integer, a binary, a list, a tuple, a map, a pid. Not a serialised copy of a
Rust value, and not a wrapper type: they are the same values Erlang code
manipulates.

So a Rust type that crosses the boundary has to say which term shape it
corresponds to. That is the whole job of `Encode` and `Decode`: not
serialisation in the `serde` sense, but a stated mapping onto shapes BEAM code
already knows how to pattern-match.

This is why the derives ask you to choose a representation. `#[term(tuple)]`
produces `{point, X, Y}` and the default produces a map, and the choice is
visible because it is the difference between Erlang code matching your data
positionally or by key.

## The map-or-tuple choice is a real tradeoff

The two representations carry the tradeoff BEAM developers already make.

A tuple is compact and matches positionally, which is precise and breaks the
moment the shape changes. A map tolerates extra keys and missing optional
fields, which survives schema growth and matches loosely.

DREAM does not pick for you, because the right answer depends on whether the
protocol is a fixed record or a growing interface. Choose per message.

## Static typing holds inside your process

Within a Rust process, the compiler does its usual work. A `Request` type
declares its reply with `#[reply(T)]`, so a call site knows its own return type
and a protocol change breaks the build rather than a production request.

The pairing is checked once, where the types are defined, rather than at every
call site. That is what makes the guarantee cheap enough to rely on.

## And stops at the mailbox

A mailbox accepts anything. Your process declared a protocol; the sender may
never have heard of it.

`Delivery::Foreign` is where DREAM admits this rather than papering over it. A
message that matches neither an OTP envelope nor your protocol arrives whole,
as the original term, and your code decides what to do. The alternatives would
be worse: dropping it silently loses data, and failing the receive turns a
routine event into a crash.

Treat `Foreign` as a normal branch to write, not an error path. It is the shape
of the actual guarantee: typed inside, dynamic at the edge.

## Atoms are the one place the codec restricts you

`atom()` accepts only string literals, which looks like an ergonomic wart until
you know what atoms are.

Atoms are interned and never garbage collected. A program that creates them
from untrusted input exhausts the atom table and takes the VM down, and it is a
classic way to kill a BEAM system from outside. Restricting the convenient
constructor to literals makes the dangerous version something you have to ask
for: `Node::intern_atom` exists, returns a `Result`, and puts the atom-limit
failure somewhere you can handle it.

The general shape recurs across the SDK: the easy path is the safe one, and the
capability that can hurt you is available with its failure mode visible.

## What this buys and what it costs

You get compile-time checking of your own protocols, decode errors as typed
values rather than panics, and Rust types that read like Rust rather than like
term manipulation.

You do not get end-to-end static typing across the boundary, and no design
could give you that while remaining BEAM-compatible. The other side is
genuinely dynamic. What DREAM offers is a precise account of where the checking
stops, which is more useful than a guarantee that quietly does not hold.

## Related

- [Messages and terms](../guides/messages-and-terms.md): the mapping in
  practice.
- [Messaging](../guides/messaging.md): `Delivery` and the receive loop.
- [Typed imports](../guides/imports.md): the same codec applied to calls into
  BEAM code.
