# dreamvm-liveview

Layer: 10. The crate consumes the public `dreamvm-native` SDK; procedural macros
live in `dreamvm-liveview-macro`.

## Scope and ownership

Typed Rust callbacks run on Phoenix's original static-render/channel process.
Phoenix owns the Socket, persistent assigns, change tracking, render/comprehension
fingerprint trees, navigation, transport and lifecycle. An immutable `OnceLock`
hash index over `inventory` registrations resolves compiled callbacks in `O(1)`
with zero per-call `String` allocations; no Rust view-state registry exists, and
internal VM hook registrations stay hidden under `#[doc(hidden)]`.

The companion source and normalized BEAM fixture implement the real Phoenix
adapter. The public [guide](../guides/phoenix-liveview.md) explains authoring;
[structural design](../design/rust-liveview-structural-components.md) owns resource
and acceptance constraints. Framework source is pinned by the existing
[runtime contract](../design/rust-liveview.md); newer consumer locks require their
own structural/browser qualification and do not silently replace historical fixtures.

## Typed values and prepared rendering

`Assigns` derives named records through `Field`. Nested input accepts exact static
atom or binary schema keys through `read_named_field`; duplicate aliases refuse,
missing required fields fail and optional absence/nil remains `None`. Each alias
lookup shares the input candidate ledger. Root socket input and all record
output remain atom-keyed; no input key is interned. The vocabulary includes
strict `i64`, `String`, `bool`, bounded records, `Option`, `Component<A>` and `KeyedRows<A>`.
`ComponentAssigns` selects a child's compiled template. Optional records accept
missing fields and explicit nil on input; socket output writes explicit nil to
clear prior presence. Native SDK `Encode`/`Decode` on structural wrappers preserves
these same values and canonical integer/text row keys. `LiveEvent` uses the native
codec's snake-case tag naming; paired explicit rename attributes must agree.
Browser params/events carry `String`s, which handlers parse explicitly.

`heex!` supports escaped text and complete contextual attributes. HTML booleans
omit the complete attribute when false. `InternalRoute` rejects external or
ambiguous request targets. SVG numeric/`ViewBox`/`Translate` values are checked finite
text. The macro rejects executable/raw-text elements and foreign-content contexts;
assets belong in the application layout. Fragment root metadata stays false:
lexical HTML balance does not prove browser tree shape.

`heex_svg!` selects SVG outer context for fragment components and rows without a
wrapper. `Template` and opaque prepared values retain `Html`/`Svg` context; generated
content slots validate `Html`/`Svg`/`TextOnly` before publication. `TextOnly` enforces
SVG `title`/`desc` scalar content even through custom `RenderField` forwarding. Empty
rows retain context; absent options clear safely. `LiveView` template publication
and projection both require `Html` outer context, including all-static roots.
Mismatches return `InvalidContext` without changing Phoenix descriptors or owners.

