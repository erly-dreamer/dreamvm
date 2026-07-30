# erly-ei-print

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map; depends on `erly-symbols` for
`Pid` / `Port` / `Ref` and `erly-etf` for the `Term` value type --
same-layer DAG per ADR 0009, sibling to `erly-ei-term`)

## What this crate is

A formatter for the **`ei_print_term` text rendering** -- the exact
text OTP's `erl_call` command-line tool prints for an RPC RESULT
term. Input is one `erly_etf::Term` value; output is a `String` (or
into any `fmt::Write` sink) carrying the precise bytes `erl_call`
emits via `ei_print_term(stdout, reply.buff, &i)`. The crate decides
nothing about what the term *means*; it reproduces, arm for arm, the
text `ei`'s own formatter produces.

This is the **inverse direction** of `erly-ei-term` (which parses
`erl_call`'s `-a 'Mod Fun Args'` argument into a `Term`). Together the
pair is the input and output halves of a drop-in `erl_call`-compatible
CLI: `erly-ei-term` builds the term to ship; `erly-ei-print` prints
the term that comes back.

`ei_print_term` is **not** OTP's shell printer (`io_lib:print` /
`~p`). It is `ei`'s own poorer, quirkier formatter with several
deliberate divergences that `erl_call` fidelity requires reproducing,
not "improving":

- Floats render through C `printf("%f")` -- always six fractional
  digits (`1.0` -> `1.000000`), never the shortest round-trip form.
- Binaries print as `#Bin<1,2,3>` (decimal bytes), not `<<1,2,3>>`,
  truncated past 30 bytes with a trailing `,...`.
- Bitstrings print as `#Bits<...>` with the trailing partial byte
  rendered `value:bits`.
- Pids print as `<node.num.serial>`, ports as `#Port<id.creation>`,
  refs as `#Ref<n0.n1...>` -- `ei`'s shapes, not the shell's.
- Funs print as `fun M:F/A` (export) or `#Fun{M.index.uniq}` (closure).
- Atoms quote iff the first char is not ASCII-lowercase or any char is
  not `[A-Za-z0-9_@]` -- `ei`'s `!islower` + `isalnum||_||@` rule,
  narrower than the Erlang lexer's.
- Strings reproduce `ei`'s **signed-char** byte read: a byte `>= 0x80`
  sign-extends to a negative `int`, fails the `c >= ' '` printable
  test, and renders as the 32-bit two's-complement `\xffffffNN`.

The caller profile: any non-BYO-substrate Rust tool that prints terms the
way `erl_call` does. The near-term concrete caller is an
`erl_call`-compatible CLI's result-printing stage. The
tool-builder test passes regardless: any `ei`-style Rust client
builder that wants to show RPC results the way `erl_call` does wants
exactly this formatter.

This is a **format crate** in the ADR 0008 sense: it renders a
canonical OTP-defined text format from `erly_etf::Term`, with
formatter-equivalent bias risk. ADR 0008's oracle discipline applies
in full -- `erly-ei-print` ships its own differential oracle driven
against real `ei` C code.

Reference (read directly; do not trust summaries):
`lib/erl_interface/src/misc/ei_printterm.c` -- THE formatter
(`print_term` recursive by type, `print_string`, `ei_big_to_str`);
`lib/erl_interface/src/prog/erl_call.c` -- the caller
(`ei_print_term(stdout, reply.buff, &i)` on the reply path);
`lib/erl_interface/src/decode/decode_fun.c` -- how `EI_FUN_CLOSURE`
fills `closure.index` (the new-fun index) and `closure.uniq` (the
`old_uniq` field), which `print_term`'s `#Fun{%s.%ld.%lu}` uses.

## Scope

A single crate exposing `print_term` (allocating) and `write_term`
(into a sink). No parser (the inverse, `ei_x_format_wo_ver`, is
`erly-ei-term`).

### Entry points

```text
pub fn print_term(term: &Term) -> String;
pub fn write_term<W: fmt::Write>(out: &mut W, term: &Term) -> fmt::Result;
```

`print_term` allocates and returns the exact text `erl_call` would
print for `term`, **with no trailing newline** (`erl_call` adds its
own at the call site). `write_term` is the allocation-light variant
for callers writing into an existing sink; it propagates the sink's
`fmt::Error` and fails for no other reason (the formatter itself is
total over every `Term` variant).

`Term` is re-exported (`pub use erly_etf::Term`) so callers need not
add `erly-etf` as a direct dependency to name the input type.

### The string-vs-list dispatch model (load-bearing)

