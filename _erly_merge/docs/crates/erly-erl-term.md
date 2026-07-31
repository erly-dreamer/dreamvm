# erly-erl-term

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map; depends on `erly-symbols` for
`Atom` and `erly-etf` for the `Term` value type)

## What this crate is

A parser for Erlang term-source-text -- the subset of Erlang
source that OTP's `file:consult/1` accepts. Input is a slice
of source bytes (UTF-8 only; latin-1 deferred -- see Out of scope); output
is one or more `erly_etf::Term` values, the same value type
the rest of the erly ecosystem already speaks. The crate
decides nothing about what the terms *mean*; it surfaces the
canonical Erlang shape so callers (`erly-appup`,
`erly-relup`, `erly-release`, the anticipated
`erly-app-resource`) can hand the result to their existing
`from_term` entry points.

This is the foundation crate the phase-6 trio (erly-appup,
erly-relup, erly-release) named as the forcing function for
their deferred `from_source_bytes` paths. With four confirmed
callers (those three plus the anticipated `erly-app-
resource`), the scope is fully earned.

Reference: `lib/stdlib/src/erl_parse.yrl` (the canonical
grammar; `term` and `atomic` productions are the relevant
rules), `lib/stdlib/src/erl_scan.erl` (the canonical token
scanner), `lib/kernel/src/file.erl::consult/1` (the
end-to-end shape), `erts/preloaded/src/erlang.erl::list_to_atom/1`
and `binary_to_atom/2` for the atom acceptability rules. The
test fixtures committed with `erly-appup`, `erly-relup`, and
`erly-release` are the corpus this crate must successfully
parse.

This is a **format crate** in the ADR 0008 sense: it decodes a
canonical OTP-defined source format into `erly_etf::Term`
values, with format-decoder-equivalent bias risk. ADR 0008's
oracle discipline applies in full -- erly-erl-term ships its
own oracle.

## Scope

A single crate exposing primary `parse_terms` and `parse_term`
entry points, a typed `ParseError` carrying source positions,
and a thin pretty-printer that emits Erlang source from a
`Term` (for round-trip property tests; not the canonical
canonical form, since OTP doesn't have one for term-source
either).

### Entry points

```text
pub fn probe(bytes: &[u8]) -> bool;
pub fn parse_terms(bytes: &[u8]) -> Result<Vec<Term>, ParseError>;
pub fn parse_term(bytes: &[u8]) -> Result<Term, ParseError>;
```

`probe` returns `true` if `bytes` look like a `file:consult/1`-compatible
Erlang term source file: valid UTF-8 whose first non-whitespace character
(after skipping comments) is a legal term starter (`{`, `[`, `"`, `'`, a
digit, `$`, `<`, `-`, `#`, or a lowercase letter). This is a **weak
probe** -- callers must run it last, after all binary-format probes.
Never panics; no allocation. Per ADR 0018.

`parse_terms` is the general form: parses zero or more
period-terminated terms, ignoring inter-term whitespace and
comments. Returns a `Vec<Term>` in source order. This matches
the shape `file:consult/1` produces.

`parse_term` is the convenience for files containing exactly
one period-terminated term (the common case for `.appup`,
`.rel`, `.app`, single-term `.relup` files). It calls
`parse_terms` internally and rejects empty input or trailing
content with typed errors.

### Output shape

The output `Term` is `erly_etf::Term` -- the same value the
ETF decoder produces. No new term type. This is the key
decision: a single canonical term shape across
the workspace means callers do not need to convert between
"source-parsed terms" and "ETF-decoded terms" before passing
to `from_term`.

The `Term` variants this crate produces:

- `Term::Atom(Atom)` for unquoted and single-quoted atoms.
- `Term::SmallInteger(u8)` for integers in `0..=255`.
- `Term::Integer(i32)` for integers in `i32` range outside
  the small-integer range.
- `Term::BigInt(BigInt)` for integers outside `i32` range
  (positive and negative). Source integers are arbitrary
  precision, matching OTP (`erl_scan` calls `list_to_integer/1,2`
  and only fails on `system_limit`): magnitudes above `i128::MAX`
  parse into `BigInt`, not a fixed-width-overflow error.
- Underscore digit separators are accepted (and stripped) between
  digits in decimal, based, fraction, and exponent positions, per
  OTP's `erl_scan` (`1_000`, `16#dead_beef`, `1.0e1_0`). A `_`
  is consumed only when it sits between two valid digits.
