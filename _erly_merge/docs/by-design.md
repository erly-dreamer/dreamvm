# By design

Specific callouts for "why isn't this X?" questions. Add entries
here when a recurring question deserves a durable answer that
doesn't fit cleanly into an ADR or design doc.

The format for entries:

```
## Topic

Question someone might ask.

**Answer.** The actual answer, with links to ADRs / source / OTP
references where applicable.
```

## `rizer-erl-ast` does not see the `raw_abstract_v1` wrapper

Why does `parse_forms` in `rizer-erl-ast` accept a bare form list
when OTP's `beam_lib:chunks(File, [abstract_code])` returns
`{abstract_code, {raw_abstract_v1, Forms}}`?

**Answer.** The `{raw_abstract_v1, Forms}` shape is a `beam_lib`
compatibility wrapper that mirrors the legacy `Abst` chunk's
on-disk format. Modern BEAMs store the abstract code in the
`Dbgi` chunk as `{erl_abstract_code, {AbstrCode, CompilerOpts}}`,
where `AbstrCode` is a bare form list. `beam_lib` re-adds the
`raw_abstract_v1` tag when callers ask for the legacy
`abstract_code` chunk name (see `lib/stdlib/src/beam_lib.erl:1043`),
even when the data was extracted from `Dbgi`. This is back-compat,
not a storage convention.

`rizer-beam-format::DebugInfo::Erlang.abstract_code` produces the
bare form list directly, matching what `Dbgi` stores. Consumers
that have a `{raw_abstract_v1, Forms}` term from `beam_lib` unwrap
it themselves before calling our parser.

## Why is `remote_type` wrapped but `user_type` bare?

Why does the absform's `{remote_type, ANNO, [{atom, _, M},
{atom, _, N}, [Args]]}` wrap the module and name in `{atom, _, _}`
expression nodes, while `{user_type, ANNO, Name, [Args]}` keeps
the name bare?

**Answer.** It's a quirk of OTP's grammar in `lib/stdlib/src/erl_parse.yrl`.
`remote_type` has been historically representable as a runtime
`Mod:Type(...)` reference where `Mod` and `Type` could in
principle be expression-position values, so the parser's
representation wraps them as such. `user_type` is always a
local-type-alias call by name and never participates in
expression-position resolution, so the name is stored bare.

Practical impact for `rizer-erl-ast`: the parser uses
`parse_atom_name_term` (which strips the `{atom, _, _}` wrapper)
for `remote_type`'s `M` and `N`, and `expect_atom` for
`user_type`'s `Name`. Confusing the two is the kind of bug an
oracle test catches if and only if a curated input exercises a
remote type. It bit us at item 19 close; a curated remote-type
input is now part of the oracle to keep it caught.

## Why does the AST not preserve parenthesisation?

Why does `Expr` lose `(P_0)` vs `P_0` distinctions?

**Answer.** Erlang's abstract format itself is parenthesis-free.
`absform.md` line 163 says explicitly: parenthesised patterns
cannot be distinguished from unparenthesised ones in the form
list. `(1 + 2) * 3` and `((1) + (2)) * (3)` both produce
`{op, _, '*', {op, _, '+', {integer, _, 1}, {integer, _, 2}},
{integer, _, 3}}`. Our pretty-printer emits parentheses around
every `BinOp` operand for safety -- the parser folds them back
out on round-trip, so the AST is unchanged.

This is a feature: AST equality is structural, not textual, and
that's the right relation for analysis.

## Why does `Char {value: 10}` equate to `Integer {value: 10}`?

Why does the round-trip equivalence relation collapse the `char`
and `integer` shapes?

**Answer.** Because OTP's `erl_pp` does. A character literal
`$\n` parses to `{char, ANNO, 10}`, but pretty-printing it back
to source yields `10` (the integer form), since `10` is not a
printable codepoint and `$\n` would lose the original byte. The
result reparses to `{integer, ANNO, 10}`. This is a printer-side
canonicalisation we cannot fight -- so our equivalence relation
folds the two forms together.

The AST itself preserves the distinction: a parsed `{char, _, 10}`
arrives as `Expr::Char { value: 10 }`. Only the round-trip
relation collapses them.

## The phase-2 crate cadence

Why does every phase-2 crate land in the same five-shaped
sequence (scope doc -> skeleton -> body slices -> ADR 0008
oracle -> ready)?

**Answer.** It emerged. `rizer-etf` went through items 1, 2, 3,
4 (scope, skeleton, decode, encode + oracle); `rizer-beam-format`
through items 5, 6, 7, 8a-d, 9, 10 (scope, skeleton, IFF parser,
chunk decoders, encoder + oracle, close); `rizer-cookie` through
items 11-15; `rizer-erl-ast` through 16-20. The discipline is:
scope doc declares finite "done", the skeleton lands at the
agreed layer, the body lands in review-sized slices, the oracle
pins behaviour against OTP, and the release-readiness walk runs
the ADR 0005 checklist. This is the de-facto unit of work for a
foundation crate. Phase 3's protocol crates (`rizer-epmd`, `rizer-erldist`,
`rizer-rpc`) inherit it; the variant for protocol crates is that
"body slices" land against captured byte streams rather than
compiled artefacts, and the oracle pins handshake / message
shapes rather than encode/decode round-trips.

## Same-layer DAGs are the natural shape of a foundation tier

Why is layer 2 (format readers) a four-crate same-layer DAG
rather than a strict cascade across layers 2, 3, 4, ...?

**Answer.** Format readers compose other format readers. BEAM
chunks contain ETF blobs (`rizer-beam-format` -> `rizer-etf`);
the abstract format AST consumes ETF terms (`rizer-erl-ast` ->
`rizer-etf`); `rizer-cookie` is independent. The "strict
cascade" alternative -- one crate per layer -- inflates layer
count without architectural benefit: there is no shared *type*
that wants to live in a hypothetical layer 1.5 crate; there is
just a one-way *service* edge between siblings. ADR 0009
codifies the tooling rule (no upward deps; cargo prevents
cycles). The discovery here is that foundation tiers want this
shape by construction; phase 3's protocol crates and phase 6's
HCR primitives will likely look the same.