`InternalRoute` preserves encoded query/fragment data, including encoded backslash
in query keys and values, under its existing size bound. Raw backslash, raw/encoded
ASCII controls and encoded path slash/backslash remain rejected. Validation does
not decode or normalize the route. The structural design's
[query/fragment contract](../design/rust-liveview-structural-components.md#internalroute-query-and-fragment-data-coverage)
owns the component distinction and stock/browser acceptance.

One native render invocation eagerly prepares all selected subtrees under one
`ProjectionBudget`. Child closures never call Rust again. The companion turns
prepared values into actual `Rendered`/`Comprehension` structures and BEAM closures.
A keyed row uses one canonical bounded row snapshot variable; Phoenix computes
`vars_changed`, and the closure returns complete prepared dynamics for a changed
row or nil slots for an unchanged row. Empty optional content is an empty binary;
Elixir nil exclusively means reuse during tracking. Untracked renders are complete.

## Bounds and projection

Input and output callback phases have distinct operation-wide ledgers. A complete
native render has one ledger spanning field projection, row snapshots, escaping,
descriptor metadata and output. No field/row/child closure resets it. Defaults:
logical depth 16, nodes 65,536, rows 1,024, visible/final binary 65,536 bytes,
aggregate 1,048,576 bytes, individual lookup 4,096 candidates and shared 262,144
candidate pairs. A six-field 1,024-row fixture qualifies feasible admission.
Resource acceptance separately bounds complete cold native preparation and
observed sibling gaps during full Adapter preparation/closure evaluation in the
canonical test profile. Single scheduler topology does not promise physical
same-thread placement. Full first-preparation latency is reported separately;
the [resource contract](../design/rust-liveview-structural-components.md#reviewed-resource-contract-amendment)
retains the unmet former 100 ms full-path target and its optimization trigger.

`MapValueRef` reads directly from `TurnRead` and `OverflowScratch`, checking
visible binary length before copying and charging actual admitted map cohorts
through `MapLookupBudget`. Proper lists use an iterative visitor: cons tails do
not deepen logical nesting or the Rust stack. Malformed shape, work/size refusal,
allocation refusal and source rejection are distinct Rust errors; malformed
linked inputs retain the adapter's `badarg` mapping.

## Callbacks and host bridge

`LiveView` mount receives bounded params, session and framework `connect_params`
(empty during dead render), plus a read-only `ViewCtx` with actual `Pid`/connected
state and the shared input budget. Event/info/params callbacks receive owned
temporary assigns. `Ready` publishes final assigns/effects and, for events, an
optional acknowledgement. `Host` carries only a request and finite continuation;
temporary UI mutation is discarded and no intermediate push/navigation is applied.
Resume returns `ViewReady` directly, so each callback has at most one host exchange.

`HostProtocol` fixes at most eight compiled `HostService` names/deadlines (positive
whole milliseconds through `u32::MAX`, matching OTP receive-after) and a pure
request-to-index selector; the default selects index zero. Invalid lists, names,
deadlines or indices fail before publication. Its `Request` is both bounded
`Field` and native `Request` with the same `Reply`. The BEAM companion constructs
`{self(), request}`, calls ordinary `GenServer.call`, and resumes exactly once on
result/host failure, or zero times after caller/VM termination. `HostEnvelope<Q>`
implements `Encode`/`Decode`/`Request` and passes naturally into a typed native
service. The service captures app capability, answers bounded admission or
published projections, and uses its existing `send`/`monitor`/`DOWN` owners for channel
notifications/subscription cleanup. Timeouts cannot disprove accepted app work.
Authentication, replay/idempotency, priority cleanup admission and app claims remain
application protocol responsibilities. No generic host-runtime hook is added.

`handle_params` uses Phoenix's lifecycle and connected state. `ViewEffects` applies
`push_event` plus at most one checked `push_patch`/`push_navigate` through framework
functions. Protected adapter identity/connection assigns cannot be overwritten.

## Boundaries and fixture maintenance

No stateful `LiveComponent`/CID, streams, uploads, arbitrary expression/slot language,
raw HTML or arbitrary dynamic URL/style/script context is exposed. Endpoint/router,
root layout, production packaging, auth/origin/CSRF and transport budgets belong to
the application. The web protocol remains stock Phoenix LiveSocket.

Compile `sources/dreamvm_liveview_adapter.ex` with pinned Elixir/OTP into its committed
fixture, then run `cargo xtask normalize-fixture-paths` and `cargo xtask gen-fixtures`.
The source compiles without Phoenix on its own code path. Actual qualification still uses
ordinary independently authored HEEx on stock OTP and the Rust component consumer
on DREAM; shared handcrafted descriptors are not an independent semantic oracle.

## Verification

```console
cargo nextest run -p dreamvm-liveview
cargo test -p dreamvm-liveview --doc doc_pages
```

The `doc_pages` doctest compiles the `rust` blocks in the
[Phoenix LiveView guide](../guides/phoenix-liveview.md).