- A number literal must end at a non-name character. `1_`,
  `1__0`, `12abc`, `1e`, `1@`, `16#f_` and `1.a` are rejected
  outright -- as `BadInteger` or `BadFloat` at the literal's own
  first column -- rather than split into a number plus a
  following token. This is `erl_scan`'s `when ?NAMECHAR(C)`
  clause in each of `scan_number`, `scan_based_num`,
  `scan_fraction` and `scan_based_fraction`; splitting instead
  would make `parse_terms(b"1.a.")` two terms where OTP has a
  scan error. `?NAMECHAR` is matched as ASCII-only, which is
  what OTP does in practice -- see `docs/upstream-issues.md`
  for why its Latin-1 half is unreachable.
- `Term::Float(EtfFloat)` for finite floats; non-finite
  literals (`inf`, `nan`) are not Erlang term syntax and
  surface as parse errors.
- Double-quoted strings ("hello") materialise as `Term::List`
  of `Term::SmallInteger` codepoints with a `Term::Nil` tail
  (the charlist form). The `erly-etf` encoder applies the
  STRING_EXT optimisation at encode time when every element
  fits in a byte and the list is shorter than 65535 entries.
  Source-level distinction between `"abc"` and
  `[$a, $b, $c]` is not preserved (both produce the same
  charlist shape) -- this matches OTP's `erl_parse:parse_term/1`
  semantics.
- `Term::List { elements, tail }` for `[...]` and `[... | tail]`
  proper and improper lists. Cons semantics are applied to a
  list-shaped tail, matching OTP's `erl_parse`: `[1, 2 | [3, 4]]`
  flattens to the proper list `[1, 2, 3, 4]`, and `[1 | [2 | 3]]`
  to the improper `[1, 2 | 3]`. An improper tail is therefore
  always a non-list term.
- `Term::Nil` for the empty list `[]`.
- `Term::Tuple(Vec<Term>)` for `{...}`.
- `Term::Map(Vec<(Term, Term)>)` for `#{key => value, ...}`
  maps. Map literals appear in `Apply.args` of appup
  instructions in principle; v0.1 accepts them but documents
  the map-key-ordering caveat (see Open questions).
- `Term::Binary(Vec<u8>)` for byte-aligned `<<...>>` binaries
  (`<<"text">>`, `<<"text"/utf8>>`, `<<1, 2, 3>>`, `<<255>>`,
  `<<300:16/little>>`, `<<-1:8/signed>>`, `<<65/utf16>>`).
- `Term::BitBinary(BitBinary)` for `<<...>>` whose total bit
  length is not a multiple of eight (`<<5:3>>`,
  `<<1:1, 0:1, 1:1>>`, `<<1, 2, 5:3>>`). The bits pack
  most-significant-first, so the final byte carries its
  significant bits in the top positions -- exactly the
  `BitBinary` shape. See the binary-segment coverage note below.

The ETF variants this crate does **not** produce:

- `Term::Reference`, `Term::Pid`, `Term::Port`,
  `Term::ExternalFun`, `Term::NewFun`, `Term::Export` --
  runtime-only or non-source-form values. A caller
  encountering these in a real `.appup` or `.rel` would be a
  build-pipeline bug or a synthetic input outside
  `file:consult/1`'s acceptable surface.

Both `"hello"` (double-quoted charlist) and `[$h, $e, $l, $l, $o]`
(explicit list-of-integer form) decode as a proper list of
`Term::SmallInteger` values with a `Nil` tail, matching how OTP's
`erl_parse:parse_term/1` represents each form.

**No trailing commas.** OTP's grammar has no trailing-comma
production for any bracketed form. In `erl_parse.yrl`: tuples are
`'{' '}' | '{' exprs '}'` over `exprs -> expr | expr ',' exprs`;
lists are `'[' ']' | '[' expr tail` over `tail -> ']' | '|' expr
']' | ',' expr tail`; binaries are `bin_elements -> bin_element |
bin_element ',' bin_elements`; maps are `map_fields -> map_field
| map_field ',' map_fields`. Every recursive arm puts a mandatory
element after the comma. So `{a,}`, `<<1,>>`, `[1,]` and `#{a=>1,}` are
all syntax errors here, exactly as `erl_parse:parse_term/1`
answers them. The empty forms `{}`, `<<>>`, `[]` and `#{}` are
accepted -- those are separate productions, not a comma-list of
length zero.

