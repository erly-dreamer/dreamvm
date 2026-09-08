# erly-io-lib

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map; depends on `erly-symbols` for
`Atom`/atom-quoting and `erly-etf` for the `Term` value type;
same-layer DAG above `erly-etf` per ADR 0009)

## What this crate is

A sans-io port of OTP's output-formatting library `io_lib`: the
`io_lib:format/2` (= `io_lib:fwrite/2`) control-sequence
interpreter, `io_lib:write/1,2`, and the depth-limited
pretty-print path behind `~p`/`~P`. Input is a format string
plus a slice of `erly_etf::Term` arguments; output is either a rendered
`String` or flattened Erlang chardata. The crate decides nothing about
*where* the output goes -- it is a pure renderer, the inverse of the `erly-etf`
decoder and the canonical OTP rendering the host crates need
when a remote node sends `{put_chars, unicode, io_lib, format,
[Fmt, Args]}`.

Reference: `lib/stdlib/src/io_lib_format.erl` (the
control-sequence interpreter -- `scan`, `collect_cseq`,
`control_small`, `control_limited`, the float and integer
helpers), `lib/stdlib/src/io_lib.erl` (`write/1,2`, the
`fwrite/format` entry points), and `lib/stdlib/src/io_lib_pretty.erl`
(the `~p` layout machine). The directive set is specified in
`io:fwrite/1`'s documentation.

This is a **rendering crate** in the ADR 0008 sense: it produces
a canonical OTP-defined textual format from `Term` values, with
renderer-equivalent bias risk (an off-by-one in field padding or
a wrong float digit is invisible to a property test against our
own model). ADR 0008's oracle discipline applies in full --
erly-io-lib ships its own differential oracle against real OTP
`io_lib:format/2` and `io_lib:write/1`.

## Scope

A single sans-io crate exposing:

- `format(format: &str, args: &[Term]) -> Result<String, IoLibError>`
  -- the `io_lib:format/2` / `fwrite/2` entry point. Interprets
  the full control-sequence set against the argument list. Uses
  the default host printable range `Latin1` (mirrors `+pc latin1`).
- `format_with_printable_range(format, args, range)` -- as
  `format`, but the caller supplies the host `PrintableRange`
  (`io:printable_range/0`, set by the `+pc` emulator flag) that
  the `t`-modified `~tp`/`~tP` controls consult.
- `format_with_node_channels(format, args, resolver)` -- as `format`, but the
  embedding runtime resolves every nested pid, port, and reference node to
  its live dist-table channel. The current node resolves to `0`; a remote node
  resolves to its append-only atom-table index. An unknown node returns
  `MissingIdentityNodeChannel` rather than fabricating a channel.
- `format_chardata(format, args) -> Result<Term, IoLibError>` and
  `format_chardata_with_printable_range(format, args, range)` -- the
  OTP-boundary form for group-leader hosts. Returns a flattened proper
  character list and preserves every integer emitted by unicode `~tc`, even
  when it is arbitrary-precision, negative, a surrogate, or above U+10FFFF.
  OTP's
  `io_lib_format:char/5` preserves those integers and leaves validation to the
  unicode io device. It likewise preserves arbitrary non-list leaves from the
  second-dot pad slot if padding is actually needed, while applying the
  oracle's `lists:flatten/1` contract to list pads (nested proper lists flatten,
  empty lists disappear, and improper lists fail). An unused pad is never
  validated.
  The owned-`String` functions return `InvalidUnicodeCodepoint` or
  `InvalidOutputChardata` for unrepresentable output instead of fabricating
  replacement text.
- Re-exports of `Term` and `TermDescription` from `erly-etf`:
  `format` / `write` take `&[Term]`, and
  `IoLibError::WrongArgumentType` carries a `TermDescription`. A caller
  needs no direct `erly-etf` dependency to spell either.
- `PrintableRange` -- enum (`Latin1` / `Unicode`) mirroring
  `io:printable_range/0`. The default is `Latin1`; `Unicode` is
  only reachable when the host VM was started with `+pc unicode`.
- `write(term: &Term) -> String` -- `io_lib:write/1`: the
  canonical non-pretty term rendering (`~w` form), no depth limit.
  Compound traversal is stack-safe even for adversarially deep valid
  terms.
