# dreamvm-bif-jiffy

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-bif-jiffy` provides a Rust implementation of the public
`jiffy:encode/{1,2}` and `jiffy:decode/{1,2}` interface. BEAM applications can
use the familiar jiffy EJSON shapes and options without loading jiffy's C NIF.
The reference behavior is jiffy 2.0.1, the version named by the differential
oracle.

This crate converts terms in memory. It does not own a scheduler, perform I/O,
or expose the C NIF ABI.

## EJSON mapping

Encoding accepts the values jiffy accepts:

| EJSON term | JSON value |
| --- | --- |
| `true`, `false`, `null` | the corresponding literal |
| integer or bignum | a decimal number |
| float | a JSON number |
| UTF-8 binary | a string |
| any other atom | a string containing the atom name |
| proper list | an array |
| map | an object |
| `{[{Key, Value}, ...]}` | an order-preserving object |
| `{json, IoData}` | the supplied JSON bytes, inserted verbatim |

Integer and float object keys are converted to strings. An improper list is
encoded up to its improper tail. A binary containing invalid UTF-8 raises
`{invalid_string, Binary}` unless `force_utf8` is enabled.

Decoding accepts a binary or iolist. Strings become binaries, arrays become
proper lists, and numbers retain the source distinction between integers and
floats. Integers outside the signed 64-bit range become bignums rather than
losing precision.

By default an object becomes `{[{Key, Value}, ...]}` with binary keys. This
preserves document order and duplicate keys. `return_maps` instead returns a
map, where duplicate keys follow map last-write-wins behavior.

The mapping is intentionally asymmetric for atoms. For example, `#{foo => 1}`
encodes as `{"foo":1}` and decodes with `return_maps` as
`#{<<"foo">> => 1}`.

## Options

`encode/2` accepts:

- `uescape`;
- `pretty`;
- `force_utf8`;
- `use_nil`;
- `escape_forward_slashes`;
- `{bytes_per_red, N}` and `{bytes_per_iter, N}`.

`decode/2` accepts:

- `return_maps`;
- `use_nil` and `{null_term, Term}`;
- `return_trailer`;
- `dedupe_keys`;
- `copy_strings`;
- `{bytes_per_red, N}` and `{bytes_per_iter, N}`.

Unknown or malformed options raise `badarg`, as do `{null_term, T}` with a
non-atom `T` and a byte-count option that is not a 32-bit non-negative integer.
Like jiffy's wrapper, `decode/2` raises `function_clause` when the options are
not a list and accepts an improper list, ignoring everything from its tail;
`encode/2` raises `badarg` for both. Decode data that is neither a binary nor a
list raises `function_clause`; bad content inside an iolist raises `badarg`.
`copy_strings` has no observable effect because DREAM already creates owned
binaries.

Encode and decode use the byte-count options to set their resumable slice size.
The default is ten bytes per reduction; `bytes_per_iter` is converted using
jiffy's 4,000-reduction iteration size. Zero clamps to one, and when an option
appears more than once the last value wins.

## Errors

Jiffy's Erlang wrapper raises the inner reason returned by its NIF. DREAM uses
the same error class and reason shapes:

| Failure | Reason |
| --- | --- |
| non-UTF-8 string without `force_utf8` | `{invalid_string, Binary}` |
| malformed EJSON object member | `{invalid_object_member, Item}` or `{invalid_object_member_arity, Item}` |
| unsupported object key | `{invalid_object_member_key, Key}` |
| unsupported EJSON term | `{invalid_ejson, Term}` |
| non-iodata decode input | `function_clause` |
| unrecognized or malformed option | `badarg` |
| floating-point overflow | `{range, SourceBinary}` |
| incomplete JSON | `{Position, truncated_json}` |
| trailing data | `{Position, invalid_trailing_data}` |
| malformed literal, string, number, or structure | `{Position, FaultAtom}` |

`FaultAtom` distinguishes `invalid_literal`, `invalid_string`,
`invalid_number`, and `invalid_json`. `Position` is jiffy's one-based byte
position. The resumable parser carries token and container state across
scheduler turns, so it reports a late fault without re-reading the prefix.

## Implementation

The ordinary provider has no migration selector. All four MFAs use lexical
continuations that retain only opaque process-root and map-snapshot IDs plus
host JSON state. Scalar projection, map traversal, canonical last-write-wins
map construction, return publication, and late structured exceptions execute
through the scheduler's exact destination. A resume that fails
with an allocation or destination error retires the continuation and its roots;
it is never replayed. Process
exit drops the continuation, snapshots, and process-owned root slab together;
no raw term or detached heap owner crosses a slice boundary. The raw owning-term
encoder, decoder, callbacks, and registry have been deleted.

