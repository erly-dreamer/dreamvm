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

## `erly-erl-ast` does not see the `raw_abstract_v1` wrapper

Why does `parse_forms` in `erly-erl-ast` accept a bare form list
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

`erly-beam-format::DebugInfo::Erlang.abstract_code` produces the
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

Practical impact for `erly-erl-ast`: the parser uses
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

**Answer.** It emerged. `erly-etf` went through items 1, 2, 3,
4 (scope, skeleton, decode, encode + oracle); `erly-beam-format`
through items 5, 6, 7, 8a-d, 9, 10 (scope, skeleton, IFF parser,
chunk decoders, encoder + oracle, close); `erly-cookie` through
items 11-15; `erly-erl-ast` through 16-20. The discipline is:
scope doc declares finite "done", the skeleton lands at the
agreed layer, the body lands in review-sized slices, the oracle
pins behaviour against OTP, and the release-readiness walk runs
the ADR 0005 checklist. This is the de-facto unit of work for a
foundation crate. Phase 3's protocol crates (`erly-epmd`, `erly-erldist`,
`erly-rpc`) inherit it; the variant for protocol crates is that
"body slices" land against captured byte streams rather than
compiled artefacts, and the oracle pins handshake / message
shapes rather than encode/decode round-trips.

## Why does `erly-spec` ship its own oracle while five sibling view crates inherit?

`erly-beam-diff`, `erly-appup`, `erly-relup`,
and `erly-release` all ship without a dedicated differential
oracle. `erly-spec` ships one. What's the principle?

**Answer.** A view crate inherits its oracle when its logic is
**structural selection** over already-decoded, already-validated
inputs (walking a `Vec<Form>`, comparing two `SpecDb`s,
classifying tarball entries by path). The bias risk has already
been pinned upstream by `erly-erl-ast`, `erly-beam-format`, or
`erly-etf`; this crate's correctness reduces to "did we route
the right structures to the right output positions?", which
property tests + real-fixture corpora cover faithfully.

A view crate **owns** an oracle when it performs **domain-specific
interpretation** -- field extraction with defaults, arity
validation, multi-form-shape dispatch -- that has the same bias
risk as a format decoder. `erly-spec` does this: it materialises
defaulted fields on `-spec` parsing, validates type-form arities,
and dispatches across `Type`/`Opaque`/`Nominal`/`Callback`/etc.
forms. Two implementations of that logic could plausibly disagree;
the oracle pins the canonical one.

The criterion is in ADR 0008 (amendment); this entry is the
reader's-perspective answer to "why this asymmetry?". `erly-
appup`'s parser does similar dispatch (seven `update` arities!),
but its inputs come from the file:consult/1 probe -- a real
external oracle for the term shape -- so the round-trip property
plus real-fixture corpus covers the same ground a dedicated
oracle would.

## Why does `erly-relup` define its own `LowLevelInstruction` instead of re-using `erly-appup`'s?

`erly-appup::Instruction` already has all 14 low-level variants
plus 6 high-level ones. Why does `erly-relup` define a parallel
14-variant enum?

**Answer.** Type-system enforcement of the relup invariant.
`.relup` files contain only low-level instructions (the high-
level forms get translated by `systools:make_relup`). A consumer
parsing a relup must not be able to receive an
`Instruction::Update(...)` from this crate by construction; the
type system enforces the invariant rather than relying on a
runtime check after parsing.

Per-variant struct types (`LoadLowInstruction`,
`RemoveLowInstruction`, `SuspendTarget`, etc.) and helper enums
(`PurgeKind`, `SuspendTimeout`, `CodeChangeMode`) are re-used
via `pub use erly_appup::...` -- no duplication of the
underlying field shapes, just a strict-subset enum on top.

Future consolidation (splitting `erly-appup::Instruction` into
`HighLevel` + `LowLevel` + a sum type) is tracked in
`erly-relup.md` (the "eventual 1.0 sweep" note); it earns its
place when a downstream consumer (e.g. a downstream HCR analyzer)
confirms which representation consumers prefer.

## Why is `erly-release` sans-io despite `flate2` and `tar` deps?

`erly-release` depends on `flate2` (gzip) and `tar` (tar
archive walking). ADR 0002 says foundation+protocol crates are
sans-io. Doesn't this break the rule?

**Answer.** No. `flate2` and `tar` are pure-data crates: they
take `&[u8]` in and yield iterators or buffers. They do not open
files, do not open sockets, do not spawn threads, do not require
a runtime. The "sans-io" rule is about runtime entanglement
(tokio, async-std, blocking I/O primitives that fix a deployment
shape), not about transitively depending on parsing libraries.
`flate2`'s underlying `miniz_oxide` decoder is byte-in / byte-
out; `tar::Archive::new(reader)` accepts any `Read` implementer,
including `&[u8]`.

The same justification applies to `erly-beam-format`'s
dependency on `flate2` (used to decompress `LitT` chunks from
OTP <= 27): the foundation crate stays sans-io because the
decompressor is pure data, not I/O.

## Why `Vec<VersionedInstructions>` over `BTreeMap<Version, _>` in appup and relup?

The `upgrades` and `downgrades` fields in `Appup` and `Relup`
are `Vec`, not `BTreeMap`. Why lose the cheap by-version lookup?

**Answer.** OTP's matcher is a linear walk in source order.
`appup_search_for_version/2` (in `lib/sasl/src/systools_relup.erl`)
walks the list and stops at the first match. For two
overlapping regex entries (in appup) or two distinct version
keys, the matcher's behaviour depends on which appears first.
A `BTreeMap`-keyed representation would silently reorder by
version-string lexicographic order and break compatibility with
OTP's matcher. `Vec<VersionedInstructions>` is faithful even
though it loses cheap lookup -- consumers needing by-version
lookup compose their own helper that mirrors OTP's first-match
semantics.

Same principle applies in `Release.applications` order
preservation when the `.rel` matters (it doesn't here -- start
order in the boot script is determined elsewhere -- so
`BTreeMap<Atom, ApplicationDir>` is fine).

## Errors carry `Anno` iff the input path includes an absform parse

`SpecError` and `BeamDiffError` carry `Box<Anno>` on certain
variants. `AppupError`, `RelupError`, `ReleaseError` carry no
`Anno` at all. What's the rule?

**Answer.** Errors carry `Anno` (source position) iff the
crate's input path includes an Erlang abstract-format parse.
`erly-spec` consumes `Vec<Form>` from `erly-erl-ast` (forms
carry `Anno`); `erly-beam-diff` carries `Anno` on its error
variants because its later input-path steps parse the `Dbgi`
chunk's absform. `MissingModuleAtom` itself fires earlier than
that, during the initial atom-table lookup in `build.rs`, and
uses `Anno::default()` because no source position is yet
available -- the crate's error type still carries `Anno` to
serve the absform-parsing variants that fire later. The other
three crates consume `erly_etf::Term` directly, and ETF terms
have no source positions to propagate -- the `.appup` /
`.relup` / `.rel` text was consumed by `file:consult/1` before
reaching us.

`erly-erl-term` shipped (`Status: ready`). All three crates
now offer `from_source_bytes` with optional source-position
tracking via that crate. The no-`Anno` entries remain honest
about what ETF-term inputs can carry -- those paths have no
source positions to propagate.

## Same-layer DAGs are the natural shape of a foundation tier

Why is layer 2 (format readers) a four-crate same-layer DAG
rather than a strict cascade across layers 2, 3, 4, ...?

**Answer.** Format readers compose other format readers. BEAM
chunks contain ETF blobs (`erly-beam-format` -> `erly-etf`);
the abstract format AST consumes ETF terms (`erly-erl-ast` ->
`erly-etf`); `erly-cookie` is independent. The "strict
cascade" alternative -- one crate per layer -- inflates layer
count without architectural benefit: there is no shared *type*
that wants to live in a hypothetical layer 1.5 crate; there is
just a one-way *service* edge between siblings. ADR 0009
codifies the tooling rule (no upward deps; cargo prevents
cycles). The discovery here is that foundation tiers want this
shape by construction; phase 3's protocol crates and phase 6's
HCR primitives will likely look the same.

## Snapshot retains module entries after delete+purge

After `would_delete` followed by `would_purge`, a module's entry
remains in `Snapshot.modules` with `current=None, old=None,
holders_of_old=empty`. Why not remove the entry entirely?

**Answer.** Keeping the entry simplifies the operation logic: every
`would_*` function pattern-matches on slot states without a
normalization step. After delete+purge the entry is in the fully-
unloaded state; subsequent operations on that module behave
correctly because they pattern-match on `current` and `old` being
`None`. A subsequent `would_load` returns `InitialLoad`, a
`would_purge` returns `NoOld`, and so on -- exactly as if the
module had never been seen. Removing the entry would require a
"normalize to absent" pass after each operation and would not
change observable behaviour. The entry is harmless; the operations
are total over it.

## Format-crate oracle precedes Status: ready, not the other way around

Why is the oracle required to exist and pass *before* a format crate's scope-doc
status flips to `ready`, rather than being completed as a follow-on?

**Answer.** The oracle pins correctness against the canonical OTP reference. A
scope-doc status of `ready` means "complete and fit for production use within
its declared domain." Without the oracle, the parser could carry fabricated or
biased field values that happen to pass our own property tests -- tests that can
only catch errors our model anticipated. `erly-crashdump` v0.1 is the case
study: fabricated memory-field values slipped in during development; they were
caught only because the oracle was eventually wired up. If the oracle had
remained skipping-on-absent-TOML, the fabricated fields would have shipped.

The rule: for any format or protocol crate, the differential oracle
infrastructure (probe + committed fixture + assertion) must be in place and
passing before the scope-doc Status flips to `ready`. Regenerating the oracle
after the flip and finding fabrication is not acceptable; at that point the
crate is already tagged ready. Per ADR 0008 the oracle is not optional and not
substitutable by property tests against our own model.

## Oracle fields parsed but unasserted are dead coverage

Why is `#[allow(dead_code)]` on an oracle struct field a smell?

**Answer.** An oracle struct deserializes the oracle TOML into typed fields.
If a field is deserialized but never asserted, the test is generating work
(parsing the TOML field, populating the struct) that produces no verification.
Worse, it creates the illusion of coverage: a reader sees a field named
`system_memory` in the oracle struct and assumes the test asserts it. They may
not notice that `#[allow(dead_code)]` is the only thing suppressing a warning
rather than an assertion.

`erly-crashdump` v0.1 shipped with five of seven memory fields tagged
`#[allow(dead_code)]` in the oracle test struct. The fields had real OTP-
extracted values in the TOML; the oracle was never comparing them against the
parser's output. The fix is straightforward: either assert the field (using the
same `-1 -> skip` sentinel pattern the other fields use) or -- if the field
genuinely cannot be grounded against OTP for this fixture -- leave a comment
explaining why, not a dead-code suppression.

The rule: any field present in a committed oracle TOML and deserialized into
the test struct must be either asserted in the test body or explicitly
accompanied by a comment stating why it cannot be grounded. `#[allow(dead_code)]`
on an oracle field is always a smell; it means the test has future-intent that
never materialised.

## `erly-gleam-cache`'s oracle is a dev-dependency, not a committed file

ADR 0008 mandates a differential oracle for format crates, and the
usual shape is a committed file of reference output produced by
running OTP. `erly-gleam-cache` runs the reference implementation
*in the test process* instead, as a dev-dependency. Why the
difference?

**Answer.** Because for this format the reference implementation
is a Rust crate. Every other oracle in the workspace has to shell
out to a BEAM to get reference output, so committing that output is
the only way to make the comparison repeatable. Gleam's compiler is
`gleam-core`, and `gleam_core::type_::ModuleInterface` derives
`Serialize` and `Deserialize` -- so the test can decode the same
bytes with both implementations and compare the values directly.
That is a strictly stronger check than a committed file: it catches
a divergence the moment the dependency pin moves, rather than the
next time someone remembers to regenerate.

The check compares the two decodes **by name**, not by re-encoded
bytes. Both values are serialised into a tree that keeps struct
field names in declaration order, enum variant names, and integer
widths (`tests/common/shape.rs`), and the trees are compared.

That distinction is the whole point, and the suite originally got
it wrong. The cache is `bincode::config::legacy()`, which is
positional: no field name and no variant name reaches the wire.
Under a positional encoding, a decode/re-encode round trip is the
*identity* on the bug class the oracle exists to catch. A mirror
that declares two same-typed fields in the opposite order reads the
compiler's `start` into its `end` slot and its `end` into its
`start` slot, then writes them back out in its own slot order --
reproducing the input bytes exactly, so the compiler decodes them
to the value it started with and the assertion passes. Any
permutation of enum variants with identical payloads behaves the
same way. What a byte round trip proves is that the total byte
layout agrees, which the fixture suite already asserts by comparing
re-encoded length against the committed bytes.

Names are the one thing the wire does not carry and `serde`'s data
model does. Recording them is what lets the oracle say something
the fixtures cannot.

A name comparison over the corpus still only pins the variants the
corpus produces, and most of them it cannot produce: Gleam writes
`inline_functions` only for the five functions on its inlining
allowlist, an `Origin` other than `Src` only for a `test/` or
`dev/` module, and a given `Warning` only when a program triggers
it. So a second suite (`tests/constructed.rs`) runs the comparison
the other way -- build an erly value, encode it, decode *that* with
`gleam-core`, compare shapes -- over hand-built values covering one
instance of every mirrored enum variant and every mirrored struct.
That is what reaches the bit-array pattern machinery and the
compiled decision tree, neither of which any Gleam program can
currently put in a cache.

`gleam-core` is a **dev-dependency only**, and the scope doc says
why it must stay one: it is the whole compiler plus its docs
generator, `ModuleInterface` carries no semver contract, and a
runtime dependency would pin erly to exactly one Gleam release.