- `write_with_node_channels(term, resolver)` -- the runtime-aware `write`
  form with the same exact identity-channel and typed-rejection contract as
  `format_with_node_channels`.
- `write_limited(term: &Term, depth: i32) -> String` --
  `io_lib:write/2`: depth-limited `~w` form. `depth < 0` means
  unlimited and takes the same stack-safe path as `write`; `depth == 0`
  renders `"..."`. Non-negative depths retain OTP's caller-selected
  truncation semantics.
- A typed `IoLibError` for malformed format strings, argument
  count/type mismatches, unsupported directives, and field
  specifications OTP has no clause for. The last group is where OTP
  itself raises `badarg` from a failed function-clause match rather
  than from an explicit check: a `~s`/`~c`/`~~` field width below its
  precision (`FieldWidthBelowPrecision`, `io_lib_format:string/6` and
  `char/5` guard on `F >= P`) and a left-adjusted `~n` field
  (`LeftAdjustedNewline`, `newline/4` has a `right` clause only).
  Rendering those rather than erroring would be coercion. It also carries
  `InvalidUnicodeCodepoint { value: Term }` for the owned-`String` conversion
  of unicode `~tc`; the exact arbitrary-precision integer is retained. This is
  not an `io_lib` rejection, and callers needing OTP's raw chardata use
  `format_chardata`. `InvalidOutputChardata { value: Term }` serves the same
  role for an arbitrary pad term that was emitted but cannot form a Rust
  `String`. `MissingIdentityNodeChannel { node }` reports a node that a
  runtime-aware formatter could not map to its live channel.

`~w` and `~p` render all seventeen `Term` variants: the three
integer shapes (`SmallInteger`, `Integer`, `BigInt`), `Float`,
`Atom` (quoted per `erl_scan` rules), `Tuple`, `Nil`, `List`
(proper and improper), `Map`, `Binary`, `BitBinary`,
`NativeRecord`, `Pid`, `Port`, `Reference`, `Export`, and
`NewFun`. See `write.rs::write_term` for the full dispatch.

OTP's pid, port, and reference forms begin with the rendering runtime's
dist-table channel: `<0.42.0>`, `#Port<0.3>`, and `#Ref<0.11.10.9>`.
Reference words follow the channel from highest index to lowest. ETF carries
the canonical node and creation but not this channel. The context-bearing
entry points therefore ask the embedding runtime to resolve the current node
to `0` and a remote node to its append-only atom-table index. They reject an
unknown node. The context-free entry points remain useful for diagnostics but
do not claim exact remote identity text: pids and ports use creation as a
stable marker, and references keep their channel-free ID-word debug form.

### Control sequences (full set from io_lib_format.erl)

`~c ~f ~e ~g ~s ~w ~p ~W ~P ~B ~b ~x ~X ~# ~+ ~n ~i ~~`, plus
the field-width / precision / pad-char / `-` left-adjust
modifiers, the `~*` argument-supplied numeric modifier, and the
`t` (unicode) / `l` (no-string-detection) / `k` (map-key sort)
format modifiers.

`~p`/`~P` are depth-limited pretty-printing (printable-list and
printable-binary detection); `~w`/`~W` are the non-pretty form.