Bounded synchronous encoding reuses one immutable term read loan. Its compact
scalar and header projections borrow canonical atoms and preserve the actual
source pin. Unary object wrappers project their member list with the header;
list walks keep one original source through their bounded visitor. Literal
reads check public starts without creating Area admissions;
byte reads validate the original binary window. ASCII strings copy as one
quoted run when no escape is required. A bounded stack cache reuses completed
small encoded ranges for physically shared values and complete EJSON members
within that same read.
An opaque identity hash selects a bounded table probe; every hit still checks
exact coordinates and a typed text, value or member context. Members and
compound values also preserve their effective pretty-print indentation.
Immediate coordinates skip the cache probe;
source coordinates retire before result installation can collect the heap.
Capacity, work, unsupported shape and structured error cases retain the resumable encoder without publishing partial
output. Flat-map enumeration preserves physical key order; other map shapes
keep the ordinary continuation.

Bounded decoding retains one parsed operation sequence and byte arena through
Young-tail refusal. Integer tokens accumulate during their grammar scan;
values outside the signed range retain the original decimal bignum path.
Dense cohorts of inline strings share one cursor admission and accounting
update using the existing parsed size facts. One fallibly admitted word buffer
holds their unpublished coordinates and the value stack for that write; larger
strings keep the ordinary leased-binary path. Array and EJSON member-list construction qualify complete
field cohorts under the common cursor, preserving order and transactional
rollback. Range-fault tracking is retained only where duplicate-key removal can
discard that fault; other range failures return to the ordinary parser and
exception continuation.

Decoding is a port of the state machine in jiffy 2.0.1's `decoder.c`
(`parser.rs`), so accepted documents, error kinds, and error positions match the
NIF. It keeps container nesting on a heap stack, so depth is bounded only by
memory, and emits one event per scalar, member name, or closed container. The
continuation folds each event into a stack of built values, which means a
document is never held as a second value tree. A slice ends after
`bytes_per_red * 4000` bytes or 4,000 events, whichever comes first; a single
string or number token is scanned in one step.

`return_maps` keeps every object member on that stack until the object closes,
then calls the term layer's canonical sorted-map constructor so duplicate keys
retain last-write-wins behavior. That construction is one operation with
`O(m log m)` sorting work for `m` members. With `dedupe_keys`, the parser keeps
each open object's member names to drop all but the last occurrence of a
repeated name when the object closes. A number beyond a finite double does not
stop the parse; the call raises `{range, Text}` after the whole document proved
valid, as jiffy's wrapper does.

Finite floats are written with the same shortest round-trip layout as jiffy's
bundled Ryu (`dreamvm_term::format_float`): `1.0`, `1.0e300`, `1.0e-5`, with
`-0.0` written as `0.0`. The same spelling is used for float object keys.

The provider registers the four MFAs through the canonical `#[bif]` inventory.
These exports are runtime integration seams, not part of the application-facing
Rust SDK.

## Verification

- Selected tests cover opaque-root admission, retryable destination rejection,
  stale snapshot rejection, allocation conservation, and process exit between
  slices.
- Real-BEAM scheduler tests prove that a sibling process runs during large
  encode and decode calls with `{bytes_per_red, 1}`. Tail-call, catch, and
  spawned-target cases cover the continuation's control-flow edges.
- The real-BEAM CLI differential compares a deterministic encode/decode subset
  with OTP's `json` module. The selected provider's unit tests cover lexical
  ownership and structured error construction. Exact selected-path replay of
  the jiffy 2.0.1 NIF error corpus remains an integration gate.
- `tests/oracles/jiffy_oracle.toml` retains the pinned input and expected-value
  corpus for regeneration and review.
- `cargo xtask gen-jiffy-oracle` builds the pinned jiffy source and regenerates
  driveable oracle rows when the required Erlang and C toolchains are present.
- The NIF performance rig exercises encode/decode throughput.

Run `cargo nextest run -p dreamvm-bif-jiffy` for focused local validation.
Follow the [working loop](../process/loop.md) for checkpoint and integration
validation. Changes to observable behavior require a real-jiffy differential,
not only a constructed expected value.

## Dependencies and boundaries

- `dreamvm-term` supplies resident term projection and construction;
- `dreamvm-error` supplies BIF exceptions;
- `dreamvm-bif-macro` and `dreamvm-bif-traits` supply BIF registration;
- `num-bigint` supports exact decimal conversion outside the machine range;
- `erly-symbols` supplies canonical atom identity;
- `inventory` collects the BIF registrations.

The crate must not depend on the interpreter, scheduler, I/O stack, or an async
runtime. Those layers depend on this crate, not the other way around.