The trailing-comma over-acceptance this crate shipped for a while
was not introduced by the move from a recursive parser to the heap
frame stack: the recursive `parse_tuple` accepted `{a,}` too. The
conversion changed only which arm reports the error. Worth stating
because the fix landed after the conversion, and a reader working
backwards from the fix would otherwise read it as a conversion
regression and go looking for siblings that do not exist.

### `ParseError`

```text
pub struct ParseError {
    pub line: u32,
    pub col: u32,
    pub kind: ParseErrorKind,
}

pub enum ParseErrorKind {
    EmptyInput,
    UnexpectedEndOfInput { expected: &'static str },
    UnexpectedToken { expected: &'static str, found: String },
    UnterminatedString,
    UnterminatedAtom,
    UnterminatedBinary,
    BadCharEscape { detail: String },
    BadStringEscape { detail: String },
    BadAtomEscape { detail: String },
    BadInteger { detail: String },
    BadFloat { detail: String },
    BadBinarySegment { detail: String },
    BinarySegmentTooLarge { bits: u128, limit: usize },  // per-segment output bound
    BadMapKeyDuplicate { detail: String },  // strict for v0.1; see Deferred
    AtomTooLong { detail: String },         // OTP's 255-character cap (per erts/emulator/beam/atom.h::MAX_ATOM_CHARACTERS; erlang:atom_length/1 returns the character length, not byte length)
    UnsupportedSyntax { shape: &'static str },  // records, variables, expressions
    TrailingContent,                // for parse_term only
    InvalidUtf8 { detail: String },
    AdjacentStringLiterals,         // erl_scan rejects "abc""def" (no whitespace)
    IllegalCharacter { codepoint: u32 }, // raw char not a valid Unicode scalar
}
```

Errors carry source position. This is the first crate in the
appup/relup/release chain that sees source text, so it is the
first to surface meaningful line / col positions. The `line`
counter starts at 1; `col` starts at 1. The position is always
the *first* character of the offending token, never the one past
its end, which is also the convention `erl_parse` reports under
(`first_location/1`).

`UnsupportedSyntax` covers the documented `file:consult/1`
boundary: records (`#name{}`), variables (`_X`, `Var`),
expressions (`1 + 2`), function calls. These are
syntactically valid Erlang but not term-source; a parser that
silently accepts them would mask caller bugs.

`BinarySegmentTooLarge` fires when one binary segment's effective
bit length (`Size * Unit`) exceeds **one megabit** -- 128 KiB of
output. `<<Value:Size/unit:Unit>>` names its own output size in
source, so without a bound a short literal buys an arbitrarily large
binary: `<<1:100000000>>` is eighteen bytes of source and 12.5 MB of
output, and `<<1:99999999999999999>>` is twenty-three bytes and
aborts the process on the allocation. `bits` is a `u128` so that a
request large enough to overflow a `usize` product still reports the
figure the source asked for; it is the same failure, not a different
one, and used to arrive as the vaguer `BadBinarySegment`.

The cap is a hard cap as a correctness bound, in the
`docs/stewardship/resilience.md` sense -- not a security limit and
not a performance target. It is deliberately stricter than OTP,
which grows the binary until the VM runs out of heap; `erly-etf`'s
32 MiB compressed-payload cap is the sibling divergence, made for
the same reason. This crate's consumers (`erly-config`,
`erly-appup`, `erly-app-resource`, `erly-project-lock`,
`erly-relup`, `erly-release`) parse files that arrive alongside
third-party code, so the parser sits on a supply-chain trust
boundary. One megabit is far beyond any binary literal in a `.app`,
`.appup`, `.rel`, `sys.config`, or `rebar.lock`; a payload that size
is written as a string literal, whose output is bounded by the
source length rather than by a number the source chose. Reaching it
means something upstream has gone wrong.

The bound is per segment, so a literal with many segments can still
produce output proportional to its own source length -- which is the
property the cap restores. Unbounded, the ratio was not finite.

`BadMapKeyDuplicate` fires when a `#{...}` literal contains
the same key twice. Per `erl_parse:parse_term/1`'s behaviour,
duplicate keys are accepted at parse time and the last value
wins. v0.1 surfaces them as a typed error, matching the
conservative "don't paper over a foot-gun" stance the rest
of erly takes; the lenient mode is deferred (see Out of scope,
Deferred).