The `k` modifier (`maps_order => ordered`) sorts a map's entries
by key in Erlang standard term order before rendering, via the
canonical `erly_etf::compare_terms` comparator (oracle-backed
against OTP 29). It applies to every term-formatting control
(`~kw`, `~kW`, `~kp`, `~kP`); without `k` the `Term::Map`
iteration order is preserved (OTP's default). The uppercase `K`
modifier, which takes a custom comparator-fun argument, stays
out of scope (see below).

The `t` modifier affects `~c` (no latin1 byte-masking: codepoints
> 255 are rendered as the full Unicode character) and `~s` (a UTF-8
binary argument is decoded as UTF-8 rather than latin1 bytes). Both
behaviors are oracle-covered. The `t` modifier on `~p`/`~P` selects
the `unicode` encoding route in `io_lib_pretty`, which consults
`io:printable_range/0` to pick the printable-list predicate. Under
`PrintableRange::Unicode`, `~tp` treats a wider codepoint set as
printable (e.g. CJK) and renders such lists as `"..."`; under
`PrintableRange::Latin1` (the default), `~tp` is identical to `~p`.
The `chars_limit` half of the `t`-routing (the `T` option's character
budget) is out of scope; the printability-range half is implemented
via `format_with_printable_range`.

Integer data controls (`~b`/`~B`/`~x`/`~X`/`~+`/`~#`) render the full
arbitrary-precision ETF integer by base-256 long division. Plain `~c` likewise
accepts arbitrary-precision integers and applies OTP's exact `band 255`
masking. Numeric control metadata used by a directive, such as dynamic width,
precision, and depth, uses a bounded integer conversion. Metadata ignored by
the eventual control remains an exact integer: `~i` accepts arbitrary integer
width and precision, and `~n` accepts arbitrary integer precision, while still
rejecting non-integers. The second-dot pad slot is deliberately not numeric:
OTP accepts any term, repeats it once per required pad unit, and does not
inspect it when no padding is required; the public chardata surface then
flattens list terms as described above.

### Pretty-print (`~p`/`~P`) layout

The single-line form is faithful: printable lists render as
`"..."` strings, printable binaries as `<<"...">>`, atoms are
quoted per `erl_scan` rules, depth limits truncate to `...`.
Unlimited `~p` and negative-depth `~P` share the stack-safe
compound traversal used by `write`/`~w`. Explicit non-negative
`~P`/`~W` depths use their respective OTP countdowns. At depth 1,
pretty printable lists and binaries truncate before string detection.
Thereafter a printable binary reveals up to four payload bytes per
remaining depth level (`~P` depth 2 shows four, depth 3 shows eight),
then closes the quoted prefix and appends `...` when bytes remain.
Only that visible window is inspected. If it contains a nonprintable
byte, OTP still quotes the printable prefix when the prefix is at
least one byte per remaining depth level; otherwise rendering falls
back to the numeric binary form without quoting the bad byte.
For numeric whole- and bit-binaries, exhausting depth after at least
one component preserves the separator before `...` (`<<0,...>>`);
depth 1 truncates before components (`<<...>>`). A trailing partial
component consumes a depth slot, while a partial-only bit-binary is
complete at depth 2.
Pretty maps check iterator exhaustion before applying the next depth
step, so a one-pair map is complete at `~P` depth 2; `~W` deliberately
retains `io_lib:write`'s different behavior and appends `,...` there.

## Performance budget

Cold-path renderer for protocol I/O text. Workload: rendering a
single `io:format` request's worth of output (kilobytes, not
megabytes). Budget: "don't be embarrassing" -- one linear pass
over the format string and term. Unlimited compound rendering uses
an O(depth) continuation stack; flat tuples, lists, maps, and native
records whose children are leaves render directly without an
O(width) frame allocation. Literal format text is copied in UTF-8
slices between directives rather than decoded and re-encoded one
character at a time. Printable-list and printable-binary detection
scan in place. Field width and precision count Unicode codepoints
without collecting an intermediate character vector;
truncation derives the UTF-8 slice boundary in place. The explicit
`k` map-order modifier is the
one intentional O(width) side allocation because sorting requires an
entry index. Fixed-precision float mantissas preallocate their exact
digit-and-decimal-point buffer, fill it once, and propagate rounding
carry backwards in place; formatting is O(precision) with one
mantissa allocation rather than rebuilding a vector per digit.
Scientific decomposition writes Rust's OTP-matching float forms into
a fixed stack buffer instead of a temporary heap string, and
scientific exponents format directly into the final output. No
quadratic traversal blowups. Big-integer decimal rendering uses
base-256 long division and advances an active-prefix index after each
decimal digit; it does not rescan the magnitude merely to detect
termination. The arithmetic remains quadratic with integer width.
Integer radix prefixes are inserted into the digit buffer in place,
and unpadded integer fields append that buffer directly to the final
output.
Benchmark deferred with trigger per ADR 0015: revisit if a caller
renders large terms on a hot path.

