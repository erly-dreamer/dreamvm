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

Unknown, malformed, or improper option lists raise `badarg`. The byte-count
options validate a non-negative integer. `copy_strings` has no observable
effect because DREAM already creates owned binaries.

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
through the scheduler's exact destination. Allocation or destination failure
keeps the current continuation task and its source roots retryable. Process
exit drops the continuation, snapshots, and process-owned root slab together;
no raw term or detached heap owner crosses a slice boundary. The raw owning-term
encoder, decoder, callbacks, and registry have been deleted.

`return_maps` preserves every object member until the object closes, then calls
the term layer's canonical sorted-map constructor so duplicate keys retain
last-write-wins behavior. Parsing that object is sliced, but this final map
construction is one operation with `O(m log m)` sorting work for `m` members.
Likewise, scanning a numeric token is sliced, while converting its completed
digits to a bignum or float is one `O(d)` operation for `d` digits. With
`dedupe_keys`, each completed key is hashed from its borrowed binary bytes and
only its first occurrence is copied into the seen-key set. That first insertion
is one `O(k)` operation for `k` key bytes. Removing these remaining indivisible
steps requires resumable numeric and map builders, plus incremental key
hashing, rather than a second JSON value tree here.

The one known value-level formatting difference is finite floats: DREAM uses
`serde_json`'s ryu formatter, while jiffy uses its own variant. Some equivalent
numbers therefore have different JSON spellings, such as exponent notation
versus a full decimal form.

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
- `serde_json` supplies the float formatter; `serde` is used by the test oracle;
- `num-bigint`, `num-traits`, and `itoa` support exact number conversion;
- `erly-symbols` supplies canonical atom identity;
- `inventory` collects the BIF registrations.

The crate must not depend on the interpreter, scheduler, I/O stack, or an async
runtime. Those layers depend on this crate, not the other way around.
