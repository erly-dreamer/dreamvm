# erly-ei-term

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map; depends on `erly-symbols` for
`Atom` and `erly-etf` for the `Term` value type -- same-layer DAG
per ADR 0009, sibling to `erly-erl-term`)

## What this crate is

A parser for the **`ei_format` text-term dialect** -- the
deliberately-quirky term syntax that OTP's `erl_call` command-
line tool parses from its `-a 'Module Function Args'` argument.
Input is a slice of text bytes; output is one `erly_etf::Term`
value (the same value type the rest of the erly ecosystem
speaks), plus the count of trailing bytes the scanner did not
consume. The crate decides nothing about what the term *means*;
it surfaces the exact term `erl_call` would have built and
shipped over the wire to the remote node.

This dialect is **not** standard Erlang term syntax and is
**not** the `file:consult/1` dialect that `erly-erl-term`
parses. `ei_format` is a poorer, quirkier grammar: it rejects
`<<binaries>>`, truncates over-long atoms instead of failing,
tolerates trailing bytes after the first term, encodes integers
through `ei`'s own threshold table (not OTP's term encoder),
and has several improper-list / whitespace quirks that are
artifacts of its hand-rolled recursive-descent C scanner. The
two dialects' accept/reject sets diverge in both directions, so
they are separate crates with separate oracles -- bolting this
onto `erly-erl-term` with a mode flag would be the bidirectional
grammar-mismatch trap. See *Notes on design choices*.

The caller profile: any non-BYO-substrate Rust tool that talks to a
BEAM node the way `erl_call` does, splitting a `"Mod Fun Args"`
string and parsing `Args` into a term to ship via `ei_rpc`,
wants this primitive. It is a reusable BEAM-world leaf. The
concrete near-term caller is a thin `erl_call`-compatible CLI;
the tool-builder test passes regardless (a third-party `ei`-style
Rust client builder expects exactly this parser).

This is a **format crate** in the ADR 0008 sense: it decodes a
canonical OTP-defined text format into `erly_etf::Term` values,
with format-decoder-equivalent bias risk. ADR 0008's oracle
discipline applies in full -- `erly-ei-term` ships its own
differential oracle driven against real `ei` C code.

Reference (read directly; do not trust summaries):
`lib/erl_interface/src/misc/ei_format.c` -- THE scanner
(`eiformat`, `patom`, `pdigit`, `pstring`, `pquotedatom`,
`plist`, `ptuple`, `pmap`); `lib/erl_interface/src/prog/
erl_call.c` -- the caller (`split_apply_string`, the apply
path calling `ei_x_format_wo_ver` once then printing one
generic message on failure);
`lib/erl_interface/src/encode/encode_longlong.c` -- the integer
encoder whose `ERL_MIN..ERL_MAX` (= `-2^27 .. 2^27-1`)
threshold table the parser must mirror to produce byte-faithful
output; `lib/erl_interface/src/encode/encode_string.c` -- the
string encoder (empty -> NIL, `1..=65535` bytes -> STRING_EXT,
longer -> LIST_EXT); `lib/erl_interface/include/ei.h`
(`MAXATOMLEN = 255 + 1`).

## Scope

A single crate exposing `parse_term` and `parse_term_only`
entry points, a `probe`, and a typed `ParseError`. No
pretty-printer; the inverse direction is the standalone
`erly-ei-print` crate.

### Entry points

```text
pub fn probe(bytes: &[u8]) -> bool;
pub fn parse_term(bytes: &[u8]) -> Result<Parsed, ParseError>;
pub fn parse_term_only(bytes: &[u8]) -> Result<Term, ParseError>;

pub struct Parsed {
    pub term: Term,
    pub consumed: usize,   // bytes the scanner consumed
    pub trailing: usize,   // bytes.len() - consumed (ignored by erl_call)
}
```

`parse_term` is the faithful `erl_call` shape: it parses a
**single** term from the front of `bytes` and returns it
together with how many bytes were consumed. Trailing bytes are
**not** an error -- `eiformat` returns after one term and the
`erl_call` caller never checks the rest was consumed, so
`[1,2]garbage` parses `[1,2]` and reports `trailing = 7`. This
is the load-bearing API-shape decision: the caller needs
"first term, rest ignored," so the return type surfaces the
trailing-byte count rather than hiding or rejecting it.