`ei_print_term` walks ENCODED ETF bytes and dispatches on the wire
TAG: a `STRING_EXT` prints as `"..."` (via `print_string`); a
`LIST_EXT` of the same byte values prints as `[...]`.
`erly_etf::Term` loses that tag distinction -- both `STRING_EXT` and
`LIST_EXT`-of-small-ints decode to `Term::List` of
`Term::SmallInteger`. To reproduce `ei`'s tag dispatch faithfully,
this crate applies **`erly-etf`'s own encoder STRING_EXT heuristic**:
a non-empty proper list (`Nil` tail) whose elements are all
`SmallInteger` and whose length fits in `u16` is exactly what would
round-trip through `STRING_EXT`, so it prints as a quoted string;
everything else prints as a bracketed list. The identity

```text
print_term(t) == ei_print_term(encode_term(t))
```

holds by construction (the predicate is `write_list`'s mirror of
`erly_etf::encode`'s `write_list`), and the differential oracle pins
it over the whole corpus.

### Per-type rendering (the `ei_print_term` arms)

- **`SmallInteger` / `Integer`** -> `%ld` decimal.
- **`BigInt`** -> port of `ei_big_to_str`. When the magnitude fits in
  64 bits (`<= 8` base-256 digits, i.e. `<= 4` of `ei`'s 16-bit
  digits) it prints decimal with an optional leading `-`; otherwise
  it prints `[-]16#HEX` (uppercase, most-significant nibble first,
  leading zeros suppressed). The all-zero hex fallback (`ei`'s "very
  strange to encode zero like this" branch) is reproduced.
- **`Float`** -> C `printf("%f")` (`{:.6}`), always six fractional
  digits. `Term::Float` carries only finite values (`EtfFloat`
  rejects NaN / Infinity at construction), so no non-finite path.
- **`Atom`** -> bare or single-quoted per `ei`'s rule: quote iff the
  first char is not ASCII-lowercase, or any char is not
  `[A-Za-z0-9_@]`. The empty atom quotes (`''`) because
  `!islower('\0')` is true.
- **`Tuple`** -> `{e0, e1, ...}` (`, ` separator).
- **`Nil`** -> `[]`.
- **`List`** -> `"..."` when string-shaped (above); else
  `[e0, e1, ...]`, with ` | TAIL` appended before the `]` for an
  improper (non-`Nil`) tail, matching `ei`'s LIST_EXT arm.
- **String bytes** (`print_string`) -> `"`, then each byte:
  printable (`0x20..=0x7F`) verbatim; the named C escapes
  (`\n \r \t \v \b \f`); else `\xHH`. The **signed-char quirk** is
  reproduced: a byte `>= 0x80` sign-extends to a negative `int` and
  renders as `\xffffffNN` (32-bit two's-complement). See *Notes*.
- **`Binary`** -> `#Bin<b0,b1,...>` (decimal bytes), at most
  `BINPRINTSIZE` (30) bytes, then `,...` if more follow. Empty ->
  `#Bin<>`.
- **`BitBinary`** -> `#Bits<...>`: full bytes as decimal (truncated
  past 30 with `,...`); a trailing partial byte as `value:bits` where
  `value = byte >> (8 - bits)`. `erly_etf::BitBinary` carries no
  leading bit offset, so `ei`'s `bitoffs != 0` rejection cannot
  arise.
- **`Map`** -> `#{k => v, ...}` in stored (insertion) order.
- **`Pid`** -> `<node.id.serial>` (`ei`'s `<%s.%d.%d>` over
  `pid.node`, `pid.num`, `pid.serial`).
- **`Port`** -> `#Port<id.creation>` (`ei` prints id + creation, NOT
  the node).
- **`Reference`** -> `#Ref<n0.n1...>` over the id words.
- **`Export`** -> `fun M:F/A`.
- **`NewFun`** -> `#Fun{M.index.uniq}` where `index` is the new-fun
  index and `uniq` is the `old_uniq` field (what `ei_decode_fun`
  stores in `closure.uniq` for a `NEW_FUN_EXT`).

## Out of scope

### Out of domain

- **A pretty-printer / line-wrapping formatter.** `ei_print_term` is
  flat single-line text; there is no indentation, width budget, or
  `~p`-style depth limiting. Callers wanting OTP shell-style output
  use `erly-io-lib` (`io_lib:print`), a different and richer
  formatter. Reproducing `io_lib`'s behaviour here would be a
  different crate against a different oracle.
- **`ei_s_print_term` buffer reuse / `int` char-count return.** The
  C API returns a written-char count and offers an in-place buffer
  variant (`ei_s_print_term(char** s, ...)`). Rust callers use the
  returned `String` length or write into their own sink; neither the
  count nor the `**s` reuse shape carries to an idiomatic Rust
  surface. (The oracle probe *uses* `ei_s_print_term` because it
  shares `print_term`'s core and is the convenient in-memory driver;
  the public Rust API exposes the `String` / `Write` shape.)
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **`RECORD_EXT` (OTP-29 native records) `ei` fidelity.**
  `ei_printterm.c` predates `RECORD_EXT` and has **no** arm for it: a
  native record falls through `print_term`'s `default:` to the error
  return (`ei_print_term` would emit nothing and return `-1`).
  `erl_call` RPC results do not carry native records in practice, and
  emitting empty output for a value that *did* reach us is worse than
  a best-effort structural rendering. So `Term::NativeRecord` renders
  as `#Record{M:Name, field => value, ...}` -- a **documented
  additive rendering**, explicitly NOT an `ei` reproduction (there is
  nothing to reproduce). Engineering reason to keep it additive
  rather than mirror `ei`'s `-1`: the deliverable is useful output
  for a `Term` the formatter can structurally walk; the day `ei`
  grows a `RECORD_EXT` arm (or a caller needs byte-exact
  pre-OTP-29 `ei` behaviour for records), revisit. Recorded in
  `docs/by-design.md`.

- **`>= 128`-byte latin-1 atom-name byte fidelity.** `ei` reads atom
  names as latin-1 into a fixed `char a[MAXATOMLEN]` and prints the
  raw bytes; `erly_etf::Term::Atom` carries a UTF-8 `Atom`. For atom
  names whose characters are all ASCII (every realistic `erl_call`
  result atom: `ok`, `error`, module/function identifiers) the two
  are byte-identical. For names carrying code points `>= 0x80` the
  byte rendering can differ (UTF-8 multibyte vs `ei`'s single latin-1
  byte). The quoting *decision* is reproduced; only the high-byte
  *byte sequence* of an exotic atom name is not. Same engineering
  reason and realistic-band argument as `erly-ei-term`'s mirror
  deferral. Recorded in `docs/upstream-footguns.md`.

- **Negative `old_uniq` closure `#Fun{}` rendering.** `ei` prints the
  closure uniq with `%lu` over a value decoded into a C `long` via
  `ei_decode_long`; a negative `old_uniq` would sign-extend to a
  64-bit `long` and print as a large unsigned 64-bit value, whereas
  this crate casts `i32 as u32` (the realistic positive-hash case).
  `old_uniq` is a small positive compiler hash in practice. Funs in
  RPC results are rare and this exact bit-pattern rarer still; the
  faithful 64-bit-`%lu` path would only matter for a negative-hash
  closure, which does not arise from the compiler.

- **32-bit `ei` build thresholds.** `ei_big_to_str`'s `EI_ULONGLONG`
  decimal path and `print_string`'s signed-char read are reproduced
  for the pinned 64-bit, signed-char reference toolchain. A 32-bit or
  unsigned-char `ei` build would differ at those boundaries; we
  cannot produce that oracle on the pinned host. Same engineering
  reason as `erly-ei-term`'s 32-bit-`long` deferral.

## Definition of done for v0.1

- `print_term` and `write_term` implemented; total over every `Term`
  variant (integers, bignums across both `ei` bands, floats, atoms
  with quoting, strings incl. the signed-char high-byte quirk, tuples,
  proper/improper lists, maps, binaries with truncation, bitstrings
  with the partial trailing byte, pids/ports/refs, export + closure
  funs, and the additive native-record rendering).
- Differential oracle (ADR 0008): a C harness compiled against the
  pinned OTP's `libei` drives the real `ei_print_term` (via
  `ei_s_print_term`, same `print_term` core) over a curated `Term`
  corpus, each fed as its version-less ETF encoding, and captures the
  emitted text. The oracle test decodes each term's ETF hex back to a
  `Term` and asserts `print_term` reproduces `ei`'s text
  **string-for-string**. Corpus covers: integer bands; both bignum
  bands incl. leading-zero suppression and sign; floats; bare /
  quoted / empty atoms; charlists vs non-byte lists; the named
  string escapes, a control byte, and a high byte (signed-char
  quirk); proper / nested / improper lists; tuples; maps; empty / byte
  / exactly-30 / 31-byte binaries; full-byte and partial-byte
  bitstrings; pids / ports / refs; export and closure funs; and a
  nested realistic `{ok, [...]}` result.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`; oracle
  generator `gen-ei-print-oracle` registered. All five gates green.
- Scope-doc Status `ready` (Release: v0.1); roadmap at-a-glance row
  added.

## Trust model

Format-crate trust model. The input is a `Term` that has already
passed the `erly-etf` decoder's validation (the caller decodes an
RPC reply's wire bytes into a `Term`, then prints it). The formatter
is total over every constructible `Term` and never panics. Same-access
caveat applies.

## Performance budget

- Workload: per-invocation. An `erl_call` RPC result is a handful to a
  few hundred bytes of term. Compound rendering uses an explicit heap
  worklist, so native stack use does not grow with term depth.
  `print_term` owns the output `String`; `write_term` writes into the
  caller's sink. Both use a transient frame vector for compound terms,
  while bignum rendering needs no temporary allocation.
- Budget: "don't be embarrassing" for a CLI result print -- well under
  a millisecond on any realistic result. Never in a hot loop (one
  print per `erl_call` invocation).
- Benchmarks: not earned at v0.1. Named cold-path per
  `performance-bar.md`.

## Test strategy

- **Unit tests.** Per-arm tests over every `Term` variant, doubling as
  documentation of `ei`'s quirks (the `%f` six-digit float, both
  bignum bands, the atom quoting rule incl. empty atom, the
  signed-char string high-byte rendering, binary truncation, the
  bitstring partial byte, pid/port/ref/fun shapes). Constructed-input
  tests for the invariants the oracle corpus does not isolate.
- **Differential oracle.** `cargo xtask gen-ei-print-oracle` compiles
  `crates/xtask/oracles/ei-print/probe.c` against the pinned OTP
  `libei` and drives `ei_print_term` over the corpus in
  `crates/xtask/src/oracle/ei_print.rs::corpus()`, writing
  `crates/erly-ei-print/tests/fixtures/ei_print_oracle.toml`. The
  oracle test re-decodes each term and asserts STRING-FOR-STRING
  equality. Real-output oracle, not hand-asserted -- the C `ei`
  library is the authority.
- **No round-trip property test as a substitute.** This crate is
  print-only; its sibling `erly-ei-term` is the parse direction.
  `parse_term_only(print_term(t))` does NOT round-trip in general
  (the two `ei` dialects diverge -- `ei_print_term` emits `#Bin<>`,
  `#Pid<>`, six-digit floats that the `ei_format` scanner does not
  re-accept), so a cross-crate round-trip is not the discipline here;
  the differential oracle against real `ei` is.
- **No fuzz target at v0.1.** The oracle corpus is the high-signal
  seed if a fuzz harness is added later.

## Runtime stance

Sans-io per ADR 0002. Pure formatter consuming `Term`, producing text.
`Send + Sync + 'static` public surface. Std-only plus `erly-symbols`
and `erly-etf`. `#![forbid(unsafe_code)]`; no panics.

## Notes on design choices

Load-bearing decisions:

- **Separate crate from `erly-ei-term`, mirroring the parse / print
  split.** `erly-ei-term`'s scope doc already named `ei_print_term`
  as the deferred sibling and leaned toward a standalone
  `erly-ei-print`. The direction (encode-to-text vs text-to-term),
  the OTP source file (`ei_printterm.c` vs `ei_format.c`), and the
  oracle (drive `ei_print_term` over a `Term` corpus vs drive
  `ei_x_format_wo_ver` over text) all differ. Two focused crates with
  two oracles is the erly toolbox shape.

- **The string-vs-list distinction is reconstructed from the encoder
  heuristic, not carried on the `Term`.** Because `erly_etf::Term`
  collapses `STRING_EXT` and `LIST_EXT`-of-bytes into one shape, a
  faithful `ei_print_term` port must re-derive which tag the term
  would have carried. Mirroring `erly-etf`'s own `write_list`
  STRING_EXT predicate makes `print_term(t) == ei_print_term(
  encode_term(t))` true by construction -- the only sound model, and
  the one the oracle pins.

- **The signed-char high-byte quirk is reproduced, not fixed.**
  `print_string`'s `int c = *s` over a `char*` sign-extends bytes
  `>= 0x80` on a signed-char platform (the pinned reference host), so
  `ei` renders them `\xffffffNN`. This is effectively an `ei`
  signed-char bug, but `erl_call` fidelity means a byte-string result
  with a high byte must print the same `\xffffff80`..`\xffffffff` form
  `erl_call` would. The oracle caught the initial naive
  latin1-codepoint rendering and forced the faithful port. Recorded
  in `docs/upstream-footguns.md`.

- **`NativeRecord` is an additive rendering, flagged as such.** `ei`
  has no arm for `RECORD_EXT`; rather than emit nothing (faithful but
  useless) the crate renders a structural `#Record{...}`. This is the
  one place the output is *not* an `ei` reproduction, and it is
  documented at the call site, in *Out of scope*, and in
  `docs/by-design.md`.

## Open questions

1. **`NativeRecord` rendering shape.** The additive `#Record{...}`
   form is a judgment call (no `ei` precedent). There is no `ei`
   behaviour to be faithful to; the structural rendering is the
   useful-output choice. A caller wanting strict decline-to-print
   or a specific record syntax would need a new option.
2. **Char-count return value.** `ei_print_term` returns the written
   char count; the Rust surface returns `String` / `fmt::Result`.
   The count is derivable from the `String` length. Speculative
   ergonomics, not in-domain functionality.