The committed fixture corpus stays alongside it, regenerated by
`cargo xtask gen-gleam-cache-fixtures`. The two answer different
questions: the fixtures pin what real Gleam emitted at a known
version and keep their value without the dev-dependency; the
differential pins that we still agree with the current compiler.

Whether this pattern generalises is an open question -- it applies
exactly when the reference implementation is a Rust crate we can
link, which today means the Gleam-facing crates and nothing else.

## `erly-dets` rejects unclosed files; `erly-disk-log` accepts them

Both crates are sans-io readers for OTP storage formats and both
detect a "this log was not cleanly closed" condition. Why does
`erly-dets` split into `parse` (strict, rejects
`NotProperlyClosed`) plus `parse_permissive`, while
`erly-disk-log` exposes only `parse_segment` and surfaces
`SegmentStatus::Opened` as a header field for the consumer to
branch on?

**Answer.** OTP itself sets the bar differently for the two
formats:

- `dets:open_file/2` refuses to open a `NOT_PROPERLY_CLOSED`
  table without an explicit `repair => force`
  (`dets_v9.erl::check_file_header/2` returns `{error, not_closed}`
  on the unclosed flag). Mirroring this requires a strict default
  and an opt-in permissive mode.
- `disk_log:open/1` in `read_only` mode accepts an `?OPENED`-flagged
  segment without ceremony (`disk_log_1.erl:384-387`); the read
  path is the same regardless of the close status. A single
  `parse_segment` that surfaces the flag matches OTP's posture.

The asymmetry is faithful to canonical OTP rather than an
accident. A future consumer that wants strict-on-disk-log lands a
`parse_segment_strict` follow-on; a future consumer that wants
permissive-on-dets-by-default reaches for `parse_permissive`.

## Format crates expose `bytes()` accessors at the original borrow lifetime

Why do `erly-dets::DetsFile` and `erly-disk-log::DiskLogSegment`
both expose `pub fn bytes(&self) -> &'a [u8]`?

**Answer.** Sans-io format crates take a byte slice at parse and
borrow from it for the duration of iteration. Forensic and
hex-dump tools want the same slice back so they can render raw
regions alongside parsed values: highlighting the bytes a
particular entry came from, displaying the hex of a corrupt
chunk, correlating disk offsets with consumer-facing structures.
Returning the slice at the *original* borrow lifetime (`&'a [u8]`,
not `&self`-derived) preserves the consumer's ability to hold
the byte view independently of the parsed value.

This is the canonical shape across format crates that take a
slice at parse: `erly-dets`, `erly-disk-log`. Future format
crates with the same shape (single-shot parse over a complete
slice) inherit the convention.

## Why does `erly-source` emit `"$gap"` entries in `kind_strings`?

A consumer walking `kind_strings` from a `ParsedSource` encounters
`"$gap"` entries alongside grammar-node kind strings (`module_attribute`,
`function_clause`, etc.). What are these?

**Answer.** Tree-sitter does not assign every source byte to a named
node. Whitespace and comments between tokens are "extras" that the
grammar may or may not attach to surrounding nodes; the bytes that
remain unassigned have no slot in the rowan green tree unless we
explicitly fill them. A tree with holes would violate the
lossless round-trip invariant `SyntaxNode::text() == source`,
which is the contract `erly-source` guarantees.

The fix is to emit a synthetic rowan token for each contiguous run
of uncovered bytes. The kind string `"$gap"` names these tokens so
consumers can distinguish them from real grammar nodes. Consumers
walking `kind_strings` for grammar-level dispatch should filter
`"$gap"` entries.