`parse_term_only` is the convenience for callers that *do* want
single-term-only semantics: it calls `parse_term` and is
documented as discarding the trailing count. It does **not**
reject trailing bytes (that would diverge from `erl_call`);
callers wanting strict single-term parsing inspect
`Parsed.trailing` themselves.

`probe` returns `true` if `bytes` look like an `ei_format` term:
after skipping leading ASCII whitespace, the first byte is a
legal `eiformat` term starter (`[`, `{`, `"`, `'`, `#`, a digit,
a sign-then-digit, or an ASCII lowercase letter). It is a
**weak probe** (per ADR 0018); callers run it last. Never
panics, no allocation.

### Output shape

The output `Term` is `erly_etf::Term`. The parser produces the
variant whose `erly-etf` encoding reproduces `ei`'s exact wire
bytes -- because the deliverable's entire point is `erl_call`
fidelity, the integer-variant boundaries follow `ei`'s encoder,
not the natural Rust-type boundary. Variants produced:

- `Term::SmallInteger(u8)` for integers in `0..=255`.
- `Term::Integer(i32)` for integers in `ERL_MIN..=ERL_MAX`
  (= `-134217728 ..= 134217727`, i.e. `-2^27 ..= 2^27-1`)
  outside the small-integer range. This mirrors `ei`'s
  `ERL_INTEGER_EXT` threshold (`encode_longlong.c`), NOT i32's
  full range: `2147483647` fits i32 but exceeds `ERL_MAX`, so
  `ei` emits SMALL_BIG and so do we (`Term::BigInt`).
- `Term::BigInt(BigInt)` for integers outside `ERL_MIN..ERL_MAX`.
  `ei` reads the digits with `sscanf("%ld", ...)` into a
  platform `long` and **saturates** on overflow (a literal
  above `i64::MAX` becomes `i64::MAX`); the parser reproduces
  the saturation, then encodes the magnitude as minimal
  little-endian base-256 digits with a sign byte, matching
  `ei`'s SMALL_BIG layout byte-for-byte.
- `Term::Float(EtfFloat)` for numbers containing a `.`. `ei`'s
  `pdigit` scans an optional sign, digits, and at most one `.`,
  but finishes by handing `start` to `sscanf("%lf", ...)` --
  which DOES consume a trailing exponent. So `1.0e5` parses to
  the double `100000.0` (NOT `1.0` with `e5` dangling). The
  parser mirrors C `strtod` semantics for the `.`-bearing case.
  An overflowing literal (`1.0e999`) is rejected with `BadFloat`,
  which is parity with `ei`, not a divergence: `sscanf("%lf")`
  yields `HUGE_VAL` (infinity) and reports success, then
  `ei_encode_double` returns `-1` for any non-finite value
  ("Erlang does not handle Inf and NaN",
  `lib/erl_interface/src/encode/encode_double.c`). `EtfFloat`
  refuses non-finite values for the same reason, so the parser
  surfaces a typed error rather than panicking or shortening the
  prefix until it parses to a truncated mantissa.
  A bare `1e10` (no `.`) is an INTEGER scan: `pdigit` stops at
  `e`, `sscanf("%ld")` reads `1`, and `e10` is trailing.
- `Term::Atom(Atom)` for bare atoms (`[A-Za-z0-9_@]*` starting
  with an ASCII lowercase letter) and single-quoted atoms.
  Bare-atom bytes are clamped to `MAXATOMLEN-1` (255) on length
  -- `ei` **truncates** a bare atom, it does not fail (the C
  source carries the `/* FIXME why truncate atom name and not
  fail?! */` comment). **Quoted** atoms behave differently: a
  `'...'` of `>= MAXATOMLEN` (256) bytes is **rejected**
  (`AtomTooLong`), because `pquotedatom` calls
  `ei_x_encode_atom_len` without the pre-clamp `patom` applies, so
  `ei_encode_atom_len_as`'s `len >= MAXATOMLEN` guard fires
  (truncate-vs-reject asymmetry, verified against the oracle). The
  atom name is the raw bytes; `ei` does not process escape
  sequences inside quoted atoms (a `\'` keeps the string going but
  the backslash stays a literal byte).
