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
plus a slice of `erly_etf::Term` arguments; output is a rendered
`String`. The crate decides nothing about *where* the output
goes -- it is a pure renderer, the inverse of the `erly-etf`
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
  the full control-sequence set against the argument list.
- `write(term: &Term) -> String` -- `io_lib:write/1`: the
  canonical non-pretty term rendering (`~w` form), no depth limit.
- `write_limited(term: &Term, depth: i32) -> String` --
  `io_lib:write/2`: depth-limited `~w` form. `depth < 0` means
  unlimited; `depth == 0` renders `"..."`.
- A typed `IoLibError` for malformed format strings, argument
  count/type mismatches, and unsupported directives.

`~w` and `~p` render every `Term` variant: integers, floats,
atoms (quoted per `erl_scan` rules), tuples, lists (proper and
improper), maps, binaries, bit-strings (`NativeRecord`, `BitBinary`,
`Pid`, `Port`, `Reference`, `NewFun`, `Export`, `AtomCacheRef` all
render structurally). See `write.rs::write_term` for the full
dispatch.

### Control sequences (full set from io_lib_format.erl)

`~c ~f ~e ~g ~s ~w ~p ~W ~P ~B ~b ~x ~X ~# ~+ ~n ~i ~~`, plus
the field-width / precision / pad-char / `-` left-adjust
modifiers, the `~*` argument-supplied numeric modifier, and the
`t` (unicode) / `l` (no-string-detection) format modifiers.

`~p`/`~P` are depth-limited pretty-printing (printable-list and
printable-binary detection); `~w`/`~W` are the non-pretty form.

The `t` modifier affects `~c` (no latin1 byte-masking: codepoints
> 255 are rendered as the full Unicode character) and `~s` (a UTF-8
binary argument is decoded as UTF-8 rather than latin1 bytes). Both
behaviors are oracle-covered. The `t` modifier on `~p`/`~tp` only
changes printability detection when a `chars_limit` (`T`) is set;
since `chars_limit` is out of scope here, `~tp` behaves identically
to `~p` in this crate's output.

### Pretty-print (`~p`/`~P`) layout

The single-line form is faithful: printable lists render as
`"..."` strings, printable binaries as `<<"...">>`, atoms are
quoted per `erl_scan` rules, depth limits truncate to `...`.

## Performance budget

Cold-path renderer for protocol I/O text. Workload: rendering a
single `io:format` request's worth of output (kilobytes, not
megabytes). Budget: "don't be embarrassing" -- single linear
pass over the format string and a recursive walk of the term;
no quadratic blowups. Benchmark deferred with trigger per ADR
0015: revisit if a consumer renders large terms on a hot path.

## Out of scope

- **`~p`/`~P` multi-line indentation layout** (deferred,
  engineering-bounded). OTP's `io_lib_pretty` runs a
  binary-search depth-fitting machine (`find_upper` /
  `search_depth` / `expand`) to break a term across lines at the
  `line_length` column (default 80) with hanging indentation.
  The single-line form (term fits on one line) is fully faithful
  and is what `io:format` output text needs in practice. The
  multi-line break algorithm is a self-contained ~400-line
  sub-problem; reproducing it byte-for-byte is deferred with a
  concrete reason (disproportionate to the rest of the directive
  set) rather than out-of-domain. When a consumer needs wrapped
  output, the layout machine is the forcing function. The oracle
  corpus is curated to single-line-fitting `~p` cases so the
  committed fixtures stay green; wrapping cases are tracked, not
  silently passed.
- **Binary `fwrite_bin` / `bwrite` variants** (out-of-domain for
  the rendering surface; the crate returns `String`, callers
  encode). The latin1/unicode encoding-on-output distinction is
  handled inside `format`/`write` via the `t` modifier where it
  affects rendering (e.g. `~tc`).
- **`chars_limit` soft truncation** (deferred). OTP's
  `build_limited` distributes a character budget across `~p`/`~s`
  fields and inserts `...`. Tied to the same pretty-layout
  machinery; deferred with it. `write_limited`'s *depth* limit
  (the common case) is implemented.
- **`maps_order` `K` comparator modifier** (deferred). Requires a
  comparator-fun argument; `Term::Map` carries entries in decode
  order, which is what the default (`undefined`) renders. Lowercase
  `k` is accepted as the ordered/default no-op.
- **Record pretty-printing via a `RecDefFun`** (out-of-domain;
  no record-definition source is available to a sans-io renderer;
  `Term::NativeRecord` renders structurally).

## Definition of done

- [x] `format`, `write`, `write_limited` public surface.
- [x] Full control-sequence set (single-line `~p`).
- [x] Typed `IoLibError` for malformed input (no coercion).
- [x] Differential oracle against OTP `io_lib:format/2` +
      `io_lib:write/1` (ADR 0008), self-skipping without a
      toolchain.
- [x] Unit tests for the API surface and error paths.
- [x] Layer registration in xtask; `check-layers` passes.
- [x] Scope doc (this file).

## Test strategy

**`tests/api.rs`** (21 tests). Per-control-sequence and per-API-entry
happy-path tests for `format`, `write`, and `write_limited`. Covers
all implemented directive groups plus error paths for malformed
format strings, argument count/type mismatches, unsupported
directives, `BadPrecision` variants (`~e`/`~f`/`~g`/`~b`),
`BadModifierArgument` (`~*` with non-integer), rejected `Binary`
prefix for `~x`/`~X`, `FieldValueOverflow` on out-of-range field
widths, and `ChardataDepthExceeded` on deeply nested iolist args.

**`tests/oracle.rs`** (1 test, ADR 0008 differential oracle). Loads
`tests/fixtures/io_lib_oracle.toml` (74 entries) and feeds each
captured scenario through the pure renderers, asserting byte-for-byte
equality with the OTP-produced reference output. Runs by default
(committed fixture; no toolchain needed at test time). Oracle coverage
includes the `t` modifier (`~tc` unicode codepoint, `~ts` UTF-8
binary decode), `*` precision (`~.*f`, `~.*e`, `~.*g`), literal pad
char (`~5..0s`), and bit-binary rendering via `~w`/`~p`. Regenerate
with `cargo xtask gen-io-lib-oracle`.