The `$` prefix is intentional: no tree-sitter grammar node uses
`$`-prefixed names, so there is no collision risk with any
current or future grammar variant. Documented in the field doc on
`ParsedSource::kind_strings` and in `docs/crates/erly-source.md`.
The vector stores tree-sitter's grammar-owned `&'static str` names
and a static `"$gap"` sentinel directly; gaps do not require an
owned string allocation per occurrence.

## Why does erly-ttb have both strict `open` and `open_best_effort`?

Forensic inspectors are a primary consumer profile. They need to
load whatever is loadable from a damaged or partial TTB recording
and surface what's broken as caveats, not fail before analysis
starts. The strict `open` is the right shape for a programmatic
reader of clean recordings (its semantics are "give me a clean
session or tell me precisely why not"). The best-effort `open` is
the right shape for a tool that has a user looking at the
diagnostic output. Both paths share one walker (`inspect`); the
strict path converts the first per-node issue to a typed
`TtbError`. ADR 0018 anticipated this directory-aware probe
follow-up and left the shape open for the consumer to drive.

## Why does the erly-ttb / erly-fprof fixture generator not start net_kernel anymore?

Earlier versions of `cargo xtask gen-ttb-fixtures` and
`cargo xtask gen-fprof-fixtures` called
`net_kernel:start([..., shortnames])` before recording, so
that pids in the produced fixtures carried non-zero creation.
This worked around `erly-symbols::Pid::new` rejecting
`creation == 0` as reserved. ADR 0012 relaxed that invariant:
`Pid::new` and `Port::new` now accept any creation value and
return `Self` directly. The workaround is no longer needed.
Fixture bytes now match what a real non-distributed escript
or single-node tool produces, with `creation == 0` pids.

## Why does plan.md *Now* item DoD wording sometimes drift from what is delivered?

`plan.md` DoD bullets are intent-level descriptions written
before execution reveals format reality. When execution
surfaces a constraint that breaks the literal DoD, deliver
the spirit and document the divergence in the crate scope
doc's deferred-with-engineering-reason section.

Case study: `erly-fprof` v0.1's plan.md DoD said "differential
oracle against `fprof:analyse/1` output on a recorded profile
fixture." The actual delivery was a differential oracle against
`dbg:trace_client/2` (the trace reader) because
`fprof:analyse/1` outputs Erlang source text -- a non-trivial
separate parsing lift. That lift is deferred to v0.2 with an
engineering reason in `docs/crates/erly-fprof.md`. The spirit
(differential correctness against OTP behaviour) was met; the
literal target changed because the format reality demanded it.

## Why does `mix deps.tree` not get `MIX_QUIET=1`?

`MIX_QUIET=1` does not just suppress progress messages; it
suppresses `mix deps.tree`'s actual tree output as well. We
discovered this when `cargo xtask gen-project-probe-oracle`
captured an empty body. The wrapper in
`crates/erly-project-probe/src/mix.rs` therefore omits the env
var and relies on `--format=plain` (locale-independent ASCII)
plus stderr separation (Mix routes locale warnings and Hex
resolution chatter to stderr).

## Why does `erly-ets-snapshot` keep `id` and `owner` in `extras` rather than typing them?

ETS snapshots written by `ets:tab2file/2` carry the full
`ets:info/1` proplist as the file header. That proplist
includes runtime-coupled fields:

- `id` -- a `reference()` identifying the in-memory ETS
  table at write time. Has no meaning to a static reader;
  the table is gone, the reference is dangling.
- `owner` -- the `pid()` of the owning process at write
  time. Same observation.
- `heir` -- `none` or a `pid()`. Same.

`EtsHeader` surfaces the meaningful, stable fields as typed
slots (`name`, `kind`, `protection`, `named_table`, `keypos`,
`size`, `major_version`, `minor_version`, `extended_info`)
and collects everything else into `extras: Vec<(Atom,
erly_etf::Term)>`. The runtime-coupled fields land in
`extras` because:

1. Promoting them to typed fields would imply meaning they
   do not have on the read side. A `Pid` constructed from
   the owner field can be compared, displayed, hashed -- but
   none of those operations refer to anything real.
2. The reproducibility property the differential oracle
   needs survives: `id`/`owner`/`heir` are non-deterministic
   across regenerations (a fresh ETS table gets a fresh
   reference; a fresh escript gets a fresh pid), but the
   typed fields are stable. The oracle pins the typed
   fields and ignores `extras`.
3. Forward compatibility: future OTP versions add runtime-
   coupled keys (e.g. `decentralized_counters` was added in
   OTP 22+). The `extras` map carries them without forcing
   a parser update.

A consumer who explicitly wants the runtime-coupled fields
can walk `extras` themselves. The header type does not
hide the data; it just refuses to type it as if it were
meaningful identity.

## Why do BEAM fixture generators build a stable worker module via `compile:forms`?

`erly-fprof`, `erly-eprof`, and `erly-cprof` all generate
their fixtures by driving an Erlang escript that runs a small
workload through the corresponding profiler. The workload
needs to be a real BEAM function so the profiler can attribute
calls to it; the natural reach is for an inline lambda inside
the escript:

```erlang
%% the trap
lists:foldl(fun(X, A) -> A + X end, 0, lists:seq(1, 10000))
```

This compiles successfully but the lambda lives in the
escript's synthetic wrapper module, whose name embeds wall-
clock timestamps and a sequence number:
`gen_eprof_fixtures_erl__escript__1778__379250__223187__8`.
Every regeneration produces a different module name, so the
captured `module:function/arity` strings in the profiler
output are non-reproducible -- a hard violation of ADR 0008's
oracle-reproducibility expectation.

The workaround all three crates settled on: build a stable
worker module via `compile:forms` with a hand-written
abstract format, load it via `code:load_binary`, and call
into the *named* module from the workload. The synthetic
escript module name still appears in non-profiled positions
(e.g. profile control), but the workload's MFAs are stable
across regenerations.

This pattern is the established discipline for any future
BEAM fixture generator that needs to attribute calls to user
code. Inline lambdas in escripts are the trap; the named
worker module is the answer. See
`crates/xtask/src/oracle.rs`'s `FPROF_GEN_ERL` /
`EPROF_GEN_ERL` / `CPROF_GEN_ERL` for the canonical shape.

## Why are `CrashDump`'s term-section fields empty by default?

A reader looking at `dump.proc_heaps` after a successful
`erly_crashdump::from_bytes` and seeing an empty `Vec` will
reasonably suspect the parse silently dropped the
`=proc_heap:Pid` sections. It did not. Per `erly-crashdump`'s
*Notes on design choices* item 4 (lazy term-section decode),
`from_bytes` does the cheap parse pass (header, atoms,
processes, ports, ETS, schedulers, allocators, timers,
stacks, funs, memory, distribution) and **deliberately skips**
the term-decoded sections. The corresponding fields --
`proc_heaps`, `proc_messages_list`, `proc_dictionaries`,
`persistent_terms`, `binaries`, plus `literals: Option<...>`
-- start empty as a "lazy by default" signal.

The forcing function: a multi-GB crash dump on a memory-limited
operator's machine. Eager term decoding can take seconds and
multiply RAM use; lazy keeps `from_bytes` flat-cost so a TUI
can open the dump and show a dashboard before deciding which
heap the user wants to drill into.

To populate, consumers call the matching method:
- `cd.parse_proc_heap("<0.42.0>")` decodes one heap on demand.
- `cd.iter_proc_heaps(|h| ...)` streams every heap via
  callback (peak memory bounded to one heap at a time).
- `cd.parse_persistent_terms()`, `cd.parse_literals()` decode
  the singletons.
- `cd.parse_binary("ADDR")`, `cd.iter_binaries(|b| ...)` for
  refc binaries.
- `cd.load_all_terms()` populates every field at once.

The shape -- field-typed but empty-by-default -- chose
field-on-struct over a separate `LoadedTerms` companion type
because the engine in `erly-crashdump-inspector` already
constructs `CrashDump` literals with empty term fields and
passes them through its conversion pipeline. Keeping the
fields lets that consumer's pattern stay direct; the `parse_*`
and `iter_*` methods lazily fill them when the consumer
chooses.

## Why isn't the phase-9.5 `-blocking` struct plumbing extracted into a shared `BlockingClient<A, E>` core?

Eleven `-blocking` crates (eight BIF-query pairs plus three
lifecycle wrappers) ship a near-identical pattern:
`XClient<A: Adapter = DistConnection>` with `connect()`,
`with_adapter()`, `run_rpc()`, `drive_pending()`, and the same
four error variants (`Connect`, `Adapter`, `RpcTimeout`,
`NodeDown`). Per simplicity.md "third use earns consideration,
not commitment," we are well past third use. Why not extract a
shared core?

**Answer.** Considered post-`-prof-blocking`-trio and declined
at v0.1. The convergence is real (~280 lines of identical
`drive_pending` plumbing across eight query pairs alone), but
the cost of extracting outweighed the gain at the current size.

Three concrete reasons at v0.1:

1. **Each crate has its own error type.** A shared
   `BlockingClient<A, E>` would either be generic over the
   error (every call site still type-acrobats at the boundary)
   or force a shared error enum (cross-crate coupling and a
   leaky abstraction that covers up domain differences).
   Neither is better than the local 35-40 line `drive_pending`
   per crate.
2. **Local complexity is cheaper than global complexity here.**
   Each `-blocking` crate today is self-contained and readable
   end-to-end. The plumbing is mature, well-tested by mock-
   adapter sequencing tests in each crate, and lean.
3. **Future variation cost grows.** The moment one needs a
   custom retry policy, a different timeout strategy, or a
   per-call wrapping, the shared core becomes a constraint.
   Three crates (`-trace-blocking`, `-fprof-blocking`,
   `-eprof-blocking`) already have visibly different lifecycle
   shapes.

**Updated.** The runtime split (ADR 0028) changed the
trade-off. The `BlockingClient<A, E>` base now lives in
`erly-rpc-blocking` (absorbed from `erly-rpc-live` per ADR
0032; `LiveClient<A, E>` renamed to `BlockingClient<A, E>`);
`erly-rpc-tokio` ships a parallel async base. Capability
clients opt into either base if their error type and lifecycle
fit. Crates with distinct enough shapes
(`erly-cluster-blocking`'s `ClusterClient`, the lifecycle-
shaped trace / fprof / eprof clients) keep rolling their own
client struct against the codec directly. Generic over both
runtime AND error type was the wrong abstraction at v0.1;
rolling out two parallel client bases captures most of the
reuse without paying the function-color barrier cost.

## Why do `-blocking` `sample()` wrappers silently discard cleanup errors?

Every `sample()`-wrapping `-blocking` crate (cprof-blocking, msacc-blocking,
instrument-blocking where applicable, fprof-blocking, eprof-blocking,
trace-blocking) drives a `start` -> wait -> `analyse` -> `stop`
sequence end-to-end and discards the `stop` (or equivalent
teardown RPC) error when it surfaces -- both when `analyse`
failed *and* when `analyse` succeeded. The shape of `sample()`'s
return value reflects only the analyse outcome. Why hide a real
cleanup failure?

**Answer.** `sample()` is sugar: its value-add to the consumer
is the *analyse* result. A `Result<Analysis, _>` whose `Err`
arm conflates "the measurement failed" with "the measurement
succeeded but the remote profiler did not tear down cleanly" is
the wrong shape -- it forces every consumer to disambiguate two
unrelated failure modes on every call, and the common case
(analyse-ok, stop-ok) costs the most in API noise.

The escape valve is the fine-grained API. Every `-blocking` crate
that ships `sample()` also exposes `start` / `analyse` / `stop`
(or the equivalent lifecycle methods) as first-class public
surface. A consumer that needs cleanup-failure as an actionable
signal -- a long-running observability service tracking remote
profiler state, an integration test asserting clean teardown,
a session manager guarding against double-installation -- calls
the three methods separately and inspects the `stop` result
directly. The fine-grained path is not a workaround; it is the
designated tool for that requirement.

Trade-off: a silent `stop` failure leaves remote state
installed (cprof breakpoints, eprof gen_server, trace patterns,
fprof tracer, msacc system flag). The consumer's next call
against that node may observe stale instrumentation. Consumers
that care call the fine-grained API. The harder failure mode --
the consumer process dying mid-window without running `stop` at
all (kill -9, panic, hard exit) -- is a separate concern,
addressed by pairing the `start` with `erly-anchor` so a
remote anchor process trapping EXIT runs the teardown when the
dist channel drops. See the "Cleanup on disconnect" entry in
each `-blocking` crate's Cross-references section, and the
behavioural-guarantees discussion in
`docs/crates/erly-cprof-blocking.md` for the canonical articulation.

## Why does `erly-elixir-dbgi` reject the silent-Nil substitution pattern?

Why does the Elixir-Dbgi scope doc explicitly call out and reject
the warn-and-substitute-`Nil` pattern used in some analyser lifters for
unrecognised Elixir AST shapes? If the pattern works in an analyser, why not
borrow it?

**Answer.** An analyser is a single application; erly is a toolbox. The two
shapes have different downstream costs for the same recovery posture.

In an analyser, an unhandled AST shape at the lifter boundary
collapses to a placeholder, the analysis continues with reduced
fidelity, and the maintainer accepts the cost of "this rule
might silently misfire if the placeholder hit a load-bearing
branch." Prior-art analysers document this as a known brittleness with
the trigger "revisit if a real user surfaces a rule misfire
that traces back to a silent Nil placeholder." The recovery
posture works because the analyser's tests are exhaustive
enough to catch the common cases and the small team owns the
fix when an uncovered shape surfaces.

In a toolbox, the consumer of the format crate is *another tool
builder* whose tests we cannot see, whose downstream invariants
we cannot reason about, and whose deployment timeline we do not
control. A `Nil` placeholder that "keeps going" through the
decoder fabricates a typed value from an untyped one -- exactly
the boundary `CLAUDE.md`'s "Coercing malformed input at a
format boundary" pitfall names. The downstream consumer sees a
clean `AttributeBody::Hidden` or a present-but-empty
`Definition` and reasons accordingly. By the time the
fabrication is detected, the consumer's analysis has already
returned wrong answers.

The resilience discipline (`docs/stewardship/resilience.md`)
makes the call explicit: format crates surface typed errors
carrying a `TermDescription` for diagnostic; they do not
fabricate. This applies project-wide, not just to elixir-dbgi.
The pattern is named explicitly in the elixir-dbgi scope doc
precisely because a future maintainer familiar with analyser-tier
lifters might be tempted to mirror it without seeing the
trust-model and resilience-tier distinctions that make it
appropriate there and not here.

A future `erly-elixir-expr` (or similar) sibling crate could
choose to offer a richer recovery posture on top of the format-
crate-tier surface -- analyser-flavored consumers could wrap
the typed error with a "best-effort node, plus warning"
projection. That would be a deliberate adapter-tier decision,
not a format-tier decision. Earned-when: a concrete consumer
asks for that recovery posture.

## Why is `erly-cover-blocking`'s default `AnchorPolicy::RequireAnchor`?

Why does `erly-cover-blocking` auto-clean its cover instrumentation
when the consumer's anchor disconnects, when OTP's `cover` leaves
instrumentation in place across test-runner death?

**Answer.** Defensive-by-design for the consumer profile cover-
blocking serves. OTP `cover` is invoked from a test runner that
either succeeds, fails loudly, or is killed by a developer who
will notice; leftover instrumentation is the developer's
problem to clean up via `cover:stop/0`. Cover-blocking's consumer
is a Rust-side service driving a live BEAM whose process model
makes "did the controller actually die?" non-obvious from the
peer; `RequireAnchor` ties instrumentation lifetime to the
anchor, so a crashed controller cannot leave a peer permanently
instrumented. Documented in `docs/crates/erly-cover-blocking.md`
Notes on design choices.

## Why does `erly-dist-pool-blocking` auto-reconnect when OTP's `net_kernel` does not?

OTP's `net_kernel` is passive on connection drops -- the peer
that wants the connection back must re-establish. Why does
`erly-dist-pool-blocking` auto-reconnect with a configurable policy?

**Answer.** Production Rust services consuming the pool sit
behind a libcluster-style robustness expectation: nodes come
and go, the pool keeps the cluster view honest. OTP nodes are
each other's peers and rely on the BEAM's own supervision tree
to drive reconnection from the application layer; a Rust-side
pool has no such supervision tree to lean on, so the reconnect
loop lives in the pool itself. Configurable policy (backoff,
max attempts, give-up) keeps the shape composable without
hardcoding a single retry shape. The redesigned pool uses per-
peer worker threads (ADR 0030); auto-reconnect still applies
but runs on the per-peer worker rather than on a coordinator
tick. Documented in
`docs/crates/erly-dist-pool-blocking.md` Notes on design choices.

## Why are there TWO pools (`erly-dist-pool-blocking` and `erly-dist-pool-tokio`) instead of one?

Consumers fall into two roughly equal camps. Some don't want
tokio (analyser CLIs, short-lived tools, single-peer queries);
some need tokio (high-perf services, long-running observers,
cluster-member controllers). Cargo features can't gate
runtime selection cleanly (additive-by-convention, breaks
with mutually-exclusive flags), and a "generic over runtime"
trait runs into Rust's function-color barrier.

Two pools is the cleanest answer. They share `PoolConfig`,
`PoolEvent`, `PoolError`, the codec, and the wire protocol;
they differ only in their I/O driver. Most code lives once.

Detail in ADR 0028.

## Why isn't the OTP process semantics shared between `erly-node-blocking` and `erly-node-tokio` (a `NodeSubstrate` "rules-core")?

`erly-node-blocking`, `erly-node-tokio`, and the a custom BEAM VM each
implement the OTP exit / link / monitor / `trap_exit` rules
independently. Why not lift the shared decision logic into one
sans-io "process rules core" the way `erly-symbols` centralises
identity types (ADR 0004)?

**Answer.** The *rule* (trap exits become `{'EXIT', From,
Reason}` messages, else the process terminates; `kill` is
untrappable and rewrites to `killed`; a direct `normal` to a
non-trapping process is ignored; exits cascade through links;
`DOWN` fires to monitors) is a thin predicate. The volume around
it -- what "deliver" and "terminate" actually *mean* -- is
inseparable from each substrate's representation. A kill is
dropping an mpsc sender (`erly-node-tokio`), killing a `VecDeque`
slot and emitting a `SubscriptionKilled` event
(`erly-node-blocking`), or mutating a VM `ProcessStatus`, pushing
onto a typed signal queue, and queuing a scheduler wakeup against
a per-process heap with a reduction budget (the consumer's
`dreamvm-process`). A shared core would need a state-view trait it
reads through plus an effect enum each substrate interprets; that
interface is as large as the logic it shares, and every consumer
pays a translation cost. That is precisely the costume the
simplicity discipline rejects ("abstraction earns its place;
single-user abstraction is a costume").

The convergence point is the `NodeSubstrate` trait (ADR 0034),
not a rules-core. The trait abstracts exactly the surface where
three deliberately-different process substrates agree -- the
non-blocking op set -- and lets the representation below it
diverge. DREAM, the genuinely-different third implementor (a full
BEAM VM, not a node facade), confirms this: it hand-rolls its own
OTP semantics and converges with erly through `NodeSubstrate`, not
through shared rule code. **The non-shareability of the rules is
the evidence the seam is cut in the right place, not a defect to
refactor away.** A counter-attempt to extract the effects-core was
researched against the real a BYO-substrate runtime code and explicitly declined.

Because the rules cannot be unified, the guard against the
implementations drifting is a cross-substrate *behavioural
differential* (drive identical scenarios through each `impl
NodeSubstrate`, assert identical observable outcomes) -- not a
shared core. A real drift bug (a non-trapping process linked to
one exiting `normal` being wrongly killed) shipped this cycle and
was caught only by fresh-eyes review; that differential closes the
class. It is realised as the conformance battery in
`erly-node-substrate-conformance` (`run_all` over a
`ConformanceSubject`): each scenario *pins* the OTP-correct
observable outcome (not merely pairwise agreement), so a shared
regression fails too, not only a divergence. Mailbox outcomes are
normalized to an identity-free `Observed` vocabulary, collapsing
the starkest representational gap -- a non-trapping kill is a
slot-death `Err(Killed)` on `erly-node-blocking` but an in-band
`Killed` event on `erly-node-tokio` -- so the same spec runs over
both nodes and, post-v0.5, the consumer's own impl. The forcing-function
`normal`-from-link rule is one of its scenarios. Because each
scenario pins the OTP-correct value rather than merely asserting the
two nodes agree, the battery also catches *shared* bugs the nodes
get wrong the same way: it drove the exit-signal-rules fix by
failing on both nodes at once (both wrongly killed on `exit(Pid,
normal)` and mishandled the untrappable `kill`), then went green
once the unified exit-signal helper landed. All three rules
(`normal` ignored, `kill` -> `killed`, `kill` bypasses trap) are now
pinned. (This is why pinning the spec is worth more than a pure
sibling differential, which by construction passes when both
siblings share a bug.)

The pure leaf data structures with no behaviour (`LinkRegistry`,
`NamedProcessRegistry`, `NodeDownCause`, `decode_spawn_opts`) are
a separate, smaller question: byte-near-identical between the two
erly nodes, they may be deduplicated under identity-once when that
code is next touched. a BYO-substrate runtime does not share them either (its own
pid generator, per-process link sets), so even that dedup is a
two-sibling tidy-up, not an architectural move.

The monitor registry is in the same category with one twist: not
quite byte-identical. `erly-node-blocking` factors the state into
a `MonitorRegistry` struct (`monitors` / `by_target_pid` /
`named_target_node`); `erly-node-tokio` keeps the equivalent
maps as fields directly on `NodeCore` (`monitor_registry` /
`inbound_named_by_pid` / `named_target_node`). The structural
divergence is real -- the blocking `by_target_pid` indexes
pid-target *and* resolved-name-target monitors in one bucket map,
while tokio splits the resolved-name case into a dedicated
`inbound_named_by_pid` and scans the registry linearly for
pid-target monitors at exit time (O(N) on monitor count, fine for
the toolbox-grade scale). The same in-and-out bug fixes touch
both sides without forcing convergence (today's
`MonitorTarget::Name` noproc-DOWN fix is the worked example: same
rule, two near-symmetric edits). A future structural refactor
would converge them, but the trigger is a third consumer wanting
the same shape (the consumer's monitor implementation is its own thing
and would not, by itself, pull this), not "we touched it again."

## What does the `NodeSubstrate` seam abstract -- and what stays off it?

The seam (ADR 0034) exists so an OTP-service host -- supervisor,
gen_server, pg, code, io, net_kernel -- is written *once*, generic
over `NodeSubstrate`, and a BYO runtime drives it by implementing
the trait once. The load-bearing consumer is a BYO-substrate runtime (a real BEAM VM
at `~/projects/dreamvm`, not a node facade). Studying what DREAM
*wants* from the seam settled two recurring questions.

**(1) The seam's job is to run host *logic* synchronously on a
BYO scheduler -- not as async tasks beside it.** erly's runtime
host crates are tokio-native, so to consume one today a BYO-substrate runtime wraps
it in a tokio task with channel bridges (its `dreamvm-host-runtime`
does exactly this for `erly-pg-host`). That impedance bridge is the
thing the seam removes: a host's logic belongs in a sans-io `-core`
crate (generic over `NodeSubstrate`, no runtime), with the
`-blocking` / `-tokio` crates as thin bridges, so the consumer's
cooperative scheduler drives the `-core` directly with no tokio and
no channels. This is why the host-fleet `-core` retrofit
(`file-host`, `code-host`, `pg-host`, `global-host`, `genserver`,
`io-host`, `supervisor-host` done; `erpc-host` followed via the
ADR-0035 event-seam extension) is the right shape rather than
per-runtime host forks, and why the retrofit was sequenced by
the consumer's actual pull (`pg-host` was the host a BYO-substrate runtime was bridging
first), not by which extraction was easiest.

**(2) Named monitoring on the seam is local-only; cross-node
monitoring is dist-tier, off the seam.** A VM does all its *local*
process management -- spawn, link, monitor, mailbox, name registry
-- in its own process table, and handles *cross-node* signals
(inbound `MONITOR_P_EXIT`, outbound monitor framing,
`noconnection` DOWN on disconnect) in its own distribution layer.
DREAM confirmed it routes cross-node monitors through its own dist
code, never through `NodeSubstrate`. And on the erly side, *every*
substrate-generic host monitors by `MonitorTarget::Pid` (supervisor,
pg); none monitor by name, and remote-named monitoring
(`erlang:monitor(process, {Name, Node})`) is already an off-trait
`Node::monitor_named` (present on both nodes), exercised by node
dist tests, not hosts. So `MonitorTarget::Name` on the seam is a
*local* named monitor (node implied = self); the seam carries no
remote-named variant. Adding a node to `MonitorTarget::Name` for
the seam was considered and **declined** -- it is surface no host
consumer needs (the simplicity discipline rejects single-user /
zero-user abstraction), and it would conflate a dist-tier op into a
host-tier seam. The tokio `named_target_node` side-map is not a
seam smell: it is an implementation detail of the off-trait
`monitor_named` dist path. The seam is cut in the right place.

## Why is `erly-file-host`'s `FileHost` parameterized by the mailbox type, not the substrate?

A substrate-generic host that owns a registered named pid
(`file_server_2`) must hold that pid's mailbox to receive inbound
gen_calls. The obvious shape is `FileHost<S: NodeSubstrate>`
storing `S::Mailbox` -- and that is exactly what the ADR-0034
de-risking spike's `EchoHost<S>` does. But that shape is
**blocking-only**: `erly-node-tokio` implements `NodeSubstrate`
on a *transient* `NodeSubstrateGuard<'a>` (a lock guard
re-acquired per drive iteration, ADR 0035), so
`FileHost<NodeSubstrateGuard<'a>>` would be bound to a single
lock acquisition's lifetime and could never persist across the
loop. `FileHost` is therefore parameterized by the **mailbox type
`M`** (which carries no lifetime: `Mailbox` for blocking,
`AsyncMailbox` for tokio, `()` for a foreign stub); the
substrate-touching methods (`with_substrate`, `handle_event`)
stay generic over any `S: NodeSubstrate<Mailbox = M>` acquired
transiently at call time. This is the pattern **every**
mailbox-owning substrate-generic host must use -- the future
`erly-genserver` / `erly-supervisor-host` tokio retrofits will
hit the same wall. (erpc-host sidesteps it only because it owns
no per-host mailbox: it consumes node-level
`NodeEvent::SpawnRequest`, not a registered pid's gen_calls.) The
spike's stored-`S::Mailbox` shape was never validated against the
tokio guard, so it is not a counter-example.

## erly-node gen_call hosting is dist-peer-only by design

*(Historical note: `erly-file-host-tokio` and `erly-code-host-tokio`
previously decoded `'$gen_call'` in the bridge because the tokio node lacked a
structured `MailboxEvent::GenCall` variant. That gap is closed: `erly-node-tokio`
now decodes inbound `'$gen_call'` and `{system,...}` messages into structured
`MailboxEvent::GenCall` / `MailboxEvent::SysCall` variants before mailbox
delivery, and ships `From<MailboxEvent> for SubstrateEvent` in
`erly-node-tokio::substrate_event` -- symmetric with `erly-node-blocking`.
Both bridges now call `SubstrateEvent::from(event)` without re-decoding.)*

**erly-node gen_call hosting is dist-peer-only by design**: `reply_gen_call` routes a
reply solely through the peer registry (a local caller's reply
drops), and a local `node.send` to a registered name delivers as
`Message`, not `GenCall`. The host model is "remote peers call
us, we reply over dist"; a runtime whose *own local* processes
call `file_server_2`  implements `NodeSubstrate` itself and
does local delivery there. A consequence for tests: the bridge
crates' integration tests can only assert wiring / registration /
delivery-to-host, never observe a reply locally -- reply
correctness is pinned at `erly-file-host-core` via the
`StubSubstrate` capture + `erly-file` codec round-trip.

**This dist-peer-only boundary is deliberate, confirmed against the
primary consumer.** `erly-node-{blocking,tokio}` are the *peer-
connection* layer (inbound dist connections, distributed spawn
requests). They are not a local OTP runtime where Rust processes
`gen_server:call` each other -- that is the VM's job. DREAM
(`~/projects/dreamvm`) consumes `erly-node-tokio` strictly for the
peer-connection lifecycle and runs **all** local gen_server traffic
through its own scheduler / process table / mailboxes (stock
`gen_server.erl` bytecode over its own message passing); when a
local a BYO-substrate runtime process calls `file_server_2`, the consumer's own
`NodeSubstrate` impl delivers the reply locally. The substrate-
generic host *logic* (`erly-file-host-core`) is unchanged across
both: it just calls `reply_gen_call`, and each substrate routes it
(erly-node to a dist peer, a BYO-substrate runtime locally). So local gen_call
hosting belongs in the *substrate impl*, never in `erly-node`;
giving `erly-node` a local-delivery path would blur the
peer-connection boundary it is meant to be. A consumer that wants
local OTP-process-to-OTP-process hosting on plain `erly-node`
implements that delivery in its own `NodeSubstrate`, exactly as
DREAM does.

## Why is `erly-cluster-fanout::partition_view` snapshot-based, not subscription-based?

OTP exposes `net_kernel:monitor_nodes/1` for live partition
notifications. Why does `partition_view` sample each node's
`nodes()` and compute consensus from snapshots?

**Answer.** `net_kernel:monitor_nodes/1` is a BEAM-process-side
subscription -- the monitor delivers messages to a registered
pid running inside the BEAM. We run outside the BEAM and have
no synchronous subscription channel to plug into; the only
primitive available to a Rust-side observer is a periodic
`nodes()` poll. Snapshot consensus is therefore the right
primitive for our position -- not a degraded approximation of
subscription, but the honest shape of the question we can ask.
Documented in `docs/crates/erly-cluster-fanout.md` Notes on
design choices.

## Why does `erly-anchor` use `monitor_node`, not link-to-controller?

A natural way to bind a companion-side anchor to its Rust-side
controller's lifetime is to link to the dist controller pid.
Why does the anchor process call
`erlang:monitor_node(LocalNode, true)` instead?

**Answer.** The dist controller pid is `erts_internal`-flavored
and the API for fetching it has changed shape across OTP
versions; depending on it ties the anchor to undocumented
internals. `erlang:monitor_node/2` is a public BIF with stable
semantics: when the named node goes down, the monitoring
process receives `{nodedown, Node}`. The anchor watches for
the local node (its own node, named from the dist handshake)
going down -- which happens exactly when the Rust-side
controller drops the connection. Public BIF, stable semantics,
no internals coupling. Documented in
`docs/crates/erly-anchor.md` Notes on design choices.

## Why is `erly-node-blocking`'s mailbox default `Unbounded`?

A subscriber buffer that grows without bound looks dangerous.
Why not default to drop-oldest, drop-newest, or a hard cap with
backpressure?

**Answer.** Unbounded matches OTP mailbox semantics. A real BEAM
process's mailbox is unbounded; pressure propagates back to the
sender via the TCP receive window, which eventually trips the
peer's `busy_dist_port` mechanism and suspends the sending
process. That is the contract dist peers expect from a `!`
operation -- the message is delivered or the sender blocks.
Drop-oldest and drop-newest both break this contract silently:
the sender's `!` returns ok but the message vanishes, and the
peer has no way to detect the loss. A hard cap with a typed
error at the consumer is honest but does not match what OTP
nodes negotiate over dist. The unbounded default keeps the
contract; consumers who want a cap reach for a wrapped
subscriber and accept the asymmetry consciously. Documented in
`docs/crates/erly-node-blocking.md` mailbox pressure section.

## Why is `erly-node-blocking`'s `GlobalStrategy::HonestStub` the default?

`global` is OTP's distributed name registry. A Rust-side node
could plausibly ignore the global protocol entirely. Why does
`erly-node-blocking` ship a stub that responds to `init_connect` at all?

**Answer.** Ignoring the global protocol crashes the peer's
`global_name_server`: the peer waits for our `init_connect`
reply during the synchronization phase and times out into an
error path that is not on its tested-path list. The honest-stub
response -- immediate `in_sync` claiming zero registered names,
then silently dropping the subsequent consensus phases -- is
what a Rust-side node can truthfully claim. We serve no global
names; we cannot vote in the consensus protocol because we do
not implement it; saying so honestly via the protocol's own
shape is the cooperative posture. Full global participation
would require implementing the lock-and-resolve consensus
protocol, which is out of scope. Documented in
`docs/crates/erly-node-blocking.md` Notes on design choices.

## Why does `SpawnResponse::refused_system_limit()` refuse with `system_limit`?

When a host refuses a SPAWN_REQUEST via
`SpawnResponse::refused_system_limit()` (e.g. the erpc host on a non-erpc MFA, or
a pool-shutdown refuse), why does it return `system_limit` and not the more
familiar `noproc`? (Pre-ADR-0035 this was the blocking node's default
`SpawnHandler`; the synchronous handler is gone, but the refuse atom and its
rationale are unchanged -- the choice now lives on `SpawnResponse`.)

**Answer.** `noproc` is the wrong atom. It is what
`gen_server:call` raises when you call a dead pid -- the
caller-side "I cannot find a receiver" shape, not the
receiver-side refuse shape. OTP's actual SPAWN_REPLY error
atoms (per `erts/preloaded/src/erts_internal.erl` and the
SPAWN_REPLY codec) are `badopt`, `system_limit`, and
`argument_list_decode_failure`. Of those, `system_limit` is
the closest match for "the receiver hit a self-imposed limit
and is refusing" -- it is the atom an OTP node uses when its
process table is full. Defaulting to `system_limit` keeps the
refuse path on OTP's tested error path. Documented in
`docs/crates/erly-node-blocking.md` SPAWN_REPLY refuse semantics.

## Why does `erly-erldist-blocking` ship both `send` and `send_blocking`?

Two send variants is more API surface than the apparent
benefit. Why not pick one shape?

**Answer.** Two distinct consumer profiles want different
semantics for the same operation. An event-loop consumer (a
Rust service driving many connections from a single thread)
wants the non-blocking shape: `send` returns
`Err(SendError::WouldBlock)` when the socket buffer is full so
the consumer can yield and try again. A service consumer
running a thread per connection wants the OTP-faithful shape:
`send_blocking` suspends the caller until the bytes are
written, mirroring what an Erlang process sees when its dist
port goes busy. Collapsing to one shape loses the other; the
two are call-site-readable (the name distinguishes them), and
the cost of dual API is small -- a few extra lines of method
plumbing. Documented in `docs/crates/erly-erldist-blocking.md`
Send semantics section.

## Why does `erly-rpc` expose explicit `cancel` when OTP uses implicit-via-expiry?

OTP's `erpc:send_request` / `wait_response` model lets an
abandoned request expire by reference. Why does `erly-rpc`
ship an explicit `cancel` method?

**Answer.** Sans-io discipline. The state machine in
`erly-rpc` has no clock -- it cannot age out a pending request
on its own because it does not own the passage of time. An
explicit `cancel` is the correct primitive for a sans-io
shape: it marks the pending entry as cancelled and ignores any
subsequent reply, leaving lifecycle decisions to the consumer
or its adapter. The OTP shape leans on the BEAM's monotonic
clock and reference-timeout machinery, which we do not have
access to from a sans-io tier. Explicit `cancel` also composes
cleanly with any adapter -- `erly-rpc-blocking` and
`erly-rpc-tokio` each synthesise the OTP shape by tying
`cancel` to a timeout in their own runtime, but the
underlying primitive stays clock-free. Documented in
`docs/crates/erly-rpc.md` Notes on design choices.

## Why is `erly-cluster` read-only at v0.1?

Cluster operations like joining a peer, kicking a node, or
forcing a connection are first-class in the BEAM operator's
vocabulary (`net_kernel:connect_node/1`,
`erlang:disconnect_node/1`). Why does `erly-cluster` stop at
read-only inspection and route mutation to a sibling
`erly-cluster-mutate` crate?

**Answer.** Deliberate separation of concerns, not a tooling-
only choice. Long-running Rust-side services that mutate
cluster state -- deployment controllers driving rolling
restarts, partition-aware caches reacting to topology changes,
operators driving node lifecycle from a control plane -- are a
distinct consumer profile from inspection tools. They want a
focused crate that takes mutation seriously (retry policy,
idempotency, lifecycle errors) rather than a kitchen-sink
crate that mixes read and write surfaces. Keeping the read-
only toolkit focused keeps its scope honest for inspector
profiles too; the mutation sibling earns its own scope doc and
its own discipline when it lands. Documented in
`docs/crates/erly-cluster.md` Out of domain section.

## Why does `erly-rpc` `block_call` default to `self_pid` in the Gleader slot when OTP uses the caller's `group_leader()`?

OTP's `rpc:block_call/4` at `rpc.erl:535` passes the caller's
`group_leader()` as the `Gleader` element of the request tuple
(`{block_call, M, F, A, Gleader}`), so any `io:format` output the
remote function emits streams back to the calling shell's IO
server. `erly-rpc::Rpc::block_call` defaults to `self_pid`
instead. Why the divergence?

**Answer.** Deliberate, follows from the synthesised-local-pid
posture in the **standalone** constructor (`Rpc::new`). The state
machine has no real local process to serve as a group leader; it
fabricates a `Pid` once at construction time (see `erly-rpc.md`
Identity sources / Notes on design choices). That pid never
receives mail. Setting it as the Gleader is the honest no-op
shape: remote `io:format` output is sent to a pid that nobody is
listening on, and silently discarded. Reusing OTP's real
`group_leader()` is not an option because we are not an Erlang
process. Consumers who need IO routing reach for
`block_call_with_gleader` (or `call_with_gleader`), passing in a
pid they actually own -- typically a real process on the peer
node, or a pid synthesised against a fake local server they have
arranged to consume IO. The `call` / `call_with_gleader` and
`block_call` / `block_call_with_gleader` splits exist exactly to
keep the default honest while letting the rare IO-routing case
opt in. Documented in `docs/crates/erly-rpc.md` Scope (under
`block_call`).

**The Node-bound path resolves the divergence honestly.** Per
ADR 0022, consumers running a `erly_node_blocking::Node` use the
`Rpc::with_node` constructor instead of `Rpc::new`; the rpc state
machine then borrows a real local pid from the Node's
`ProcessRegistry`, and the consumer gets that pid back as a
handle to a real `Mailbox`. With that constructor, `block_call`'s
default of `self_pid` for the Gleader slot is no longer a lie --
it is the rpc client's *own* pid, which has a real mailbox the
consumer can `recv` on. Remote `io:format` output arrives as
messages the consumer can process. The no-op fallback documented
above applies only to the standalone shape; the Node-bound shape
is OTP-honest by construction.

## Why does `erly-dialect` render a single-segment Gleam module as Erlang form?

When `FunctionRef::gleam(&["mod"])` renders, the output is
`mod.fn/0` (Gleam dot-notation). When the same module appears as
`Mfa { module: atom("mod"), function: atom("fn"), arity: 0 }`,
the renderer emits `mod:fn/0` (Erlang colon-notation). Why
doesn't the `Mfa` form also detect single-segment Gleam modules?

**Answer.** It cannot, by construction. `Mfa::module` is a bare
`Atom`; the dialect renderer detects Gleam by looking for the
`@` separator that Gleam compilers introduce between the module
path and the local name (e.g. `gleam@list@map`). A single-segment
Gleam module ("mod" with no nesting) carries no `@`, so the
renderer has no signal to distinguish it from an Erlang module
named "mod". The detection is best-effort and conservative -- when
in doubt, fall back to Erlang form. Multi-segment Gleam modules
are unambiguous and render correctly.

The `FunctionRef` form does not have this problem because it
carries an explicit per-construction tag (`FunctionRef::gleam(_)`
vs `FunctionRef::erlang(_)`); the dialect is known at the call
site, not inferred from the atom shape.

For tools that need Gleam-form rendering of single-segment
modules: construct via `FunctionRef::gleam(&["mod"])` directly
rather than routing through `Mfa`. The byte-equality parity
tests in `crates/erly-dialect/tests/` deliberately use
multi-segment module names to avoid this asymmetry.

## Why did `erly-erpc-host` require a new spawn-request seam (ADR 0035), not just new ops?

The five host-crate retrofits before erpc-host (genserver, pg, file, code, global) each
added only coarse, already-natural `NodeSubstrate` ops: spawn / send / monitor
/ exit / register / `reply_gen_call`, plus at most two small additions (gen_server's
`SysCall` + `terminate_local`; global's `is_process_alive` + `is_local_pid`).
erpc-host could not follow that pattern because it is coupled to an entire
**inbound sub-protocol** the seam did not model.

Before ADR 0035, the node received a `SPAWN_REQUEST` and called a **synchronous**
`SpawnHandler` (installed at `NodeConfig` time, not on the seam) that returned
`SpawnDecision::Reply | Defer`. A foreign substrate  has no
`NodeConfig::spawn_handler`, so a half-generic host (concrete install + generic
drive loop) would not actually serve DREAM. The whole inbound path had to cross
the seam.

**ADR 0035 decision: event-based spawn-request seam.** The inbound spawn
request becomes a driver-fed event; the host handles it in its event loop and
replies via a substrate op. This unifies the awkward synchronous-callback-plus-
deferred-event split into one event-driven flow, and is the only model that
serves blocking + tokio + a BYO-substrate runtime from one host implementation.

The seam additions to `erly-node-substrate` were additive (only
`erly-node-blocking` implemented the trait at that point):

- Value types `SpawnMfa`, `SpawnOpts`, `SpawnRequest`, `SpawnResponse` lifted
  from `erly-node-blocking` into `erly-node-substrate` and re-exported by
  `erly-node-blocking` (the `SendTarget` precedent).
- `SubstrateEvent::SpawnRequest { request: Box<SpawnRequest> }`.
- Trait op `reply_spawn_request(&mut self, request_ref: &Ref, response: SpawnResponse) -> Result<(), Self::Error>`.

`erly-node-blocking` was changed to auto-defer every inbound `SPAWN_REQUEST`,
stash the `SpawnRequestHandle` keyed by `request.ref_`, and surface
`NodeEvent::SpawnRequest` (bridged to `SubstrateEvent::SpawnRequest`). The
public `SpawnHandler` / `SpawnDecision` trait+enum were removed -- erpc-host
was the only real consumer (every other `spawn_handler` reference in the
workspace was `NodeConfig { spawn_handler: None, .. }`).

The result: `ErpcHost::build` no longer returns a `Box<dyn SpawnHandler>`;
nothing to install. The host is driven purely by events. See ADR 0035 for the
full rationale and `docs/crates/erly-erpc-host-blocking.md` for the current
design.

## `erly-erldist-tls-blocking`'s `MutualAuth` is asymmetric across initiator and acceptor

Why is `TlsClientMode::MutualAuth.additional_verifier` an `Option`
while `TlsServerMode::MutualAuth.client_cert_verifier` is a
required field (no `Option`)?

**Answer.** The asymmetry is enforced by the type: the initiator
and acceptor roles have different verification contracts, and
the type system makes the wrong shape impossible by construction.

On the initiator side rustls's `WebPkiServerVerifier` already
does a full X.509 chain check against the configured `root_store`;
`additional_verifier` is an *extra* operator-supplied policy hook
(pin a fingerprint, match a SAN entry against the node name, ...)
layered on top. A `None` value falls back cleanly to "chain check
is the policy."

On the acceptor side rustls has no implicit anchor for client
certs -- `root_store` is an initiator concept -- so the fallback
would have to be either "verify against the server's own CA chain"
(rarely what an operator wants; the typical setup pins clients to
a separate CA bundle) or "accept anything." Silently installing
accept-anything for a mode named "Mutual Auth" defeats the mode.
Making `client_cert_verifier` a required field in the variant
forces the operator to make the policy choice explicit at
construction time; a missing-verifier error cannot occur at
`bind`-or-`connect` time because it cannot be constructed.

This mirrors OTP's `inet_tls_dist` posture, which is similarly
asymmetric: the outbound path relies on the operator's `verify_fun`
plus chain validation, and the inbound path wires its own
`verify_client/3` callback against the kernel's
`net_kernel:allowed/0` set. See
`docs/crates/erly-erldist-tls-blocking.md` (`TlsListener::bind`
contract) and `~/github/erlang/otp/lib/ssl/src/inet_tls_dist.erl`
(`accept_one/3`, `do_setup/7`).

## Why does `erly-node-blocking` ship as multiple chunks when the single-commit buildout is the project norm?

**Question.** Memory + scope-doc language both say crate buildouts
ship as single `feat()` commits ("skeleton + parser + tests +
fixtures + oracle" in one go). Recent wave-3 buildouts
(`erly-cluster-fanout`, `erly-anchor`) each landed as one ~2k
LoC commit. `erly-node-blocking`'s buildout is split into five chunks
(scaffold + lifecycle + mailbox + responders + realotp). What
broke the norm?

**Answer.** The `erly-node-blocking` DoD is qualitatively larger than the
wave-3 crates. Seven internal subsystems, a multi-trait handler
surface, two modes (B + C) with different protocol surfaces, link
/ monitor / exit semantics, both inbound and outbound peer
management, and a real-OTP integration test matrix. Realistic LoC
estimate is 4-6k. That exceeds two limits at once:

- **Subagent context budget.** A sonnet implementer can produce a
  cohesive ~2k-LoC commit; a 5k-LoC dispatch reliably hits
  context exhaustion mid-buildout (memory: re-dispatch fresh
  subagent on context exhaustion). The fix-on-exhaustion pattern
  is more expensive than chunking up front.
- **Review-as-documentation budget.** A fresh-eyes reviewer
  reading 5k LoC of diff cold cannot apply the same scrutiny as
  on 1.5k LoC. The chunk-boundary review (loop.md Q9) loses
  signal when the chunk crosses a reader-cost threshold.

The chunking discipline applied: each chunk is a coherent
functional slice, not a "fragment of a slice" -- subsystem
scaffold + identity + names, then lifecycle (start + acceptor),
then mailbox + send + link, then handler-surface (spawn +
global + net_kernel + sys), then realotp + status flip. Each
chunk gets its own fresh-eyes review at the boundary. The crate
ships ready when the last chunk lands; Status flips once, at the
end. This is *not* a precedent for fragmenting wave-3-sized
buildouts -- the norm there stands. The trigger for chunking is
"the cohesive buildout exceeds either the sonnet context budget
or the reviewer reader-cost budget." Future buildouts of similar
size inherit the same exception. Two subsequent buildouts
followed the same pattern: `erly-cover-blocking` (Wave 5;
composes `erly-cover` codec + `erly-rpc` + `erly-erl-rewrite` +
`erly-anchor` + `erly-dist-pool-blocking` + `erly-cluster-fanout`
+ widened `erly-cluster` into one consumer-facing handle; Status:
ready) and `erly-cluster-mutate` (mutating sibling of
`erly-cluster` across the same BIF surface; Status: ready).

The earlier "fragment buildouts into per-slice commits to give
Q9 more transitions" guidance (now removed from `loop.md`) was
the wrong reaction to a related concern; it produced fragments
without functional cohesion. The current shape is functional
slices, not arbitrary slices.

## erly models OTP's *observable* behavior, not its internal process topology

**Question.** erly doesn't reproduce some things a real BEAM node
does internally -- it doesn't answer `net_kernel`'s `get_status`
request to a dist controller, and it doesn't carry the exact
`net_kernel`/`dist_util`/port process split. Isn't "behave like a
real Erlang node" violated?

**Answer.** No -- the fidelity target is what a *peer on the wire*
or a *consumer of the crate's API* can observe, not OTP's internal
process architecture. erly speaks the distribution protocol; it
does not reimplement BEAM's `net_kernel` / `dist_util` con_loop /
port topology, and it should not. Two concrete consequences:

- **`get_status` is not answered, by design.** `net_kernel` sends
  `{From, get_status}` to its *own* dist controller process
  (`dist_util.erl` con_loop) and reports `get_status_failed` if no
  reply comes. That exchange is intra-node and never crosses the
  wire -- a peer cannot observe whether the thing it is connected
  to answers its own `get_status`. erly collapses
  net_kernel+controller into one Rust implementation, so there is
  no separate process to query and nothing observable to be
  unfaithful to. Reproducing the split would copy OTP's internal
  structure for zero observable benefit (and fail the simplicity
  bar). `get_status_failed` is therefore not in
  `NodeDownReason` -- it is unreachable here, not omitted.

- **`NodeDownReason` granularity is a deliberate, consumer-facing
  choice (not a floor).** `net_kernel` passes the dist controller's
  *exit reason* through to `monitor_nodes`'s `nodedown_reason`
  verbatim (`connection_closed` is never assigned in
  `net_kernel.erl`; it is the controller's exit reason on a clean
  close). erly *is* the controller, so it can emit any reason
  vocabulary it likes. It folds peer-EOF, transport reset, and
  post-handshake decode failure into `ConnectionClosed` -- matching
  OTP's documented consumer vocabulary (the nine `nodedown_reason`
  values), with the precise typed cause still on the follow-up
  `Err`. Finer granularity (distinguishing a reset from a clean
  FIN) is a free knob to turn if a consumer needs it, not a missing
  feature. See ADR 0026.

The general rule for "is this an OTP-fidelity gap?": erly must
**behave like a regular OTP node from the rest of the cluster's
point of view** -- a good citizen. Anything another node, a peer's
`net_kernel`, or the wire protocol can observe, and any side
effect erly produces or consumes in the cluster, must match what
a real OTP node does. Diverge there and it is a gap.

The exception is **introspection of the erly node itself**:
`process_info` on a erly process, a process list, scheduler or
memory internals, the dist-controller process identity -- these
can legitimately differ, because erly is not a BEAM VM inside.
Those differences are by design, not findings. The line is
outward citizen behavior (must match) vs inward node internals
(may differ). Internal process topology and intra-node protocols
(`get_status`, the `net_kernel`/controller/port split) fall on the
"may differ" side unless they leak into observable citizen
behavior.

## Why is `erly-node-tokio` a rewrite of `erly-node-blocking` instead of a port?

`erly-node-blocking` holds its core state in
`Rc<RefCell<NodeCore>>` (see
`crates/erly-node-blocking/src/node.rs`). This makes `Node`
`!Send` by design -- cross-thread work hands results back to the
owning drive thread (a `Send` `GenCallEnvelope` channeled back,
etc.) rather than mutating node state from another thread.

A tokio sibling cannot mechanically translate this. Tokio's
work-stealing pool requires task state to be `Send`. So
`erly-node-tokio` needs either:

- `Arc<Mutex<NodeCore>>` -- straight ownership translation,
  every borrow_mut becomes a lock acquire. Contention on the
  drive loop.
- The actor pattern -- one task owns NodeCore exclusively;
  public operations route via mpsc + oneshot reply.

Neither is a syntactic port; both require redesigning the
node's internal architecture. The choice was made:
`Arc<tokio::sync::Mutex<NodeCore>>` -- straight ownership
translation, every borrow_mut becomes a lock acquire. The
actor pattern was considered and declined (added coordination
overhead without a measured contention problem). The rewrite
shipped as `erly-node-tokio` Status: ready (v0.1).

Detail in ADR 0028.

## Why do we say `erly-erpc-host` and not `erly-erpc-server`?

OTP's internal module name is `erpc_server` (similarly
`io_server`, `code_server`). The natural name would be
`erly-erpc-server`. We chose `erly-erpc-host` instead.

The reasoning is uniformity. The naming convention (ADR 0032)
uses `-host` for every locally-hosted protocol; carving out
`-server` for OTP-named "_server" capabilities breaks the
one-rule-per-suffix discipline. A consumer scanning
`Cargo.toml` should be able to deduce a crate's role from its
suffix without a reference table. The slight OTP-vocabulary
loss is acceptable; the consistency win is worth more.

Detail in ADR 0031 and ADR 0032.

## `ctx.boolean()` and `ctx.nonempty_list(T)` are BDD sugar, not leaf atom kinds

Why don't `Boolean` and `NonemptyList` appear in `AtomKind`? They are
common types and getting them as a structural projection seems useful.

**Answer.** They are deliberately implemented as BDD-level shorthand
over more-primitive `AtomKind` cases, not as their own leaf variants:

- `ctx.boolean()` constructs `Union(AtomLit("false"), AtomLit("true"))`
  via the lattice's union machinery. There is no `AtomKind::Boolean`.
- `ctx.nonempty_list(T)` constructs the intersection
  `ProperList(T) & ~EmptyList` (a proper list excluding `[]`). There is
  no `AtomKind::NonemptyList`.

This keeps `AtomKind` minimal and avoids special-cased equality / BDD
ordering rules for sugar constructors. The lattice canonicalises both
shapes consistently, so identity / hashing / subtype queries work
without per-sugar-variant code.

**The implication for boundary consumers.** Code
that projects a `erly_types::Type` back to a flat representation
like `PrimedType` must recognise these two specific structural shapes
and map them back to their named sugar form (e.g.
`PrimedType::Boolean`, `PrimedType::NonemptyList(T)`) -- otherwise
those shapes degrade to `Union(...)` or `Other` at the boundary, losing
fidelity.

**Stability contract.** Changing the canonical encoding (e.g. adding a
leaf `AtomKind::Boolean` or `AtomKind::NonemptyList`) is a **breaking
change for boundary consumers**. Any boundary consumer's bridge recognisers
depend on the exact shape the lattice produces today. Any future change to
`ctx.boolean()` / `ctx.nonempty_list()` must announce the canonicalisation
change explicitly and audit downstream recognisers. The periodic-audit
checklist (`docs/process/periodic-audit.md`, when present) should
include "bridge recognisers still fire after erly-types ctx-method
changes" as a sweep item.

## `mk_branch` collapses `(Union & Leaf)` intersections to the leaf

Why does `bdd_and(integer() | float(), 1..10)` intern as `IntRange{1,10}`
and not as a two-level Intersection node? It looks like an optimisation
but the cross-crate identity rules depend on it being a load-bearing
invariant.

**Answer.** `mk_branch` performs four reductions, not just Bryant
(equal-children collapse) plus simplify-under-constraint. Two
additional reductions land semantically-equivalent shapes on the same
hash-consed handle:

3. **Redundant-positive-atom elimination.** When `if_out == False` (the
   branch encodes `atom AND if_in`), if every positive atom in `if_in`
   already implies `atom`, the outer `atom` is constraint-free and the
   branch reduces to `if_in`. `(integer()|float()) & 1..10` → `1..10`.
4. **Redundant-negative-atom elimination.** Symmetric dual: when
   `if_in == False` (the branch encodes `~atom AND if_out`), if every
   positive atom in `if_out` is disjoint from `atom`, `~atom` is vacuous
   and the branch reduces to `if_out`.

Both reductions are conservative -- only the pure `Branch{A, True,
rest}` chain shape is recognised; richer BDDs fall through to the
older simpler-rules path.

**Why this is a contract, not an optimisation.** `is_subtype` answered
`number() & 1..10 == 1..10` correctly *before* the fix (mutual
subtype), so semantics did not change. But `Type` identity did:
without these reductions, `bdd_and(union, leaf)` interned as a
multi-level Intersection node distinct from the leaf's own handle.
Every consumer doing a structural projection (`project_to_primed`,
pretty printers, eq-on-Type) saw the wrong shape and had to either
re-run `is_subtype` to recover or accept a precision loss. With the
reductions in place, structural identity matches operational identity
on this family of shapes -- and consumer code can drop its
compensating workarounds (a boundary bridge's `O(parts)` mutual-subtype
recovery in the Intersection arm was deleted on the back of this fix).

**Stability.** Any change to these reductions (adding more shapes,
relaxing the conservative chain check, deleting them) must run
`tests/canonicalisation.rs` and confirm the boundary-consumer
bridge recognisers still fire. The reductions
are tested under proptest-style enumeration (commutativity, cross-
kind union membership, disjoint same-kind union, foreign-kind-leg
variant); any new shape recognised should land with at least the
same coverage shape.

## Why does `NodeDownReason` omit OTP's `connection_setup_failed`?

OTP's `net_kernel` defines four `nodedown_reason` values:
`connection_setup_failed`, `connection_closed`, `net_tick_timeout`,
`send_net_tick_failed`. erly's `NodeDownReason` (`erly-erldist::
connection::NodeDownReason`) carries only the last three -- the
absence of `connection_setup_failed` is deliberate, not an oversight.

`connection_setup_failed` is what OTP fires when a connection that has
already sent `nodeup` to net_kernel later dies before completing
`setnode/2`. The window OTP cares about is "nodeup distributed, but
the dist controller never went live." Listeners distinguish it from
`connection_closed` to decide retry semantics: a setup-phase failure
might recover differently from a steady-state failure.

erly's API draws the line at a different point. The
`HandshakeEvent::HandshakeComplete` emission *is* erly's "nodeup"
equivalent: it is the unambiguous "this connection is now ready" signal
the consumer waits on. Before `HandshakeComplete`, every failure
surfaces as a typed handshake event (`Closed { reason: CloseReason::
ProtocolError(_) | AuthFailed | UnsupportedVersion | ...}`) carrying
the precise stage and cause -- richer information than OTP's coarse
`connection_setup_failed` atom. After `HandshakeComplete`, failures
route through `NodeDownReason`. There is no erly-side window
analogous to OTP's "nodeup-but-not-yet-setnode" gap, because erly
does not pre-announce: the consumer's first signal that a connection
exists *is* the readiness signal.

The new `WaitPending` event + `resolve_pending` method (the
up_pending acceptor's late-handshake coordination hook) further
sharpens this: the late-handshake phase OTP's `connection_setup_failed`
covers is exposed in erly at the handshake-event layer, where the
consumer can act on it with full typed context.

The asymmetry is structural, not a gap. A consumer building over
erly-erldist that wants OTP-faithful `nodedown_reason` semantics
distinguishes "handshake failed" from "established connection
went down" by event source (handshake events vs `DistEvent::Closed`)
rather than by a discriminator atom on a single shared event type.

Reference: OTP `net_kernel.erl` `nodedown_reason` definition.
The audit finding "erly-erldist: NodeDownReason missing
ConnectionSetupFailed variant" was reviewed and declined; the
full rationale is in this entry.

## Why does `(int -> int)` NOT count as a subtype of `fun((...) -> int)`?

`erly-types`'s function lattice (`AtomKind::Function`, `FunctionAny`,
`FunctionAnyArity`) follows Castagna's set-theoretic semantic
subtyping, matching dialyzer's encoding
`erl_types.erl::t_fun(Range) -> ?function(?any, Range)`. The Erlang
type `fun((...) -> R)` is modelled as the arrow `(any -> R)` at each
arity. Castagna subtyping is contravariant on the input and covariant
on the output (`A1 -> B1 <: A2 -> B2` iff `A2 <: A1` AND `B1 <: B2`),
so:

- `(int -> int) <: fun((...) -> int)` is **false**: the contravariant
  input check `any <: int` fails. A function declared `(int -> int)`
  is not in the all-accepting `(any -> int)` set.
- `fun((...) -> integer()) <: fun((...) -> any())` is **true**: range
  widens covariantly, both sides have `any` domain so the contravariant
  check is trivial.
- `Function(_, _) <: FunctionAny` is **true** (top of the function
  lattice).
- `FunctionAnyArity(_) <: FunctionAny` is **true**.
- `FunctionAnyArity(R1) <: FunctionAnyArity(R2)` iff `R1 <: R2`.

The audit finding that triggered the lattice variant
(an axis-1 audit finding: erly-spec-lower F-0002) implicitly wanted a
looser "OTP-spec-author intent" semantic: any concrete-arity function
whose return type matches `R` should fit `fun((...) -> R)`. That is
NOT the rule the lattice implements, because Castagna semantics are
the principled foundation that composes with intersection / negation /
emptiness checks consistently. Adopting "loose" semantics in the
lattice would break the algebraic laws the proptest campaign verifies
(reflexivity, distributivity, etc.).

Consumers that need OTP-spec-author intent (e.g. a signature-diff
analyzer deciding whether one spec is "compatible with" /
"weaker than" another) should implement that comparison ON TOP of the
lattice primitives:

```rust
fn fits_any_arity_spec(ctx: &TypeCtx, concrete: Type, spec: Type) -> bool {
    // Loose OTP-faithful: any concrete function with return-type ⊆ R
    // fits fun((...) -> R), regardless of contravariant-input.
    match ctx.kind(spec) {
        TypeKind::Atom(AtomKind::FunctionAnyArity(spec_range)) => match ctx.kind(concrete) {
            TypeKind::Atom(AtomKind::Function(_d, concrete_range)) =>
                ops::is_subtype(ctx, concrete_range, spec_range),
            _ => ops::is_subtype(ctx, concrete, spec),
        },
        _ => ops::is_subtype(ctx, concrete, spec),
    }
}
```

The seven `function_any_arity_*` tests in
`crates/erly-types/tests/algebra.rs` pin the Castagna semantics with
doc comments explaining the rule. The audit finding that
triggered this entry was reviewed and declined; the unlock
condition (a lattice variant for the loose semantic) has not
been met -- see rationale above.

## Why is `#[serde(deny_unknown_fields)]` applied to xtask oracle inputs but not workspace-wide?

xtask oracle `inputs.toml` deserialization (`crates/xtask/src/oracle/`)
applies `#[serde(deny_unknown_fields)]` because the inputs are
user-supplied scenario configuration: a typo'd field name silently
changes which test scenario the probe executes (e.g. `acceptr_cookie`
in place of `acceptor_cookie` converts a `handshake_bad_cookie`
scenario into a `handshake_ok` scenario, and the committed oracle
fixture would silently claim to test bad-cookie rejection while
containing a successful-handshake capture). The deny gate makes typos
loud and is the right call for any user-supplied config.

The same attribute is NOT applied to the `#[cfg_attr(feature =
"serde", derive(...))]` data-model derives across `erly-symbols`,
`erly-etf`, `erly-crashdump`, `erly-trace-events`, `erly-eprof`,
`erly-cprof`, `erly-cover`, `erly-msacc`,
a downstream crashdump-diff tool, a downstream crashdump-resolver tool, and others,
for two reasons:

1. **Zero current production deserializers.** A workspace grep for
   `serde_json::from_*` / `toml::from_*` / `serde::Deserializer` use
   outside xtask oracles finds nothing in production code. The
   serde derives on data-model types are forward-compat scaffolding;
   no consumer is parsing user-supplied JSON/TOML into them today.
   Adding `deny_unknown_fields` would be defensive layering for a
   hypothetical future consumer.

2. **Forward-compat over strict-deser for inspection round-trips.**
   When the consumers DO arrive, they will most plausibly be tools
   that dump erly data to JSON for inspection and read it back. In
   that flow, `deny_unknown_fields` would convert a tool-added
   sidecar field (e.g. a tool-internal `_seen_at` annotation) into a
   hard deserialization failure on the other side. Inspection-style
   workflows favour lenient deser; the type's structural fields are
   the contract.

The trigger to revisit: a consumer surfaces that takes user-supplied
config in the same shape as the oracle inputs.toml (typed against a
erly data-model type) and a typo'd field would silently change
behaviour. Then add the gate, either workspace-wide on that family or
at the consumer's adapter layer.

## Why does `erly-rpc-blocking`'s initial send failure look different from `erly-rpc-tokio`'s?

`BlockingClient::run_rpc` surfaces an initial `adapter.send()` failure
as the typed `Adapter` variant (`BlockingRpcError::Adapter(...)`).
`AsyncClient`'s `run_rpc` surfaces the same situation as `NodeDown`.
The two shapes are both correct and tested; this asymmetry is by
design.

**Answer.** The difference follows from where the send happens relative
to the caller's stack.

In the blocking client, `adapter.send()` runs inline on the caller's
thread before the RPC state machine parks waiting for a reply. A
broken-pipe or connection-reset failure is returned directly as the
typed transport error, preserving the full error identity. This is the
`resilience.md` preference: typed source is kept, not stringified or
collapsed.

In the async client, the send runs on the driver task, which is off
the caller's stack. A send failure there tears the connection down; the
driver signals this as a nodedown event, and the caller's `run_rpc`
future observes `NodeDown`. This matches OTP's `gen:call` model when
called with `[noconnect]`-mode semantics: a send failure collapses to
nodedown from the caller's perspective, and reconnection logic sits
outside the call itself. The typed transport error is not lost -- it
lands on the driver's `DistEvent::Closed` -- but it is not threaded
back to the individual call site.

A consumer driving reconnection on send failure should handle both
shapes: `BlockingRpcError::Adapter` on the blocking side and
`BlockingRpcError::NodeDown` (or `AsyncRpcError::NodeDown`) on the
async side. Both are covered by mock-adapter sequencing tests in their
respective crates.

## Why can `send_blocking` surface `Closed` where it once surfaced `PeerNotResponding`?

**Question.** `erly-erldist-blocking`'s `send_blocking` used to return the
specific `Err(PeerNotResponding)` when the peer died mid-send; it can now
return the coarser `Err(Closed)` for the same situation. Why the change?

**Answer.** `send_blocking`'s flush loop polls the connection while it
drains the write buffer. That poll previously discarded any inbound events
it surfaced -- a real bug: a `DistEvent::Message`/`Tick` arriving during a
blocking send was silently lost. The fix re-queues those poll events onto
the event queue so the caller's next `poll()` sees them. A consequence: when
the poll detects closure mid-send, the closure now flows through the normal
lifecycle path (a re-queued `DistEvent::Closed` carrying the `NodeDownReason`)
and `send_blocking` returns `Err(Closed)` after the lifecycle event is
queued, rather than synthesising the more specific `PeerNotResponding` at the
call site.

The precise cause is **not lost**: the re-queued `DistEvent::Closed` carries
the `NodeDownReason` (`NetTickTimeout` for the not-responding case), so a
consumer that reads the lifecycle stream still learns *why*. Surfacing the
coarse `Closed` at the `send_blocking` boundary while keeping the precise
reason on the lifecycle event is the deliberate trade-off: it preserves
inbound events (correctness) over a more specific synchronous return code
(diagnostic convenience that is still recoverable from the event stream).

## Killed-vs-Exit on the substrate seam (drivers intercept Killed)

The tokio node's `From<MailboxEvent> for SubstrateEvent` maps
`MailboxEvent::Killed { from, reason }` to `SubstrateEvent::Exit { from,
reason }`. The wire shape is faithful (OTP's kill signal is the same
`{'EXIT', From, Reason}` 3-tuple), but the two carry different semantics:
`SubstrateEvent::Exit` means "a process this host links to / traps
exited, and the host is alive," whereas a `Killed` mailbox means "this
host's own mailbox is dead -- it cannot keep running."

**Canonical rule.** Every convenience drive loop MUST intercept
`MailboxEvent::Killed` BEFORE the `From<MailboxEvent>` conversion: run the
host's `terminate` / teardown with the killed reason and stop the loop.
Consequently `SubstrateEvent::Exit`, as seen by any host callback, ALWAYS
means "a linked / trapped process exited; you are alive." A host's own
death is never surfaced as an `Exit`. The gen_server drivers
(`run_drive_loop`, blocking and tokio) establish the pattern
(`crates/erly-genserver-tokio/src/drive.rs`); the supervisor-host tokio
retrofit and every future host follow it.

Why a convention and not a type guarantee: `SubstrateEvent` has no "my
mailbox died" variant (the seam delivers events to a live host, by
construction), so `Killed` has no honest `SubstrateEvent` target -- it is
a terminal signal, not an event. If the interception convention ever
proves fragile (a host forgets it), the tightening is to make the
conversion a `TryFrom` / drop the `Killed` arm so the type system forces
each driver to handle the terminal case explicitly. Not done
pre-emptively: the interception is one line per driver and the rule is
uniform.