- `Term::List { elements, tail }` and `Term::Nil` for `[...]`.
  Improper lists and the whitespace-sensitive `|` handling
  follow `plist`'s exact control flow (see *Notes*).
- `Term::Tuple(Vec<Term>)` for `{...}`.
- `Term::Map(Vec<(Term, Term)>)` for `#{k => v, ...}`.
- Double-quoted strings materialise as the charlist shape:
  empty -> `Term::Nil`; otherwise `Term::List` of
  `Term::SmallInteger` byte values with a `Nil` tail. `ei`'s
  `ei_x_encode_string_len` emits NIL / STRING_EXT / LIST_EXT by
  byte length; `erly-etf`'s encoder applies the same STRING_EXT
  heuristic, so the charlist `Term` re-encodes byte-identically.
  String length is **byte** length, not codepoint count; `ei`
  does not process escape sequences (`"a\nb"` is 4 bytes
  including the literal backslash).

### `ParseError`

```text
pub struct ParseError {
    pub offset: usize,        // byte offset where the scan gave up
    pub kind: ParseErrorKind,
}

pub enum ParseErrorKind {
    Empty,             // empty / all-whitespace input
    UnexpectedByte,    // a byte that no eiformat arm accepts here
    UnterminatedString,
    UnterminatedQuotedAtom,
    AtomTooLong,       // quoted atom >= MAXATOMLEN bytes (ei rejects; bare atoms truncate)
    BadList,           // plist returned -1 (e.g. [1,] or [1|2,3])
    BadTuple,          // ptuple returned -1 (e.g. {1,} or {,})
    BadMap,            // map structural failure (missing =>, bad separator)
    BadFloat,          // float literal yields no finite f64 (ei's ei_encode_double rejects non-finite too)
}
```

A collection's *own* structural failure surfaces `BadList` /
`BadTuple` / `BadMap` (a stray comma at the close, a missing `=>`,
a missing pair separator). A malformed *element* inside a
collection surfaces that element's own kind (e.g. `#{a => }` fails
parsing the value `}` and surfaces `UnexpectedByte`, which is more
precise than a blanket `BadMap`). Both still map to the single
generic `erl_call` message at the caller.

There is no nesting-depth rejection, because there is no
nesting-depth limit. `eiformat`, `plist`, `ptuple`, and `pmap` are
mutually recursive C functions, and a faithful transcription made
nesting depth a function of the Rust call stack: 40 000 bytes of
`{` overflowed it and aborted the process, which is worse than a
panic because no caller can catch it. The scanner keeps
partially-built collections on an explicit heap frame stack
instead, one frame variant per C function that recurses. Depth is
then bounded by memory, which is where OTP bounds it -- the BEAM's
own term decoder (`erts/emulator/beam/external.c`, `dec_term`) is
iterative over a `WSTACK` with no depth ceiling. A fixed cap would
have traded a resilience bug for a parity bug.

The accepted surface is unchanged: the same control flow, split at
each recursion point rather than restructured. `ei`'s C scanner is
still unguarded and will overflow its own stack on the same input,
so this is a divergence in erly's favour, not a grammar
difference.

`ei_format` collapses every failure to a single `-1`, and
`erl_call` maps that to one generic message regardless of cause.
The parser keeps a *small, honest* set of typed variants
distinguishing the structural origin of the rejection (the
information the C scanner actually had at the point of return),
carrying the byte offset for diagnostics. This is the documented
scope target: **port the scanner faithfully for everything it
accepts (byte-exact by construction), and on rejection return
one typed error** -- not a bug-for-bug reproduction of which
exact `-1` path a pathological input would have taken. The
caller (a thin `erl_call` CLI) maps any `ParseError` to the
single generic "Failed to parse arguments" message; the typed
variants exist for Rust callers wanting more than `erl_call`
surfaces.

## Out of scope

### Out of domain