The public surface returns an owned `String` or flattened chardata; it does not
expose a caller-supplied writer. There is therefore no fallible-writer state
or partially committed external output to unwind. A malformed
control or invalid depth argument is rejected before that control's
term traversal; if a later control fails, the private partial
`String` is dropped with the error. Both term rendering and `~s`
chardata flattening are stack-safe and uncapped: the unlimited write
path walks continuation frames, and chardata flattening walks list
cursors on the same kind of heap frame stack.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term`, `TermDescription` (from `erly-etf`) -- the term type its
  signatures speak and the decode-diagnostic shape its error variants
  carry.

## Out of scope

- **`~p`/`~P` multi-line indentation layout** (deferred,
  engineering-bounded). OTP's `io_lib_pretty` runs a
  binary-search depth-fitting machine (`find_upper` /
  `search_depth` / `expand`) to break a term across lines at the
  `line_length` column (default 80) with hanging indentation.
  The single-line form (term fits on one line) is fully faithful
  and produces byte-identical output to OTP's multi-line path
  whenever the rendered term fits within `line_length`. The
  multi-line break algorithm is a self-contained ~400-line
  sub-problem in `io_lib_pretty.erl`; porting it faithfully
  requires the depth-fitting search plus oracle curation for
  wrapping cases. Disproportionate to the rest of the directive
  set for the rendering surface this crate targets (terms that
  fit on one line). The oracle corpus is curated to
  single-line-fitting `~p` cases so the committed fixtures stay
  green; wrapping cases are tracked, not silently passed.
- **Binary `fwrite_bin` / `bwrite` variants** (out-of-domain for
  the rendering surface; the crate returns `String`, callers
  encode). The latin1/unicode encoding-on-output distinction is
  handled inside `format`/`write` via the `t` modifier where it
  affects rendering (e.g. `~tc`).
- **`chars_limit` soft truncation** (deferred,
  engineering-bounded). OTP's `build_limited`
  (`io_lib_format.erl::build_limited/5`) is a parallel code path
  to the unlimited `build_small`: it distributes a character
  budget across the `~p`/`~P`/`~s`/`~W` fields of a single
  format call, calling `control_limited` and `chars_length` to
  apportion and truncate with `...`. It is independent of the
  multi-line pretty-layout (it truncates single-line output
  too). Honest cost: a separate ~150-line sub-problem with its
  own `control_limited` clauses, the `chars_length` accounting,
  and a fresh oracle curve covering the budget boundaries.
  `write_limited`'s *depth* limit (the common case) is
  implemented.
- **`maps_order` `K` comparator modifier** (out-of-domain). The
  uppercase `K` control consumes a comparator-fun argument that
  the sans-io renderer cannot evaluate (a `Term` carries no Rust
  closure). The lowercase `k` modifier (`maps_order => ordered`,
  the ascending-key sort) *is* implemented, via
  `erly_etf::compare_terms` -- see Scope. Only the custom-fun
  `K` variant remains unsupported.
- **Record pretty-printing via a `RecDefFun`** (out-of-domain;
  no record-definition source is available to a sans-io renderer;
  `Term::NativeRecord` renders structurally).
- **`fread` (text-to-term input parsing)** (out-of-domain). OTP's
  `io_lib:fread/2,3` is the inverse direction of `format/2`:
  parse a textual input against a control string into typed
  values, with a continuation-passing variant for stream
  scenarios. Different problem shape (input scanner, not output
  renderer); lives in a different crate when it lands.

## Definition of done

- [x] `format`, `format_chardata`, `write`, `write_limited` public surface.
- [x] Full control-sequence set (single-line `~p`).
- [x] Typed `IoLibError` for malformed input (no coercion).
- [x] Differential oracle against OTP `io_lib:format/2` +
      `io_lib:write/1` (ADR 0008), runs by default on a committed
      fixture (no toolchain needed at test time).
- [x] Unit tests for the API surface and error paths.
- [x] Layer registration in xtask; `check-layers` passes.
- [x] Scope doc (this file).

## Test strategy

**`tests/api.rs`** (39 tests). Per-control-sequence and per-API-entry
happy-path tests for `format`, `write`, and `write_limited`. Covers
all implemented directive groups plus error paths for malformed
format strings, argument count/type mismatches, unsupported
directives, `BadPrecision` variants (`~e`/`~f`/`~g`/`~b`),
`BadModifierArgument` (`~*` with non-integer), rejected `Binary`
prefix for `~x`/`~X`, `FieldValueOverflow` on out-of-range field
widths.
Malformed second-dot pad slots and extreme dynamic width/precision arithmetic
are catch-unwind tested to return typed errors in both debug and release
semantics; field differences use checked arithmetic before repetition or
allocation. Every format call has a cumulative 16,777,216 allocation-unit
output bound. Each scalar text element is one unit; exact terms retained in
chardata are charged for every recursively cloned term node and owned payload
byte, so repeated arbitrary pad terms are rejected before cloning when their
full footprint would cross the bound. Crossing it returns the distinct
`RenderedOutputLimitExceeded` error; `FieldValueOverflow` remains reserved for
numeric values that cannot fit the renderer's `i32` field representation.
The two clause-shaped errors, `FieldWidthBelowPrecision` and
`LeftAdjustedNewline`, are each tested alongside their valid
neighbours -- `~5.3s` and `~-0n` render, `~3.5s` and `~-5n` do not --
because the whole risk in that pair is drawing the line one case
wide.

**`tests/oracle.rs`** (1 test, ADR 0008 differential oracle). Loads
`tests/fixtures/io_lib_oracle.toml` (188 entries) and feeds each
captured scenario through the pure renderers, asserting byte-for-byte text or
term-for-term flattened-chardata equality with the OTP-produced reference
output. Runs by default
(committed fixture; no toolchain needed at test time). Oracle coverage
includes the `t` modifier (`~tc` unicode codepoint, `~ts` UTF-8
binary decode), arbitrary-precision integer data controls and plain `~c`
masking, arbitrary ignored `~i`/`~n` metadata, arbitrary unused and repeated
dynamic pad terms (including flattened nested/empty list pads), `*` precision
(`~.*f`, `~.*e`, `~.*g`), literal pad
char (`~5..0s`), bit-binary rendering via `~w`/`~p`, local-port
rendering via `write`/`~w`/`~p`, the field-width-against-precision
cases that neighbour `FieldWidthBelowPrecision`, and the
local-reference channel and word order, the mixed local
pid/port/reference tuple, and the shortest-round-trip float path behind
`~w`/`~p`/`write` -- the
fixed-vs-scientific notation boundaries, negative zero, and the
subnormal and finite extremes. Fixed-precision float rows cover
half-up ties, carry across the decimal point and whole mantissa, and
negative zero in exponent and general modes. Generated nested-tuples
pin unlimited `write`, `~w`, and single-line `~p` traversal to OTP
output. Explicit
depth-boundary rows distinguish printable list/binary truncation and
pin the printable-binary four-bytes-per-depth boundary alongside the
prefix-versus-numeric decision at every bad-byte threshold and the
numeric whole-/partial-binary separator boundaries, alongside the
intentionally different `~P`/`~W` map exhaustion rules. Regenerate
with `cargo xtask gen-io-lib-oracle`.

**`tests/stack_safety.rs`** (4 tests). An exact nested-container
fixture pins continuation order across records, maps, tuples, proper
lists, and improper tails. A 20,000-level mixed
tuple/list/map/native-record term exercises `write`, `~w`, `~p`, and
negative-depth `~W`/`~P` on a 128 KiB native stack. A separate deep
term pins non-negative truncation and malformed-control/depth
precedence without traversing all of it. A one-million-element flat
tuple guards the width-constant fast path.

The oracle cannot cover the error side of any of this: the probe
captures what OTP rendered, and a `badarg` renders nothing. Those
cases live in `tests/api.rs` against OTP source clauses instead.
The private fixed-precision mantissa test exhaustively compares the
iterative buffer against the direct recursive OTP port over 488,275
small digit/count combinations, including padding, 4/5 ties, 9-runs,
and decimal-point carry.

A port has no Erlang source literal, so the port inputs build their
term from V4_PORT_EXT bytes via `binary_to_term/1`; the probe
evaluates each `args_source` as an expression for that reason. Note
that regenerating can churn the map-valued entries even when their
inputs are untouched -- OTP orders a flatmap's keys by atom index, so
the rendered order tracks the probe process's atom-interning order.
See `docs/upstream-footguns.md`.