## Why isn't there an `erly-net-kernel-host` crate?

If every other peer-protocol responsibility has a host crate
(`erly-global-host`, `erly-pg-host`, `erly-erpc-host`, ...), why was
`erly-net-kernel-host-{blocking,tokio}` deleted instead of retrofitted onto
the `NodeSubstrate` seam?

**Answer.** The "host" had no abstraction to offer. Every host in the fleet
either owns a registered pid + mailbox (`pg-host`, `genserver`,
`supervisor-host`, `io-host`, `code-host`) or owns state queried per
operation against the substrate (`global-host`, `erpc-host`).
`net-kernel-host` did neither: it was a stateless
`filter_map(events, |e| match e { NodeEvent::NetKernelQuery { from, query }
=> Some(NetKernelEvent { from, kind: query.into() }) })` -- a 1:1 copy of
`NetKernelQueryKind` (which already lives in the node crate) into an
isomorphic enum with `from` glued on; the `from` field was already adjacent
in the `NodeEvent::NetKernelQuery { from, query }` variant. There was no
logic to share between the blocking and tokio sides; the tokio side was an
empty stub awaiting Mode B/C.

That hits the `shapeless-new-crates` non-goal (`CLAUDE.md`,
`docs/stewardship/scope-and-completeness.md`) head-on: a crate exists if it
*has* a clear shape and purpose; a placeholder that will get logic "later"
is precisely what scope-and-completeness rejects. Pre-1.0 with zero
workspace consumers, deletion was cheap.