- **The `~` vararg format engine (`pformat`).** `ei_x_format`'s
  `~a` / `~i` / `~s` / `~p` directives consume C `va_arg`
  values. `erl_call` passes **no** varargs to
  `ei_x_format_wo_ver`, so a `~` in real `erl_call` args reads
  uninitialised `union arg` memory -- undefined behaviour with
  no stable, reproducible result (empirically `~a` reads garbage
  off the stack). There is nothing faithful to port: a Rust
  parser has no varargs to bind. The parser rejects a leading
  `~` (and `~` reached inside a list/tuple/map element) with
  `UnexpectedByte`. Building the vararg engine is explicitly not
  in scope; a `Term`-producing parser has no varargs to consume.
  Documented in `docs/by-design.md`.
- **Binaries.** `eiformat` has no `<<...>>` case; a leading `<`
  falls through to the error arm. The parser rejects `<<...>>`
  with `UnexpectedByte`, matching `ei`. (`erly-erl-term` accepts
  binaries; this is one of the bidirectional grammar
  divergences.)
- **Escape-sequence processing.** `ei`'s `pstring` /
  `pquotedatom` do not decode `\n`, `\t`, `\xNN`, etc.; a
  backslash before the closing quote merely prevents that quote
  from terminating, and the backslash byte is kept verbatim. The
  parser reproduces this -- it does NOT decode escapes. (Again
  divergent from `erl_term`, which decodes the full escape set.)
- **Whole-string consumption / multi-term parsing.** `eiformat`
  parses one term and returns; `erl_call` ignores the rest.
  There is no `parse_terms` plural form because the dialect has
  no period-separated multi-term shape. Callers wanting the
  trailing bytes inspect `Parsed.trailing`.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **`>=128`-character latin-1 atom tag selection.** `ei`'s
  `ei_encode_atom_len_as` picks `ATOM_UTF8_EXT` (118, 2-byte
  length) over `SMALL_ATOM_UTF8_EXT` (119, 1-byte length) when
  the **pre**-latin1-to-utf8 character count is `>= 128`
  (`if (len >= 256/2) offs++`), while `erly-etf`'s atom encoder
  picks the tag by the **post**-conversion byte length (`<= 255`
  -> 119). For atom names with 128..=255 source characters the
  two pick different tags, so the wire bytes differ even though
  the atom *value* is identical. The parser produces the correct
  `Term::Atom` value (built from the source bytes interpreted as
  latin-1, matching `ei`'s `ERLANG_LATIN1` reading and its
  255-byte input truncation); only `ei`'s tag-selection quirk
  for the long band is not reproduced byte-for-byte. Engineering
  reason: matching it would require either teaching `erly-etf`
  the `ei` quirk (wrong -- that is not how OTP's own term
  encoder behaves) or fabricating wire bytes outside the `Term`
  abstraction (a layering violation). `erl_call` atoms
  (`Module` is the second word of `"Mod Fun Args"`, the `Args`
  atoms are short identifiers) are realistically far under 128
  characters; the byte-for-byte oracle covers the realistic
  band, and the value-level correctness holds across the whole
  range. Surfaces only if a caller feeds a 128+-character
  atom literal and depends on the exact tag byte. Recorded in
  `docs/upstream-footguns.md`.
- **32-bit `long` integer thresholds.** On a 32-bit `ei` build,
  `pdigit`'s `sscanf("%ld")` reads a 32-bit `long` and
  `ei_encode_long` (not `_longlong`) caps SMALL_BIG at 4 bytes.
  The pinned OTP toolchain and CI host are 64-bit, so the parser
  mirrors the 64-bit `long` (`i64` saturation, 8-byte-capable
  SMALL_BIG). Engineering reason: the saturation boundary is
  platform-`long`-width-dependent; reproducing the 32-bit
  boundary needs a 32-bit oracle run we cannot produce on the
  pinned host. Surfaces if a caller targets a 32-bit `ei`.

## Definition of done for v0.1

- `parse_term`, `parse_term_only`, and `probe` implemented;
  total over the `ei_format`-accepted surface (atoms, quoted
  atoms, integers across all three encoder bands, floats with
  exponent, strings, tuples, proper/improper lists, maps).