### Pretty-printer

```text
pub fn print_term(term: &Term) -> String;
pub fn print_terms(terms: &[Term]) -> String;
```

Output is source-level Erlang. ASCII; no smart quotes, no
em-dashes. Atoms quoted per the canonical
`erly_symbols::push_atom_name` helper (ADR 0004 -- the same
helper `erly-erl-ast`, `erly-spec`, and `erly-appup` use,
mirroring `erl_scan`'s reserved-keyword set and ASCII bare-atom
rules). Lists of small-integer printable characters print as
charlist strings (`"hello"`) for round-trip with OTP's reader.

The pretty-printer is **not** the canonical OTP shape -- OTP
has no canonical term-printer for the source form (`io:format`
emits a slightly different shape than `erl_pp`). Our printer's
contract is `parse_term(print_term(t)) == Ok(t)` for any
parser-producible `t`; byte-for-byte equality with any OTP
printer is not the bar.

## Out of scope

### Out of domain

- **Erlang expressions.** Parsing `1 + 2`, `case ... of`,
  function calls, and the full statement-level surface is not
  in scope. That's `erly-erl-source` (anticipated, layer 2)
  if a caller ever wants it. We parse only the term-source
  subset that `file:consult/1` accepts.
- **Records.** `#name{f1 = 1}` is part of the `erl_parse`
  grammar but requires `-record(...)` definitions to lift
  into a tuple. `file:consult/1` does not accept them; this
  crate surfaces them as `UnsupportedSyntax`. A future
  `erly-erl-source` (with preprocessor support) is the right
  home if needed.
- **Variables.** `_Foo`, `Var`. Term values do not contain
  variables. `UnsupportedSyntax`.
- **Macros.** `?MODULE`, `?LINE`, custom macros. Same -- term
  source has no macro phase.
- **Charlist heuristics on lists of integers.** A list
  `[97, 98, 99]` does not collapse to `Term::String("abc")`
  on parse. The user-typed `"abc"` form does. Symmetric
  asymmetry: source distinguishes the two; the AST preserves
  the distinction. The pretty-printer chooses the
  charlist-string form for any all-printable-byte list to
  produce shorter readable output.
- **Comment-preserving CST.** The output type is
  `erly_etf::Term`, which has no slot for comments. Preserving
  them requires a separate CST variant tree, which is a
  different data structure (and likely a different crate,
  `erly-erl-source`-shaped) rather than a mode of this crate.
  Comments are stripped at v0.1; round-trip property is
  structural, not textual.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
  A `erly-erl-term-salsa` adapter is a focused sibling crate
  that needs its own scope doc before it ships, not a surface
  this crate grows.

### Binary-segment coverage

The full `<<...>>` segment-specifier surface is supported,
following OTP's `eval_bits:expr_grp/3` construction semantics
(the evaluator `erl_parse:parse_term/1` runs over a binary
literal):

- **Types**: `integer` (default), `float`, `binary` / `bytes`,
  `bitstring` / `bits`, `utf8`, `utf16`, `utf32`.
- **Signedness**: `signed` / `unsigned`. Accepted and validated;
  it does not change the constructed bytes, because a literal
  value is emitted as its two's-complement bit pattern regardless
  (`<<-1:8>>` and `<<-1:8/signed>>` both give `0xFF`). Sign only
  affects a *pattern* (extraction), which this construction parser
  never does.
- **Endianness**: `big` (default), `little`, `native`. `native`
  resolves to the host byte order at compile time
  (`cfg!(target_endian)`), mirroring how the BEAM resolves
  `native` when it compiles a `<<...>>` literal; on the crate's
  little-endian build targets `native` == `little`.
- **Unit**: `unit:N` (1..=256). Effective segment bit-size is
  `Size * unit`. A `unit` with no explicit size is rejected for
  integer / float segments, matching OTP `erl_bits.erl`
  `check_unit`.
- **Non-byte-aligned sizes**: `<<5:3>>`, `<<1:1, 0:1, 1:1>>`, and
  any total that is not a multiple of eight produce a
  `Term::BitBinary`. `erly_etf::Term::BitBinary(BitBinary)`
  already models sub-byte trailing bits -- the earlier v0.1
  deferral reason ("would need a new `Term::Bitstring` variant")
  was wrong on the facts.