The two real follow-up shapes documented in the deleted scope docs --
*custom reply generation* (the host registers as a `net_kernel` responder
so consumers generate non-default replies) and *`net_kernel:allowed/0`
policy enforcement* -- describe a host that **would** have real shape: it
owns reply state, intercepts the dispatch path before the node's
auto-reply, and chooses what to return. That crate earns its place when a
consumer needs it; build it then, on `NodeSubstrate` directly, sized to the
actual surface, not as scaffolding around an empty stub.

For observability today, consumers pattern-match
`NodeEvent::NetKernelQuery { from, query }` directly out of the node's
`poll` / `take_pending_events` stream -- the same shape a host's
`handle_node_events` would have produced, with no intermediate copy.

## Tokio host-bridge methods serialise through `node.substrate().await`

Every async method on a tokio host bridge that touches the substrate
(`whereis_name`, `register_name`, `send`, ...) acquires
`node.substrate().await -> NodeSubstrateGuard<'_>`, which is a
`tokio::sync::Mutex` guard on `NodeCore`. So N concurrent tasks calling
`whereis_name` (a pure read of the host's own registry) serialise through
the node lock. Why?

**Answer.** The `NodeSubstrate` seam (ADR 0034) is intentionally a
synchronous trait: every op (`send`, `spawn_local`, `is_process_alive`,
`is_local_pid`, ...) takes `&mut self` or `&self` on a single owner. On the
blocking node that ownership is direct (`impl NodeSubstrate for Node`); on
the tokio node it is a brief lock guard over an `Arc<Mutex<NodeCore>>` so
the synchronous trait composes with an async runtime. The trade-off the
seam takes:

- **Wins:** the same host code (`erly-pg-host-core`, `erly-global-host-core`,
  `erly-supervisor-host-core`, ...) runs unchanged across the blocking
  node, the tokio node, and any future BYO substrate . One
  implementation, three runtimes -- ADR 0034's stated payoff.
- **Trade:** the tokio node serialises through the mutex. For hosts whose
  per-call work is small (a hash-map read on the host's own state, two
  cheap substrate queries), wall-clock is dominated by lock-acquire +
  release, and N concurrent callers do not parallelise.

This is *seam shape*, not a host-bridge bug: the host's own registry is
not the contention point; the node-core mutex is. A finer-grained shape
(an `RwLock` for read-only ops, a per-host registry mutex separate from
the node mutex, a sharded node core) would parallelise reads at the cost
of seam complexity. None of those is justified by an observed
contention-on-read workload pre-1.0.

If a future consumer surfaces sustained read-heavy contention on a host's
registry, the right unlock is to split the host's pure-registry ops out of
the substrate-touching path (`whereis_name` could read its own `HashMap`
without `node.substrate()` at all -- the liveness check needs the substrate,
but a non-liveness-aware peek doesn't), so the slow path stays serialised
and the fast path doesn't. That is a future host-API tightening, not a
seam evolution.

## Why isn't `MockAdapter::with_lifecycle_script` a `MockAdapter` mode?

The harness's *Pending implementation* mode 5
(`docs/crates/erly-otp-harness.md`) reads as if the mode would emit
scripted `DistConnectionEvent`s on a `MockAdapter` schedule. The
implementation never landed because `DistConnectionEvent` lives at the
wrong tier for a `MockAdapter` mode.

`MockAdapter` implements `erly_erldist::Adapter` -- the sans-io tier
that emits `DistEvent` (handshake-decoded distribution messages, ticks,
bad frames, post-handshake close). `DistConnectionEvent` is a
`erly-erldist-blocking`-tier type emitted by
`DistConnection::lifecycle_events()` (a separate **pull** API, not
returned from `Adapter::poll`): `HandshakeBegin` / `HandshakeComplete`
/ `TickSent` / `TickReceived` / `BackpressureWarning` /
`BackpressureRecovered` / `PeerNotResponding` / `PeerClosed` / `Closed`.
The lifecycle stream is the connection's own observability layer, not
something the wire-level adapter sees.

Implementing the scripted-lifecycle test capability needs one of:

- A new `MockDistConnection` type alongside `MockAdapter` -- the
  harness owns both the sans-io adapter mock and the blocking
  connection-tier mock, each scoped to its own trait surface.
- A broader adapter abstraction the consumer uses behind a trait that
  covers both layers (probably wrong; it conflates concerns ADR 0017 /
  ADR 0029 deliberately split).

The first shape is the natural fit. Until the consumer-side test
pattern that needs scripted-lifecycle assertions materialises (currently
none -- the `erly-erldist-blocking` lifecycle tests use real
state-machine transitions), the mode stays deliberately unshipped. The
scope-doc entry stays in *Pending implementation* with this
abstraction-tier reason recorded.

## Why isn't `MockAdapter::with_panicking_handler` a `MockAdapter` mode?

The harness's *Pending implementation* mode 8 says the mode "runs the
consumer's event handler under `catch_unwind`, asserts the
`NodeEvent::HandlerPanicked` event fires, and verifies the node
continues running." That language puts the mode at the wrong layer of
the consumer stack.

`Adapter` has no consumer-event-handler concept. The Adapter emits
`DistEvent` from `poll`; the **consumer's own drive loop** dispatches
those events to whatever handler the consumer wires. The mock can't
"run the consumer's event handler under `catch_unwind`" because the
mock never sees the consumer's handler -- the consumer holds it.

`NodeEvent::HandlerPanicked` is emitted by `erly-node-blocking::Node`
when its own panic-catching event dispatch trips. That dispatch happens
above the Adapter, inside `Node::poll`. The natural place for the test
infrastructure is a `Node`-tier wrapper that wires a panicking handler
to a Node and asserts the `HandlerPanicked` event -- not an Adapter
mode.

If the mode is reshaped as a Node-tier helper (e.g.
`Node::with_panicking_handler(panic_at_event_n)` accessed via a
`#[cfg(test)]` constructor) it can land in `erly-node-blocking::tests`
or in a new `erly-node-blocking::test_support` module behind a feature
gate. The scope-doc entry stays in *Pending implementation* with this
layering observation recorded; reshaping is a Node-side design call,
not a harness call.

## Why isn't `MockAdapter::with_handshake_cert` a `MockAdapter` mode?

The harness's *Pending implementation* mode 7
(`docs/crates/erly-otp-harness.md`) reads as if the mode would drive a
consumer-supplied TLS cert verifier callback with a known certificate
chain so the verifier hook fires against controlled input.

The implementation cannot land as a `MockAdapter` mode because the
`ServerCertVerifier` / `ClientCertVerifier` traits live in
`erly-erldist-tls-blocking::config` and fire **inside the TLS
handshake** -- before the dist channel exists. `MockAdapter` implements
`erly_erldist::Adapter` -- the sans-io tier that operates
**post-handshake**, receiving already-decoded distribution messages,
ticks, bad frames, and close events. The two layers never meet at a
point where a `MockAdapter` mode could observe or drive the cert-
verifier hook.

Concretely: `DistConnection` in `erly-erldist-blocking` performs the
TLS handshake via rustls before the `DistConnection::poll` loop (and
therefore before any `Adapter::poll` call) begins. The verifier
callback runs inside the rustls handshake machinery, which does not
interact with the `Adapter` trait at all.

The right test scaffolding is a separate `MockCertVerifier` that
implements `ServerCertVerifier` / `ClientCertVerifier`, records which
cert chains were presented, and returns scripted results
(`CertificateVerificationResult::Valid` or a scripted error). This mock
lives at the TLS-tier, not the `Adapter` tier:

- In `erly-erldist-tls-blocking`'s own test module, verifying the
  handshake layer in isolation against a mock verifier, or
- In a future `erly-otp-harness::mock_tls` feature-gated module if
  the pattern proves useful across multiple TLS-consumer crates.

The scope-doc entry stays in *Pending implementation* with this
layering observation recorded; the eventual test scaffolding is a
TLS-tier verifier mock, not an `Adapter`-tier mode.

## Inbound Link to dead local pid sends EXIT(noproc)

Why does an inbound `DOP_LINK { from, to }` whose `to` pid is not alive
trigger an immediate `DOP_EXIT(noproc)` reply rather than silently
dropping the link or recording it anyway?

**Answer.** OTP is explicit: `dist.c:2244-2271` (the `DOP_LINK` handler
in `erts_net_message`). When `erts_proc_sig_send_link` fails because the
target process does not exist, OTP executes:

```c
code = erts_dsig_send_exit(&ctx, to, from, am_noproc);
```

The wire shape depends on what the connection negotiated:
`DOP_EXIT { from = dead_local_pid, to = remote_linker, reason = noproc }`
as a 4-tuple, or `DOP_PAYLOAD_EXIT` as a 3-tuple with the reason carried
as a payload when `DFLAG_EXIT_PAYLOAD` is in force -- which it is against
a stock peer, since it sits in OTP's default flag set. `erts_dsig_send_exit`
dispatches on the flag exactly as the rest of that family does. Both node
crates honour this on the noproc reply; the choice of shape is not
specific to this path. Recording nothing is also correct: an orphan link
entry for a dead pid would never fire (no process to exit) and would
leak memory. Silently dropping without the EXIT reply leaves the remote
linker in a permanently-linked state -- it waits for an EXIT that never
arrives, and any exit of the remote linker later propagates a spurious
EXIT to a pid that never existed, which OTP would then silently discard
as a no-op, but the asymmetry is a protocol-level lie.


## Why do tokio capability clients use AsyncClient + mpsc instead of `tokio::sync::Mutex<(Adapter, Rpc)>`?

The "obvious" tokio shape for a capability client (cprof / fprof / eprof
/ cover / cluster / sys etc.) is to hold `(Adapter, Rpc)` behind a
`tokio::sync::Mutex` so every async verb can lock, drive the RPC, and
unlock. This shape **does not work**: the `MutexGuard` gives you
`&mut (A, Rpc)`, not independent `&mut A` and `&mut Rpc`. Most underlying
helpers (`erly_rpc::send_msg`, `drive_pending`, `bootstrap_gleader_on_rpc`)
take both as separate `&mut` references; once you have a guard there is
no way to split the borrow without `unsafe`. The borrow-checker hazard
surfaced once on the original `erly-eprof-tokio` attempt and was
recorded as the "earlier attempt left borrow-checker errors" note in
the Wave-4 backlog.

**Pattern.** Use an `AsyncClient`-driver pair:

1. The CLIENT (e.g. `EprofTokioClient`) is a `Clone + Send + Sync`
   handle holding an mpsc command sender.
2. A separate `tokio::spawn`'d DRIVER task owns the adapter + Rpc by
   value (no guards, no shared references). It loops over the command
   receiver, executes each command (which can freely `&mut adapter` +
   `&mut rpc`), and replies via per-command `oneshot::channel`.
3. Verb methods on the client construct a `Command` enum variant, send
   it, and `.await` the oneshot reply.

Concrete exemplars:

- `crates/erly-cprof-tokio/src/client.rs` (the canonical implementation
  the four siblings copy from)
- `crates/erly-fprof-tokio/src/client.rs`
- `crates/erly-eprof-tokio/src/client.rs` -- specifically notes that
  `bootstrap_gleader_on_rpc(&mut A, &mut Rpc)` is the call that fights
  any `Mutex`-based shape.
- `crates/erly-cover-tokio/src/client.rs` (the most recent adoption)

The cost is one channel allocation + one task spawn per client; the
benefit is the borrow-checker rejects the failure mode at compile time.
For higher-level lifecycle clients (`cluster-tokio` ships its own
internal `Mutex<Inner<A>>`) the pattern differs because the cluster
codec returns triples that don't fit `AsyncClient`'s `RpcEnvelope`
shape; the four capability-tokio crates are the home of the mpsc
pattern.

## Why does `Node` have both `exit` and `exit_self`?

`Node::exit(to, reason)` models the regular OTP exit-signal-send
path: the substrate sends an exit signal to the target. A non-
trapping receiver with `reason == normal` silently ignores the
signal (`erts/emulator/beam/erl_proc_sig_queue.c:4758-4763`).
This is the default semantics for every exit signal arising from
`exit/2` between distinct processes, `exit/1`'s implicit-self
case, link-broken propagation, monitor-down translation, etc.

`Node::exit_self(self_pid, reason)` models OTP's `exit/2` BIF
self-suicide edge case: a process calling
`exit(self(), Reason)` while NOT trapping exits. Per the
"very old and *very strange* behaviour" comment in OTP at
`bif.c:1748-1763`:

```c
int exit2_suicide = (exit2
                     && c_p->common.id == id
                     && (reason == am_kill
                         || !(c_p->flags & F_TRAP_EXIT)));
erts_proc_sig_send_exit(&c_p->common, c_p->common.id, id,
                        reason, NIL, exit2_suicide, prio);
```

When the `exit2_suicide` clause fires, OTP sets the per-signal
`ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag
(`erl_proc_sig_queue.c:1808-1810`), and the receiver's normal-
ignore arm checks it: `if reason == normal && !(flags &
NORMAL_KILLS) -> ignore`. The flag means the caller is
*explicitly* asking to die with reason `normal`, so the receiver
honours that.

erly mirrors this distinction at the substrate seam:
- `Node::exit` -> internal `dispatch_exit_to_local(..,
  force_kill_on_normal: false)`. The non-trapping normal arm
  ignores.
- `Node::exit_self` -> internal `dispatch_exit_to_local(..,
  force_kill_on_normal: true)`. The non-trapping normal arm
  terminates.

The trap-exit arm runs BEFORE the normal-ignore arm in both OTP
and erly, so a trapping process always receives `{'EXIT', From,
normal}` regardless of which entry point was used. The
`exit_self` distinction matters only for non-trapping local pids
receiving `normal` reason.

This is per-exit-signal, not per-link. The flag does NOT model
`link/2 {priority, low}` or similar link-establishment options;
those are a separate (currently unmodeled) OTP feature.

## Why does `erly-cluster-{blocking,tokio}` alias `erly_net_kernel::NodeName` as `KernelNodeName`?

The cluster client surfaces two distinct types that both want to
be called `NodeName`:

- `erly_symbols::NodeName` -- the canonical workspace identity
  type, a validated `name@host` string. Returned by `nodes()`,
  `nodes_filtered()`, and accepted by `connect(&peer:
  &NodeName)`.
- `erly_net_kernel::NodeName` -- a sentinel enum
  (`Named(Atom) | Ignored`) that models the wire shape of
  `net_kernel:nodename/0`: a node may be running but have
  distribution explicitly disabled, in which case OTP returns the
  atom `ignored` rather than a name. Returned only by
  `peer_node_name()`.

A consumer using both methods needs both types in scope. The
sibling `-net-kernel-{blocking,tokio}` crates re-export
`erly_net_kernel::NodeName` as the unqualified `NodeName` because
they only surface one of the two -- the kernel sentinel. The
cluster crates touch both, so the unqualified slot has to be
chosen.

The cluster crates give the unqualified `NodeName` slot to
`erly_symbols::NodeName` (the canonical identity) and re-export
`erly_net_kernel::NodeName` as `KernelNodeName`. Rationale:

- The identity type is fundamental across the workspace; an
  unqualified `NodeName` matching it follows the principle of
  least surprise for anyone reading cluster-client code.
- The `Named|Ignored` sentinel is specific to a single
  net_kernel BIF and is rarely the type that flows through user
  code -- naming it explicitly at the touch site is the smaller
  cost.
- The divergence from the `-net-kernel-*` convention is local:
  the cluster crates are broader and have to disambiguate, the
  net-kernel crates do not. The cost is one clearly-named
  re-export per cluster crate; the benefit is that the canonical
  identity type does not need to be qualified at every use.

`Term` (the other dual-typed surface, from
`globally_registered_names` and `whereis_globally`) is re-exported
from `erly-etf` at the cluster crate root by the same logic --
the consumer should not have to add `erly-etf` as a direct dep
just to name the return type.

## Why does `FloatLit` distinguish `+0.0` and `-0.0`?

erly's `FloatLit` (`erly-types/src/kind.rs`) compares floats
bitwise via `to_bits()` for `PartialEq` and hashes via `to_bits()`
for `Hash`. Erlang's `=:=` treats `+0.0 == -0.0`, so the
distinction is BEAM-inconsistent on the surface.

The rationale is hash-cons correctness, not modelling. The
lattice's BDD unique-table requires `Eq + Hash` consistency: if
`PartialEq` collapsed `+0.0 == -0.0` while the hashes differed
(or vice versa), the unique-table would silently corrupt --
two semantically-equal values would land in distinct buckets, or
two semantically-distinct values would collide as one. The
lattice does not model `=:=`; it models set-membership, where
the canonical-bit-pattern distinction is the only invariant-safe
choice.

NaN is the symmetric case: the `Hash` impl canonicalises every
NaN bit pattern to a single representative, so `PartialEq`
returns true on any NaN-vs-NaN comparison. Same invariant,
opposite direction.

The trade-off is documented in-source at `kind.rs:24-29`. Audit
2026-06-10 (third pass) F-0005 flagged this as a "BEAM-faithful
violation"; declined with this rationale recorded for future
auditors. The decline is hard -- the invariant is not
evidence-gated.

## Why does `erly-fprof::call_push` always charge CNT, including on push-onto-empty-stack?

OTP's `trace_call_push` (`~/github/erlang/otp/lib/tools/src/fprof.erl`):

    trace_call_push(Table, Pid, Func, TS, Stack) ->
        case Stack of
            [] -> ok;
            [_ | _] -> trace_clock(Table, Pid, TS, Stack, #clocks.own)
        end,
        NewStack = [[{Func, TS}] | Stack],
        trace_clock(Table, Pid, 1, NewStack, #clocks.cnt),
        NewStack.

The `case Stack of [] -> ok` clause skips the OWN charge for the
displaced top when there is no displaced top (empty stack ->
nothing to displace). CNT is charged unconditionally after the
case, on `NewStack` -- the entry pushed gets credited regardless
of whether the prior stack was empty.

erly's `analysis.rs::call_push` matches this: OWN is charged
inside `call_push` only when `!stack.is_empty()`; the per-entry
`cnt += 1` runs unconditionally after the push. This is
faithful, not buggy.

Audit 2026-06-10 (third pass) F-0001 misread the OTP source --
read the `[] -> ok` clause as a CNT skip rather than an OWN
skip. Declined after OTP source verification. Recorded here so
the next auditor's grep hits this rationale before re-filing.

## Why does `erly-ei-print` render `RECORD_EXT` as `#Record{...}` when `ei` has no arm for it?

`ei_print_term` (`lib/erl_interface/src/misc/ei_printterm.c`) predates
the OTP-29 `RECORD_EXT` (67) native-record tag. Its `print_term` has
no `case` for it, so a native record falls through to `default:` and
returns `-1` -- `ei_print_term` would emit NOTHING and report failure.

`erly_etf::Term::NativeRecord` is a constructible variant, so
`erly-ei-print` must do *something* with it. Two options: mirror `ei`
(emit nothing, faithful but useless for a value that reached us), or
render the structural shape. The crate chooses a **documented additive
rendering** -- `#Record{Module:Name, field => value, ...}` -- because
the deliverable is useful output for a `Term` the formatter can walk,
and `erl_call` RPC results do not carry native records in practice
(this path is unreachable for real `erl_call` replies). This is the
ONE place `erly-ei-print`'s output is not an `ei` reproduction, and it
is flagged at the call site (`render.rs::write_native_record`), in the
scope-doc *Out of scope*, and here. If a consumer ever needs strict
`ei` `-1`-equivalent behaviour (decline to print) or `ei` itself grows
a `RECORD_EXT` arm, revisit. See `docs/crates/erly-ei-print.md`.

## Why does erly reject an `EXPORT_EXT` arity of 256 when OTP accepts it?

`erly_etf`'s `decode_export` rejects any arity outside `0..=255` with
`DecodeError::InvalidExportArity`. OTP does not: `external.c:5004-5010`
validates only `is_small(temp)` and `arity >= 0`, so a wire value of
256 -- or of 2^40 -- decodes fine and reaches
`erts_export_get_or_make_stub`. The only `MAX_ARG` bound anywhere in
the ETF decode path is at `external.c:6361`, and it bounds
`NEW_FUN_EXT`'s `num_free`, not export arity.

**Answer.** The cap is erly's own design constraint, not a
reproduction of OTP's. `Export::arity` is a `u8`, which matches the
`SMALL_INTEGER_EXT` (`0..=255`) that OTP's own encoder emits for this
field and matches the real BEAM limit on function arity (`MAX_ARG` is
255; there is no callable `fun M:F/256`). The alternative -- widening
the field to `i32` so the type can hold a value no BEAM function can
have -- buys nothing and pushes the question to every consumer.

Deliberately stricter than OTP, in the same register as the 32 MiB
compressed-payload cap documented a few lines away in
`docs/crates/erly-etf.md`. A decoder that fails loud on a value the VM
could not have produced is the resilience stance
(`docs/stewardship/resilience.md`); silently widening it would be the
coercion the same doc rules out. Recorded here because it was
previously visible only in a code comment in `decode.rs`, which is not
where someone asks "why did erly reject this?".

## Why does monitoring across an unconnected peer answer `noconnection` rather than connecting?

**Question.** `erlang:monitor(process, Pid)` for a pid on a node that
is reachable but not yet connected does not fail in OTP -- ERTS sets
the connection up and the monitor is established. erly answers
`noconnection` on the spot instead. Why not match OTP?

**What OTP does.** `monitor/2`'s `remote_process:` label calls
`erts_dsig_prepare` with `connect = 1`. Three outcomes matter:
`ERTS_DSIG_PREP_CONNECTED` and `ERTS_DSIG_PREP_PENDING` are both
success paths -- the second is a connection being set up right now, and
the monitor is inserted into the dist entry and sent. Only
`ERTS_DSIG_PREP_NOT_ALIVE` (distribution not started) and
`ERTS_DSIG_PREP_NOT_CONNECTED` (the setup failed) take the
`erts_monitor_set_dead_dist` +
`erts_proc_sig_send_monitor_down(..., am_noconnection)` arm.

**Answer.** erly's node does not connect on demand, anywhere. `send`
to a pid on an unconnected peer drops the message, `exit/2` drops the
signal, and `Node::connect` is the only thing that establishes a
connection. Within that model `noconnection` is the honest answer for
`monitor`, and it is the *only* operation where it matters: send and
exit are fire-and-forget in OTP too, so dropping them is
indistinguishable from the message being lost in transit. A monitor is
the one case where the caller is waiting for an answer, so doing
nothing silently is a hang rather than a dropped signal.

The alternative that was actually rejected is not "match OTP here" but
"record the monitor and send nothing", which is what the code did
before. That leaves a row nothing can ever fire -- `on_peer_disconnect`
is the only thing that turns a recorded remote monitor into
`noconnection`, and no disconnect arrives for a peer that never
connected -- while telling the caller it is monitoring. A false claim
of monitoring is worse than an immediate refusal.

The real divergence is therefore narrower than it looks: it is
`ERTS_DSIG_PREP_PENDING`, the case where OTP connects and erly does
not. Closing it means on-demand connect at the node level, which is a
node-wide design question (`send`, `link`, `exit/2` and named sends all
take the same path in OTP) and not something to bolt onto `monitor`
alone. Until then a caller that wants a remote monitor connects first,
which is the same discipline every other remote operation in
`erly-node-{blocking,tokio}` already requires.

A consequence worth knowing when reading tests: because the DOWN is
delivered into the watcher's mailbox synchronously and no row is
recorded, there is no window in which the monitor registry shows the
attempt. Evidence that a monitor was taken is the DOWN arriving, not a
registry count -- see `every_registration_takes_a_monitor` in
`erly-global-host-blocking`.