- Every `ParseErrorKind` variant reachable; each has a unit test
  triggering it on a constructed input.
- Differential oracle (ADR 0008): a C harness compiled against
  the pinned OTP's `libei` drives `ei_x_format_wo_ver` over a
  curated corpus and emits the resulting `ei_x_buff` bytes as
  hex (no version prefix, matching `ei_x_format_wo_ver`); the
  parser parses the same input, and the oracle test asserts
  **structural** equality -- it decodes `ei`'s bytes to a `Term`
  via `erly_etf::decode_term` and compares to the parser's `Term`.
  Structural (decode-both), not byte-for-byte, is the right
  discipline: `ei` encodes an integer list as `LIST_EXT` while
  `erly-etf`'s encoder uses the term-equivalent `STRING_EXT`, and
  both decode to the identical Erlang term. The deliverable is a
  `Term`, so the oracle pins that the parser builds the SAME term
  `ei` (hence `erl_call`) builds. Rejection cases assert the
  harness emits `ERR` and the parser returns `Err`. Corpus
  covers: integers across the SMALL / INTEGER / SMALL_BIG bands
  and the `i64` saturation boundary; floats with and without
  exponents; trailing-byte cases; atom truncation; binary
  rejection; whitespace-separated `|` (which `ei` folds to a
  proper list); nested lists; maps; quoted atoms; strings (ASCII,
  multibyte UTF-8 byte-length, literal backslash). Eager-`|`
  improper lists are excluded from the oracle corpus (`ei` emits a
  degenerate headerless byte stream that is not a single decodable
  term) and covered in unit tests as documented value-divergences.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status `ready` (Release: v0.1); roadmap at-a-glance
  row added.

## Trust model