One corner is deferred: `little` / `native` endianness combined
with a size that is greater than eight bits and not a multiple
of eight (`<<300:12/little>>`). OTP's `erts_bs_put_integer_le`
bit-weaving for that shape is well-defined but exotic and does
not appear in `file:consult/1` term text; it surfaces a typed
`BadBinarySegment` rather than a guessed byte layout. Big-endian
sub-byte segments of any size, and byte-multiple little / native
segments, are fully supported.

### Deferred (with engineering reason)

- **`little` / `native` endianness with a non-byte-multiple size
  greater than eight bits.** Tool-builder test:
  `parse_term(b"<<300:12/little>>")` succeeds. Engineering
  reason: OTP `erts_bs_put_integer_le`'s `restore_and_shift`
  weaving for this shape (a partial byte, then complete bytes,
  then a final partial byte, all reversed) is well-defined but
  effectively never appears in term text. Implementing it means
  reproducing that bit-twiddling exactly and differential-testing
  it; without a real fixture that needs it, surfacing a typed
  `BadBinarySegment` is the honest choice over a guessed layout.
  Every other endianness/size combination is supported.

- **Lenient duplicate-map-keys mode.** Tool-builder test:
  `parse_term(b"#{a => 1, a => 2}")` succeeds, last value
  wins (matching OTP's `erl_parse:parse_term/1`). Engineering
  reason: making the parser permissive by default papers over
  a foot-gun callers should know about. v0.1 surfaces
  duplicate keys as a typed error; a `parse_terms_lenient`
  variant is a focused addition once a caller shows that OTP-
  parity parse semantics matter for their pipeline.
- **Property-tested pretty-printer round trip with
  `Term::Map`.** Tool-builder test: a generated map round-trips
  through print + parse cleanly. Engineering reason: map-key
  iteration order through the parser-print-parse cycle is
  deterministic in our representation (`Vec<(Term, Term)>`
  in insertion order) but the map-equality semantics of
  `Term` is order-sensitive at v0.1. The proptest excludes
  `Term::Map` from the round-trip generator and covers maps
  via per-shape unit tests until the Term-map equality
  semantics question is settled (Open question 1).
- **Latin-1 source bytes.** Tool-builder test: a `.appup`
  file written by an old build pipeline using ISO-8859-1
  encoding. Engineering reason: Erlang's `file:consult/1`
  accepts latin-1 by default but reads UTF-8 with a
  `%% coding: utf-8` directive at the top. Modern tooling
  (rebar3, Mix) emits UTF-8. v0.1 accepts UTF-8 only and
  surfaces non-UTF-8 input as `InvalidUtf8`. Latin-1 mode
  needs a committed real-world fixture the oracle can
  differential-test against; without one the decoder shape
  is unverified. Deferred until a caller surfaces a fixture
  the UTF-8-only path rejects.

## Definition of done for v0.1

- `parse_terms` and `parse_term` implemented; total over the
  documented term-source surface (atoms, integers, floats,
  strings, chars, binaries, tuples, lists, maps, comments
  stripped).
- All `ParseErrorKind` variants reachable; each has a unit
  test triggering it on a constructed input.
- Round-trip property test: for every parser-producible `Term`
  excluding `Term::Map` (Open Q), `parse_term(print_term(t))
  == Ok(t)`.
- Real-fixture corpus: at minimum the existing committed
  fixtures from `erly-appup`, `erly-relup`, `erly-release`
  (their `.appup` / `.relup` / `.rel` source files) parse
  successfully and produce term values that match the ETF
  blobs the existing probe escripts emit. This is the
  primary correctness gate -- the foundation crate must
  successfully parse what its three callers' tests produce.
- Differential oracle (ADR 0008): probe escript runs
  `erl_parse:parse_term/1` over a curated input set and emits
  the resulting terms as ETF; our parser's output, encoded back
  via `erly-etf`, must match byte-for-byte (or
  structurally, with map-ordering carve-out -- see Open Q).
  The same corpus carries sources OTP *rejects*, and our parser
  must reject each at the position OTP reports.
  Inputs cover: every syntactic construct, every escape
  sequence, every base-prefixed integer (including non-hex
  bases: binary `2#`, octal `8#`, base-36 `36#`), underscore
  digit separators (decimal, based, exponent), arbitrary-
  precision integers above `i128::MAX`, prefix `+` and `-`
  operators (the latter both eager and whitespace-separated),
  adjacent string-literal concatenation, complex improper-list
  tails (`[1, 2 | [3, 4]]`), and binary segments of every
  documented type specifier: integer (default and explicit
  sizes, big / little / native, signed, `unit:N`), float
  (default and explicit sizes, big / little / native; the 16-bit
  width is IEEE 754 half-precision / binary16, matching OTP's
  `f32_to_f16`, not a numeric truncation of the value), utf8 /
  utf16 / utf32 (both endiannesses, including surrogate pairs),
  and non-byte-aligned sizes that produce `BitBinary`
  (`<<5:3>>`, `<<1:1, 0:1, 1:1>>`, `<<300:12>>`). Only
  little / native endianness with a non-byte-multiple size
  greater than eight bits is deferred per the Deferred section.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.
- Sweep across `erly-appup`, `erly-relup`, `erly-release`
  adds `from_source_bytes` entry points that compose
  `erly_erl_term::parse_term` with each crate's existing
  `from_term`. The sweep lands as a separate follow-up commit
  (not part of `erly-erl-term` v0.1 itself), with the three
  crates' scope docs flipped from "from_term-only at v0.1"
  to documented `from_source_bytes` support.

## Trust model

Inputs are user-supplied source bytes. Format-crate trust
model applies: caps fail clean on malformed input but are not
tuned to defeat attackers. Same-access caveat applies: a user
parsing their own `.appup` files -- though the consuming crates
also read `sys.config` and `rebar.lock`, which arrive alongside
third-party code, so the parser's bounds carry more weight than
the same-access framing alone suggests. The allocation bound that
matters is binary-segment output, capped at one megabit
(`BinarySegmentTooLarge`): it is the one place where the source
names its own output size rather than paying for it in input
length. The cap leaves a bounded residual amplification, which is
the property it exists to establish, not to eliminate: the shortest
source for a maximum-size segment is `1:1048576,` -- ten bytes for
131072 bytes of output, about 13,000x. `BitBuf` bounds no
whole-literal total, so a one-megabyte source of those segments
still yields roughly 13 GB. Finite and bounded by input length,
which unbounded amplification was not.

Nesting depth is deliberately **not** a bound here. OTP's
`erl_parse` is a yecc parser whose stack lives on the process heap
and accepts nesting to the limit of memory, so a fixed nesting limit
would reject term text OTP produces -- `docs/stewardship/resilience.md`,
"Input depth uses heap worklists too -- never a depth cap". The
parser holds open compound terms on its own heap frame stack for
exactly that reason. Source positions in errors
trust the byte stream is consistent with the line / col
counter (no terminal escape sequences, no exotic UTF-8 BOMs
that would shift offsets); both are validated at the parser
boundary.

## Performance budget

- Workload: per-file. Real `.appup` files are tens to
  hundreds of bytes; `.rel` files are similar. Edge case is
  a long boot script `.script` (kilobytes), but the
  bootscript path is deferred -- see `erly-release` Out of
  scope. v0.1 workload is small files.
- Budget: under 500 microseconds per typical `.appup` /
  `.rel` file on a warm cache. Tokenizer is a single linear
  pass over the borrowed UTF-8 source without materializing a
  whole-input character vector; parser is a single walk over
  tokens that parks open compound terms on a heap frame stack
  rather than on the native call stack, so nesting is bounded by
  memory rather than by a constant. Both are `O(n)` in input size. Map duplicate
  detection retains fingerprints while exact equality reads keys
  from the eventual pair vector, avoiding a temporary deep clone
  of every map key. Token payloads remain borrowed through atom,
  number, and binary-segment conversion; adjacent strings allocate
  a merge buffer only when concatenation is required. Integer parsing
  accumulates signed `i128` values directly and allocates `NumBigInt`
  only after validated overflow. Numeric printing writes directly into
  the result buffer without per-value temporary strings. Compound
  printing uses an explicit heap worklist, so native stack use does not
  grow with term depth.
- Benchmarks: deferred at v0.1. The crate is not in any
  hot loop; callers parse one source file per artefact per
  analysis pass. If a future incremental analyzer or LSP-
  shaped caller surfaces a perf concern, reconsider.

## Test strategy

- **Unit tests.** Per-syntactic-construct tests exercising
  every documented surface: atoms (quoted and unquoted, with
  every escape variant); integers (each base, each sign);
  floats; strings (each escape); chars; binaries (each
  segment shape); tuples (zero through several elements);
  lists (proper, improper, nested); maps. Per-error-variant
  tests: each `ParseErrorKind` reachable via a constructed
  malformed input. Trailing commas get their own group:
  `{a,}`, `{a,b,}`, a nested `{a,{b,}}`, `<<1,>>`, `[1,]` and
  `#{a=>1,}` must all fail, and the empty / no-comma forms must
  still parse. The `print_term` -> `parse_term` property test
  cannot reach these -- a printer-driven round trip only ever
  generates syntax the printer emits, and the printer emits no
  trailing comma -- so the over-acceptance is a class that needs
  oracle-backed negative tests -- see the differential-oracle
  bullet below, which is where they live.
- **Real-fixture round-trip.** `tests/realfixture.rs`
  (2 tests). Decode every committed `.appup` / `.relup` /
  `.rel` fixture from the three caller crates; assert the
  resulting `Term` matches the ETF blob the existing probe
  escripts produce.
- **Differential oracle.** `cargo xtask gen-erl-term-oracle`
  runs an Erlang escript that calls `erl_parse:parse_term/1`
  on a curated input set, encodes the resulting terms via
  `term_to_binary/1`, and emits a TOML fixture mapping
  source-text inputs to expected ETF outputs. Our parser
  reads the source, runs `erly_etf::encode_term` on the
  result, and asserts byte-equality. Map-keyed entries get a
  structural-equality variant since map iteration order is
  not preserved by ETF encoders.

  The oracle carries **both** directions. `inputs.toml` has two
  arrays: `[[input]]` for sources OTP accepts and `[[reject]]`
  for sources it refuses, and every generated entry carries an
  `outcome` field so a missing expectation can never be read as
  "accepted." Neither declaration is trusted -- generation fails
  if OTP disagrees with the array an entry was filed under, so a
  corpus entry cannot drift between categories unnoticed.
  Rejection entries record OTP's own error line and column, and
  the test asserts our parser refuses the source at the same
  position; the `reason` text is recorded for the reader but not
  asserted, since our diagnostics are our own wording.

  Each rejection entry also declares, and records, which of
  `parse_term/1`'s three failure paths OTP takes for it:
  `syntax` (yecc refused the token stream), `bad_term` (yecc
  parsed an expression and `normalise/1` refused it, so OTP
  reports `first_location(Expr)`), or `scan` (`erl_scan` refused
  first). The path is most of what decides whether the two
  implementations blame the same character, so generation fails
  if OTP takes a path the entry did not declare -- which keeps a
  corpus entry from drifting out of the asserted class silently
  when an OTP release moves where a diagnostic is raised.

  The rejection corpus covers trailing commas (`{a,}`, `{a,b,}`,
  `{a,{b,}}`, `<<1,>>`, `<<1,2,>>`, `[1,]`, `#{a=>1,}`), doubled
  and leading commas, truncated input in all four bracketed
  forms, missing separators, malformed improper-list and map
  entries, trailing junk after a complete term, and number
  literals that run into a name character (`1_`, `12abc`, `1e`,
  `16#f_`, `1.0abc`, `1.a`, plus `-1_` and `{a,1_}` to pin that
  the blamed column is the literal's own) -- alongside
  the empty and single-element forms (`{}`, `{ok}`, `<<>>`, `[]`,
  `#{}`, `[1|2]`) under `[[input]]`, so a fix here cannot
  over-correct into rejecting valid syntax.

  It is limited to sources where OTP and erly blame the same
  character. Three shapes stay in unit tests instead, each for a
  stated reason rather than for convenience, and each with a
  kind-asserting test under "The oracle's excluded shapes" in
  `tests/unit_errors.rs`: `bad term` over a *compound* expression
  (`1 + 2`, `foo()`, `#{a := 1}`), which OTP locates at the start
  of the whole expression because it only refuses it after
  parsing; `erl_scan` failures over a *quoted literal* (`"abc`,
  `'abc`), where OTP's location convention points past the
  opening delimiter and ours at it; and the handful of inputs
  where both parsers report a syntax error but stop at different
  tokens (`a,` is the counterexample). The boundaries are the
  narrow ones: a bare variable is a `bad term` whose expression
  *is* the offending token, and the based-number scanner reports
  at the token's own column, so `A` / `Foo` / `_` / `16#g` /
  `37#z` are all in the asserted corpus rather than excluded.
  `crates/xtask/oracles/erl-term/inputs.toml` states this rule at
  the top of the file.

  One shape the oracle structurally cannot reach: true
  end-of-input mid-term. The probe protocol appends the
  terminating `.` on both sides, so the token stream always has
  one more token and the failure surfaces as `UnexpectedToken`.
  Truncated input -- a `sys.config` cut off by a failed write --
  is only reachable from Rust, so its error position is pinned by
  unit test in `tests/unit_errors.rs`.
- **Property tests.** `proptest` generator over `Term` values
  excluding `Term::Map`; assert `parse_term(print_term(t))`
  produces a structurally-equal `Term`. Map round-trip via
  per-shape unit tests.
- **ADR 0018 probe tests.** `tests/probe.rs` (30 tests):
  positive cases for each term form accepted by the parser
  (bare atom, quoted atom, integer, float, tuple, list,
  binary, multi-term file); negative cases for 22 binary
  formats confirming probe returns false and does not
  conflict with other binary-format probes. Callers must
  run this probe last, after all binary-format probes, per
  the ADR 0018 contract.
- **No fuzz target at v0.1.** A targeted fuzz harness over
  the parser surface is the right next step once the corpus
  stabilises (likely a follow-on release). The xtask
  oracle inputs are the high-signal seed corpus when fuzz
  lands.

## Runtime stance

Sans-io per ADR 0002. Pure data + tokenizer + parser +
pretty-printer. `Send + Sync + 'static` at the public surface.
Std-only plus `erly-symbols` and `erly-etf`. No `unsafe`,
no panics on user input; `unwrap` permitted only on values
bounds-checked by a preceding guard (peek/match/length-check).

## Open questions

1. **Map-key equality and ordering.** OTP's `Term::Map`
   semantics are order-insensitive (two maps with the same
   keys / values are equal regardless of insertion order)
   but `erly-etf::Term::Map` is `Vec<(Term, Term)>` --
   order-preserving. Our parser preserves source order. The
   property-test round-trip excludes maps until the
   workspace settles on a canonical map-equality semantics
   for `Term`. Track in plan.md *Open questions*; revisit
   when `erly-etf` surfaces a forcing function (likely a
   second caller of `Term::Map` beyond erly-erl-term).
2. **Long-string handling.** The parser always emits
   `Term::List`-of-`Term::SmallInteger` for double-quoted
   strings, regardless of length. The `erly-etf` encoder
   may optimize to `STRING_EXT` at encode time for lists
   whose elements are all bytes and whose length fits within
   65,535. The boundary behaviour (parser always List;
   encoder sometimes STRING_EXT) should be documented with
   a test asserting the parser-side invariant.

## Notes on design choices

Three design decisions:

- **Output is `erly_etf::Term`, not a parallel
  `SourceTerm`.** ADR 0004 is non-negotiable: identity types
  live once. `erly-etf::Term` is the canonical Erlang term
  shape across the workspace; reusing it for source-parsed
  terms means `erly-appup`'s `from_term`, etc. just compose.
  A parallel `SourceTerm` would force every caller to
  convert -- pure waste.
- **Source positions in errors, but not in Terms.** Errors
  carry `line` / `col` because they are the caller-visible
  diagnostic surface. Successful `Term` values have no source
  positions because `erly-etf::Term` has no `Anno` field --
  that's a recurring decision back through ADR 0004 and the
  by-design entry on Anno asymmetry. Adding source positions
  to terms would require either a wrapper (pure waste, every
  caller pays for what most don't use) or a parallel
  `Term` shape (rejected per ADR 0004). v0.1 keeps positions
  in errors only; callers wanting positional diagnostics
  for *valid* terms re-tokenise the input themselves.
- **Format-crate, not view-crate.** ADR 0008's oracle
  discipline applies in full per ADR 0010's criterion: this
  crate decodes a canonical OTP format (the
  `file:consult/1`-acceptable subset of Erlang source) with
  format-decoder-equivalent bias risk. Dispatch across atom-
  vs-quoted-atom-vs-string-vs-binary-vs-...; arity validation
  on tuple shapes; default behaviour on omitted clauses. The
  The oracle is essential.