Format-crate trust model. Inputs are user-supplied text bytes
(the user's own `erl_call`-style argument). Caps fail clean on
malformed input but are not tuned to defeat attackers;
same-access caveat applies (a user parsing their own apply
string). No panics on user input; `unwrap` only after a
preceding length/match guard, and no stack overflow on user
input either: the scanner descends into nested collections through
a heap frame stack, so deep input costs memory rather than call
frames. A stack overflow is a process abort, not a catchable
panic, so it is squarely inside what "no panics on user input"
has to mean.

## Performance budget

- Workload: per-invocation. An `erl_call -a` argument is a
  handful to a few hundred bytes. Single linear scan; neither flat
  element runs nor nested collections grow the call stack, since
  partially-built collections are held on a heap frame stack. Peak
  memory is proportional to nesting depth, and nothing is
  proportional to native stack size.
- Budget: "don't be embarrassing" for a CLI-argument parse --
  well under a millisecond on any realistic input. The crate is
  never in a hot loop (one parse per `erl_call` invocation).
- Benchmarks: not earned at v0.1. Named cold-path per
  `performance-bar.md`.

## Test strategy

- **Unit tests.** Per-construct tests over the accepted surface
  (every integer band, float-with-exponent, every collection
  shape, quoted atoms, strings, atom truncation, trailing bytes)
  plus per-`ParseErrorKind` rejection tests. Tests double as
  documentation of the dialect's quirks.
- **Differential oracle.** `cargo xtask gen-ei-term-oracle`
  compiles `crates/xtask/oracles/ei-term/probe.c` against the
  pinned OTP `libei` and drives it over
  `crates/xtask/oracles/ei-term/inputs.toml`, writing
  `crates/erly-ei-term/tests/fixtures/ei_term_oracle.toml`. The
  oracle test re-parses each input and asserts STRUCTURAL equality
  (decode `ei`'s bytes to a `Term`, compare to the parser's
  `Term`); rejection entries assert the parser returns `Err`.
  Real-output oracle, not hand-asserted -- the C `ei` library is
  the authority.
- **No fuzz target at v0.1.** The oracle corpus is the
  high-signal seed if a fuzz harness is added later.
- **No round-trip property test.** This crate is parse-only;
  the inverse direction lives in `erly-ei-print`. The two `ei`
  dialects diverge (`ei_print_term` emits `#Bin<>`, `#Pid<>`,
  six-digit floats that the `ei_format` scanner does not
  re-accept), so a cross-crate round-trip is not the discipline
  here; the differential oracle against real `ei` is.

## Runtime stance

Sans-io per ADR 0002. Pure scanner producing `Term`. `Send +
Sync + 'static` public surface. Std-only plus `erly-symbols`
and `erly-etf`. `#![forbid(unsafe_code)]`; no panics on user
input.

## Notes on design choices

Load-bearing decisions:

- **Separate crate from `erly-erl-term`, not a mode flag.** The
  two dialects' accept/reject sets diverge in **both**
  directions: `ei_format` rejects binaries, float exponents
  without a `.`-led mantissa nuance, base-prefixed integers,
  char literals (`$a`), and uppercase-led atoms that
  `file:consult/1` accepts; `erl_term` rejects trailing bytes,
  over-long atoms (it errors, `ei` truncates), and the
  improper-list whitespace quirk that `ei` has. A shared parser
  with a mode flag would carry two grammars in one control-flow
  graph, the exact shape that produced a 15,000-line disaster
  on a BYO-substrate runtime side. Two focused crates with two oracles is the
  erly toolbox shape (sibling-pair precedent: the `-blocking` /
  `-tokio` split, `erly-erl-term` / `erly-io-lib`).

- **Faithful structural port, not bug-for-bug malformed-input
  minutiae.** The Hyrum-law bar is real production code: users
  run `erl_call -a 'lists seq [1,5]'`; nobody depends on which
  exact `-1` path a pathological malformed input takes. So the
  parser ports `eiformat` faithfully for everything it *accepts*
  (byte-exact for free, by construction) and returns one typed
  error on rejection. The `plist` / `ptuple` / `pmap` control
  flow IS ported faithfully (so the accepted set and its output
  match exactly), but the parser does not promise the same
  internal `-1`-propagation path on rejected input -- only that
  it rejects what `ei` rejects. Per `scope-and-completeness.md`.

- **Integer Term variant mirrors `ei`'s encoder, not Rust's
  type boundary.** Because the oracle is byte-for-byte and the
  deliverable is `erl_call` fidelity, `2147483647` produces
  `Term::BigInt` (matching `ei`'s SMALL_BIG) even though it fits
  `i32`. The `Term` variant is an artifact of `ei`'s
  `ERL_MIN..ERL_MAX` threshold, deliberately. A caller reading
  the `Term` sees the same value `erl_call` would have shipped.

- **The improper-list whitespace quirk is reproduced, not
  fixed.** `[1|2]` (eager `|`) and `[ 1 | 2 ]` (spaced `|`)
  produce **different** terms in `ei`: the eager form yields a
  bare cons-pair-shaped byte stream with no list header (the
  `after == '|'` branch in `plist` returns the element's encode
  result, typically 0, so `eiformat`'s `if (res > 0)
  ei_x_encode_list_header` is skipped), while the spaced form's
  leading space is consumed as `plist`'s `after`, defeating the
  `after == '|'` check and falling through to the proper-list
  path with a `[2]`-style header and nil tail. This is genuinely
  surprising; it is recorded in `docs/upstream-footguns.md`. The
  empty eager-`|` degenerate forms (`[||]`, `[,|]`) `ei` accepts
  with an EMPTY `ei_x_buff` (zero bytes); since no single ETF term
  encodes to zero bytes, the parser collapses these to
  `Term::Nil`. The eager-`|` forms (with or without a body) are
  the degenerate class excluded from the differential oracle (`ei`'s
  bytes are not a single decodable term); they are covered in unit
  tests. The spaced-`|` proper-list folding IS oracle-pinned.

## Open questions

1. **Map key-order stability.** `erly-etf`'s map encoder
   preserves insertion order; `ei`'s `pmap` does too (it encodes
   keys in source order). The whole oracle is structural
   (decode-both), so map ordering is not a concern at the byte
   level. If a future need surfaces for byte-for-byte map
   comparison (e.g. confirming `ei` does not reorder), the
   structural assertion already covers the term-level
   correctness.
