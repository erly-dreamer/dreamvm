# Structural Rust LiveView components

Status: Implemented with independently qualified structural, host, browser and
resource boundaries. The [authoring guide](../guides/phoenix-liveview.md) and crate
scopes describe the implemented API; illustrative syntax below records design intent.
Documentation classification: public API and maintainer contract.

## Outcome and authorities

A Rust LiveView can render typed attributes, stateless child components, an
optional child and keyed rows through the original Phoenix renderer. Phoenix
retains the socket, assigns, callback process, change tracking, comprehension
diffing, navigation and transport. Rust owns bounded projection and typed
application callbacks. There is no retained Rust view state or second DOM
protocol.

This extends [the current flat contract](rust-liveview.md). Read the scopes for
[dreamvm-liveview](../crates/dreamvm-liveview.md),
[its macro](../crates/dreamvm-liveview-macro.md),
[dreamvm-core-heap](../crates/dreamvm-core-heap.md) and
[the public SDK](../crates/dreamvm.md). The current scoped term and
same-pid process contracts remain authoritative. This document is self-contained;
its API is useful to ordinary embedded applications, with no application-specific
operation, identity or evidence type.

Framework semantics are pinned to LiveView 1.1.30 and Phoenix 1.8.9. Primary
sources are the pinned [engine](https://raw.githubusercontent.com/phoenixframework/phoenix_live_view/v1.1.30/lib/phoenix_live_view/engine.ex)
and [diff engine](https://raw.githubusercontent.com/phoenixframework/phoenix_live_view/v1.1.30/lib/phoenix_live_view/diff.ex).
Source inspection establishes the encoding; independently authored stock-OTP HEEx
and DREAM consumers qualify its structural, wire and browser behavior.

A production consumer may select a newer patched Phoenix dependency graph.
Qualify that exact locked graph independently against this structural contract,
including its engine/comprehension source and real browser behavior; compatibility
is not inferred from matching major/minor versions. Such consumer qualification
does not silently replace DREAM's historical 1.1.30 oracle, global fixture graph
or acceptance locks. Any workspace-wide dependency/fixture change is a separate
explicitly reviewed update.

Stock LiveView 1.1.33 has an independently reproduced rapid-navigation ordering
failure when a server canonical patch overlaps client patches. The
[upstream footgun](../process/upstream-footguns.md#phoenix-rapid-navigation-with-a-server-canonical-patch)
records the ordinary HEEx reproduction and transport/control matrix. It does not
justify changing this SDK's descriptors or historical oracle.

## Authoring and types

The following is proposed Rust syntax, not a compiling example of today's API:

```rust
#[derive(Assigns)]
struct Page {
    title: String,
    busy: bool,
    destination: InternalRoute,
    detail: Option<Component<Detail>>,
    rows: KeyedRows<Row>,
}

heex!(Page, r#"<main>
  <a href={@destination}>{@title}</a>
  <button disabled={@busy} phx-click="refresh">Refresh</button>
  {@detail}<table><tbody>{@rows}</tbody></table>
</main>"#)
```

`Component<A>` contains typed assigns and selects one immutable compiled
`Template<A>` through a `ComponentAssigns` trait. It is stateless composition,
not Phoenix.LiveComponent and not a CID. The component's type fixes its template;
ordinary optional presence handles conditional content. A different child type
has a different static fingerprint. No arbitrary runtime template identifier is
accepted from client input.

`KeyedRows<A>` contains one row component type and an ordered finite collection
of `(RowKey, A)`. `RowKey` initially supports exact signed integers and bounded
UTF-8 strings, preserving the distinction between the two. Its checked
constructor rejects duplicate keys and excess rows. Rendering preserves supplied
order. Keys identify rows within that comprehension, not across unrelated slots.
The application supplies stable DOM ids when identity and focus require them;
a comprehension key alone is not a general DOM-id contract.

`#[derive(Assigns)]` generates the existing declared-field protocol for nested
records, `Component<A>`, `Option<Component<A>>`, `KeyedRows<A>` and the existing
scalar fields. Records are atom-keyed maps of compile-time known field names;
options encode as Elixir nil or the record; row sequences are proper lists of
`{key, record}`. Empty proper lists remain BEAM nil-list, distinct from the
Elixir nil atom. Derived fields do not accept arbitrary unbounded Vec or map
values. Recursive type definitions do not override runtime depth limits.

There is no expression language, `if`/`for` syntax, slot DSL or safe-HTML string.
`{@field}` in text selects a typed text/component/optional/rows field. Attribute
fields have separate generated typed encoders; a component cannot appear inside
an attribute. Unsupported positions fail at macro expansion with the field and
HTML context in the diagnostic.

## Nested browser records and known schema keys

Status: Implemented after independent design and code review; qualified through
actual native callbacks and independent stock HEEx/DREAM browser consumers.
Classification: public input behavior and maintainer contract; output encodings
and runtime ownership remain unchanged.

An ordinary Phoenix form named `draft[label]` produces a binary-keyed nested
map, such as `%{"draft" => %{"label" => "selected"}}`. LiveEvent's generated
browser decoder finds the outer binary key through `Payload::get`. Before this
extension, derived Assigns `Field::read` selected only atom-keyed child fields.
A required String then failed `Field::missing` before the callback ran. It did
not become an empty String or a successful empty record. An actual linked
callback regression reproduced the working atom-keyed nested record and the
rejected browser-keyed form record through the same registered handler.

### Selected narrow surface

`read_named_field<T: Field>(value, key: &'static str, budget)` sits beside the
existing strict `read_atom_field`; generated Assigns `Field::read` uses it for
each declared canonical field. A nested record accepts either the
compile-time atom key or a UTF-8 binary key with those exact canonical bytes.
This uses the metered atom/binary lookup methods and shared
MapLookupBudget. No map copy, second codec, reflection registry, term owner,
browser-specific assign type or application flattening is introduced.

| Declared field membership | Result |
| --- | --- |
| Atom key only | Decode its value with the existing Field implementation |
| Binary key only | Decode its value with the same Field implementation |
| Both aliases present with admitted lookups/value | Reject InvalidField, even when values are equal or nil |
| Neither alias present | Use existing Field::missing: required fields fail, Option is None |

Existing field/lookup errors retain precedence when decoding the first alias or
admitting a later lookup fails. In particular, malformed/over-budget values or
an exhausted candidate ledger may refuse before duplicate classification; no
partially decoded result is published.

Mixed atom/binary spellings for different declared fields are accepted; they
do not make a field ambiguous. Unknown keys remain ignored, with the existing
per-lookup and aggregate candidate admission. A malformed present value never
falls back to another alias or a missing/default value. Explicit nil retains
Option's existing meaning; nonoptional nil, wrong types and nonmap records
remain invalid. There is no new implicit empty/default policy or numeric/bool
coercion. Browser numbers and checkbox values remain Strings for application
validation. A record containing only optional fields still requires a map.

The root socket `Assigns::decode` and `Payload::assign` remain atom-keyed;
`Payload::get` remains binary-keyed. Native enum tags/outer records keep their
existing protocol. The extension is the nested named record's Field reader,
including nesting through Option/Component/rows. Writers continue emitting only
the current compile-time atom-keyed records, with explicit nil for socket removal.
Native Encode omission of None remains accepted on input. No untrusted key or
input String is interned as an atom; only generated static schema names use the
existing atom lookup.

For each declared field, first look up/decode the atom alias, then look up the
binary alias. If the atom was present, the binary callback checks presence only
and never decodes a second value. Refuse a duplicate alias before publishing the
enclosing result; at most one value is decoded. Each lookup charges its actual
admitted cohort to the original phase ledger, including misses. A field may
therefore consume two cohorts, rather than reserving a maximum or resetting the
budget. A previously decoded atom value can be discarded on later ambiguity or
admission refusal; its work/bytes remain charged. Existing byte/node/depth/row
limits remain unchanged, and no scoped map/value loan escapes either callback.

### Qualification

- Extend the causal linked-callback regression to real nested schemas, native
  and browser aliases, disjoint mixed fields, missing optional/required values,
  explicit nil, malformed map/field shape, case-sensitive canonical names and
  duplicate aliases (including equal values). Assert refusal before handler
  execution and unchanged native output encoding.
- Use actual native callback projection with deliberately low candidate, byte,
  node and depth limits to prove both alias cohorts share one ledger and value
  copying remains bounded. Re-run the existing feasible 1024-row/six-field case
  and tracking/projection consumers without changing ceilings. Verify caller
  process identity through the existing original-PID/host boundary.
- Add an independently authored ordinary stock HEEx nested form to Tokenboard
  and a typed nested Draft in its Rust consumer. Submit real managed
  `draft[label]` and deeper `draft[limits][count]` inputs over WebSocket and forced
  long polling; compare resulting decoded values, escaping and unchanged
  original-channel PID. Retain form recovery, navigation and owned retirement
  checks. The stock oracle constructs no DREAM descriptors and performs normal
  Phoenix parameter decoding. Browser JSON cannot encode atom-key aliases;
  mixed/ambiguous protocol inputs remain native-boundary negative tests.

The focused linked-callback tests qualify alias/missing/shape refusal before the
handler and exact shared-ledger limits. The unchanged six-field 1024-row test
remains admitted. Independently authored stock HEEx and DREAM Chromium journeys
submit the nested forms over WebSocket and forced long polling; required/deep
Strings, explicit application numeric parsing, optional checkbox absence/presence,
escaped output and original PID match. Existing wire HTML comparisons, keyed DOM
identity, navigation/reconnect and owned channel/VM retirement checks also pass.
JSON cannot supply atom-key aliases, so ambiguity remains qualified at the real
native callback boundary rather than attributed to browser coverage.

## Contextual attributes

Replace the flat lexical brace scan with a small HTML/SVG tokenizer. It must
track element names, namespace, raw-text state, attribute names and quote state;
merely rejecting every `<title` loses valid SVG tooltips. Existing escaping stays
centralized in the HTML module. Static markup remains application source.

An attribute dynamic occupies the complete attribute (`name={@field}`), allowing
the dynamic slot to include its whitespace/name/quotes. Text is always escaped.
Initial dynamic contexts are explicitly enumerated:

| Context | Required Rust value and encoding |
| --- | --- |
| Text, including SVG `text` and `title` | Escaped String, i64 or bool |
| `id`, `class`, `title`, input `name`/`value`, `aria-*`, `data-*`, `phx-value-*` | Escaped scalar in double quotes |
| Enumerated HTML boolean attributes such as disabled/checked/selected/required/multiple/readonly | bool: true emits the whole presence attribute, false emits empty binary |
| Link `href`, form `action`, LiveView navigation destination | `InternalRoute`, then quoted HTML escaping |
| SVG x/y/x1/y1/x2/y2/width/height/cx/cy/r/rx/ry | Finite `SvgNumber` and canonical numeric output |
| SVG viewBox | `ViewBox { x, y, width, height }`, four checked finite numbers |
| SVG transform | `Translate { x, y }`, emitting only translate(x y) |

`aria-*` booleans are textual true/false, not HTML presence booleans. The tokenizer
uses explicit name sets for non-prefix contexts; allowing all SVG attributes
would admit executable URL contexts. Dynamic `style`, `srcdoc`, `on*`, script and
style content, arbitrary URL attributes and `javascript:` are rejected. Static
`phx-click`/`phx-change`/`phx-submit` event names are allowed; dynamic event names
and dynamic attribute names are outside the subset. SVG palette changes use static
CSS classes chosen by a closed Rust enum; dynamic fill/stroke/style strings are
not supported. Dynamic SVG paths/points, rotations and transforms other than Translate
require a separate context extension or projection into the supported absolute
coordinates; do not silently accept arbitrary geometry strings. Other phx attributes enter
only through reviewed explicit contexts. No arbitrary attribute spread exists.

`InternalRoute::parse` accepts bounded same-origin absolute-path routes beginning
with one slash, plus an optional query and fragment. It rejects network-path
references, scheme/authority, raw backslash, raw ASCII controls/spaces and malformed
percent escapes. Construction from path segments percent-encodes segments; parsing
validates already encoded input. It rejects encoded ASCII controls everywhere
and encoded slash/backslash in the path. Encoded backslash remains data in query
and fragment, following the
[component policy](#internalroute-query-and-fragment-data-coverage). HTML escaping is a final separate step.
This is a navigation value, never an authorization capability. Production apps
still authorize the destination.

The supported grammar rejects script/style/xmp/iframe/noembed/noframes/plaintext,
noscript and math elements in every namespace, including static bodies. Assets
belong in the ordinary application layout. SVG uses an explicit geometry/text
element allowlist; title/desc contain text only, with no children. foreignObject,
MathML and HTML breakout content are unsupported. Self-closing non-void HTML is
rejected: browsers ignore its slash. This avoids pretending the narrow tokenizer
implements HTML script double-escaping or foreign-content parsing.

## SVG fragment component context

Status: Current; implemented after independent design review and qualified by
focused Rust/native and independent stock/browser consumers.
Classification: public API, public behavior and maintainer contract.

The current tokenizer starts each `heex!` invocation in HTML context. A complete
`<svg>` switches its static descendants to SVG, but a separately compiled `<g>`
or `<line>` component cannot inherit that context. There is no supported SVG
fragment authoring surface. In addition, generic structural text slots currently
lose the parent's namespace and the text-only restriction on SVG title/desc.
Adding fragment syntax alone would preserve those composition holes.

### Authoring and composition contract

Add `heex_svg!(Assigns, "<g>...</g>")`, with the same grammar, typed attributes,
assign projection, escaping and aggregate ledger as `heex!`. Its implicit outer
context is SVG; no synthetic `<svg>` is emitted. `heex!` retains its HTML outer
context and may contain a complete static `<svg>` as before. Both macros select
the same `Template<A>` and existing `ComponentAssigns`/`Component`/`KeyedRows`
protocols. No second component family or namespace parameter is added to the
public assign type. The SVG allowlist also admits SVG `a` with the existing
checked `InternalRoute` dynamic href encoder, enabling accessible linked diagram
nodes. Literal attributes remain trusted application source.
It does not admit arbitrary URL attributes, foreignObject or HTML integration.

Compiled `Template` metadata declares its outer `ContentContext::Html` or
`ContentContext::Svg`. Each content slot independently selects Html, Svg or
TextOnly from the lexical parent; SVG title/desc select TextOnly. Entry context
and slot contexts participate in the static fingerprint. Escaped String, i64 and
bool text is valid in all three positions. An absent optional child is empty
content. Structural components and rows require their template's declared outer
context to match the actual slot; TextOnly rejects every structural value,
including empty keyed rows. A present optional follows its child's context.
An absent option has no structural output to reject; later presence is checked
before publication. Complete SVG documents compiled with `heex!` remain HTML
components and enter HTML slots, while SVG fragments enter only SVG slots.

This is checked contextual composition, not compile-time namespace inference
across Rust component types. A mismatch returns `ViewError::InvalidContext`
before the enclosing prepared output is published. Prepared components and rows
retain their compiled context so a custom `RenderField` forwarding an existing
prepared structural value cannot erase the check. Contextual validation uses the
opaque `Dynamic` representation; no caller-supplied markup becomes trusted text.
Keep `render_text` as the checked HTML-content entry point and add the explicit
`render_content(value, context, budget)` used by generated content slots. Direct
`RenderField::render` prepares a value; it does not authorize its insertion.
An actual `LiveView` root must have Html outer context, checked by both template
publication and dynamic projection, including all-static templates. SVG fragment
components can therefore never become an unqualified top-level HTML root.

The existing immutable descriptors and Phoenix companion need no new wire tags
or namespace authority. Validation occurs eagerly in Rust before descriptor
publication. Existing change tracking reuses only the previous value of that
same immutable slot. The render ledger is shared through every child and row;
namespace checks do not reset depth, node, row or byte budgets. The implementation
may refuse mismatches after bounded child preparation; it must not publish a
partial tree or create a second renderer to avoid that work.

### Parser evidence and exclusions

The [HTML parser's foreign-content rules](https://html.spec.whatwg.org/multipage/parsing.html#parsing-main-inforeign)
use the current namespace, and SVG title/desc are
[HTML integration points](https://html.spec.whatwg.org/multipage/parsing.html#html-integration-point).
An escaped text slot is safe there; an arbitrary structural child can change
browser parsing behavior. Retain the deliberate narrower text-only contract,
including dynamic children. Do not infer namespace from a child's first tag,
from browser repair, or from a nested SVG wrapper. The implicit outer context
must also apply to every root sibling and a fragment containing only a slot.
Static script/style/foreignObject/HTML breakout rejection, finite SVG geometry,
closed attribute encoders and conservative root metadata remain unchanged.
This does not implement general XML, MathML, foreignObject, arbitrary SVG paths,
styles, URLs or a safe-HTML escape hatch.

### Focused qualification

- Macro tests compile root/sibling SVG geometry, nested groups, typed SVG links,
  fragment-only slots and ordinary complete HTML SVG roots. They reject HTML in
  SVG fragments, bare SVG geometry in ordinary HTML, executable elements and
  forbidden foreign-content integration. TextOnly remains distinct in generated
  slot contexts and fingerprints.
- Rust projection tests exercise matching and mismatching Component,
  Option<Component> and KeyedRows contexts, empty rows, title/desc restrictions,
  escaped scalars, custom forwarded structural values and the unchanged shared
  resource limits. Native tests call the actual registered render/template MFAs
  to prove mismatch refusal, including an all-static SVG LiveView root, without
  publishing a partial descriptor.
- Extend the existing ordinary stock HEEx structural oracle independently with
  an SVG child component and keyed SVG rows, matching the Rust component shape.
  Compare actual stock and DREAM output. Real Chromium consumers over WebSocket
  and forced long polling verify SVG namespaceURI, scalar tooltip escaping,
  keyed SVG DOM identity through reorder/update/removal and ordinary navigation.
  Keep the existing original channel/VM retirement and deadline checks. No
  synthetic descriptor oracle or test-only production endpoint substitutes for
  those framework consumers.

The affected macro/library tests exercise these insertion checks and actual
registered template/render MFAs. Tokenboard's ordinary HEEx stock producer and
Rust consumer agree on structural HTML. Its stock and DREAM Chromium journeys
run over both WebSocket and forced long polling, asserting actual SVG namespace,
checked diagram links, escaped title/text updates and keyed SVG node identity
through insertion, reordering and removal. Existing managed forms, navigation,
history, reconnect and original channel/VM retirement checks remain in force.
This qualifies the explicit supported fragment subset, not general SVG or XML.

## InternalRoute query and fragment data coverage

Status: Current.
Classification: public behavior and maintainer contract. The route validator and
its focused Rust/native/stock-browser consumers enforce this component policy.

Canonical JSON containing a quoted name or a backslash-bearing path necessarily
contains JSON escape backslashes. An ordinary query serializer encodes those bytes
as `%5C`. Rejecting them in an otherwise local query prevents lossless typed
identity navigation, although they cannot change that URL's path or authority.
The correction belongs in the generic route validator, with no domain codec,
application exception, raw URL field or raw HTML surface.

### URI evidence and selected policy

[RFC 3986 sections 3.4 and 3.5](https://www.rfc-editor.org/rfc/rfc3986#section-3.4)
define query and fragment as separate components carrying non-hierarchical data;
the fragment is separate from HTTP retrieval. The
[WHATWG path state](https://url.spec.whatwg.org/#path-state) treats a raw
backslash as a path delimiter for special URLs. Its
[query](https://url.spec.whatwg.org/#query-state) and
[fragment](https://url.spec.whatwg.org/#fragment-state) states retain these
components independently. This supports a component-aware restriction rather
than treating percent-encoded query data as path syntax.

Permit well-formed `%5C` and `%5c` in **both query and fragment**. Both are
outside the path, so neither can introduce a new scheme, authority or path
separator. Raw backslash remains rejected in every component. The fragment
choice is explicit: it receives the same encoded-data treatment as query, while
remaining a browser fragment rather than an HTTP query parameter. This is not a
promise that a fragment-only change invokes a server callback; retain normal
Phoenix/browser behavior.

Preserve the following boundaries:

| Input component or form | Policy |
| --- | --- |
| Local path before the first literal `?` or `#` | Continue rejecting encoded slash and encoded backslash, including mixed-case hex |
| Query, ending at the first literal `#` | Accept encoded backslash as data; preserve existing handling of other bytes |
| Fragment after literal `#`, including any later `?` | Accept encoded backslash as data; do not reinterpret it as query |
| Raw backslash, raw ASCII controls or raw ASCII space anywhere | Reject |
| Percent-encoded ASCII controls, including NUL, CR, LF and DEL, anywhere | Reject |
| Missing/malformed percent triplets in any component | Reject |
| External, relative, network-path or ambiguous authority form | Preserve existing rejection |

The implementation remains one bounded linear validation pass over the original
UTF-8 string. Its existing path/non-path state is enough because the two data
components have the same encoded-byte rule. Literal delimiters change that
state; `%3F` and `%23` do not. Do not decode the route, normalize it, rewrite hex
case, recursively inspect percent escapes or add a general URL parser. Retain
the 65,536-byte route ceiling, allocation/error behavior and typed Field/native
codec paths.

`parse(route).as_str()` preserves the admitted encoded bytes. Query decoding
belongs to the ordinary framework/application query parser. A literal `%5C`
value encoded as `%255C` stays literal data after one query decode; it is not a
backslash escape for this validator. Do not add a second URL decode. Existing
path treatment of double-encoded data is unchanged and supplies no authority
for applications to decode paths repeatedly. The same single-decoding discipline
is described in [RFC 3986 section 2.4](https://www.rfc-editor.org/rfc/rfc3986#section-2.4).
HTML attribute escaping remains separate and required after route validation.

### Focused implementation and acceptance

The percent-decoded backslash predicate in `html.rs` rejects it while in the
path, as for encoded slash. The initial raw byte checks and global encoded-control
check remain intact. `from_segments` remains a path
constructor and must still reject segments whose encoded backslash would enter
the path. No public signature, dependency, companion protocol or runtime owner
changes.

Focused Rust tests must cover:

- Admit upper/lowercase query and fragment `%5C`; preserve the exact encoded
  string through `parse`, typed Field/native roundtrip and href/action escaping.
  Use a real JSON serializer followed by an ordinary query serializer for a
  quoted name, backslash path, literal percent text, Unicode, `<`, `>`, `&`, `+`,
  `?` and `#`.
  Verify a single query decode followed by JSON decode recovers the original
  typed values. No handcrafted substitute identity codec.
- Retain path/authority negatives: `//outside.invalid/`, scheme URLs, raw
  backslashes, `/%5Coutside`, `/%5coutside`, `/%2Foutside` and
  `/%3Fkey=%5C` and `/%23section%5C`. Reject raw or encoded controls and malformed escapes before,
  within and after query/fragment delimiters. Check `from_segments` too.
- Distinguish literal delimiters from data with `/page?q=%23%5C`,
  `/page#section?x=%5C`, and a query containing an encoded external-looking URL.
  These retain the same local path; fragment data is not a query parameter.
  Include `%255C` to expose accidental recursive decoding, and exact/one-over
  existing size ceilings. Do not loosen unrelated rejection tests.

The Tokenboard structural consumer and independently authored ordinary HEEx
stock-OTP oracle exercise the same small typed identity selection.
Render a normal link and exercise Phoenix patch and navigate actions carrying the
serializer-produced query. In a real browser, assert unchanged origin/path,
exact decoded selected identity, escaped inert text, and Back/Forward/reconnect
preservation. Exercise both ordinary WebSocket and forced long-poll consumers
when reusing the existing transport harness. Check encoded fragment preservation
in the DOM/browser separately; do not claim it was part of the HTTP request
target or require a server callback for fragment-only navigation. LiveView may
carry a full URL in an ordinary application message; compare that actual behavior
with the stock consumer. The pinned framework
[Route implementation](https://raw.githubusercontent.com/phoenixframework/phoenix_live_view/v1.1.30/lib/phoenix_live_view/route.ex)
keeps URI components separate and uses the normal query decoder; the companion
continues to pass Phoenix's actual route and params to the Rust callback.

Stock HEEx proves consumer semantics and escaping, not this SDK's stricter route
rejection policy. Rust negative tests own that policy. No invalid route should
become an external browser request. Preserve the existing framework oracle lock;
any newer production consumer graph needs its separate qualification.

`InternalRoute` rustdoc, the LiveView public guide and crate scope describe the
same admitted query/fragment data and unchanged path restrictions. The Tokenboard
structural browser consumer runs stock and Rust views over both WebSocket and
forced long-poll. It waits for an actual LP leave POST before disconnecting, then
requires channel retirement, exact Drained and the existing five-second Quit
bound; the client's local leave acknowledgement alone does not prove dispatch.

## Bounded projection and concrete scoped APIs

`MapValueRef` in `dreamvm-liveview` reads directly from `TurnRead` and
`OverflowScratch` for one BIF turn without detaching assigns wholesale or
adding a second owning term representation. Checking byte limits inside
`Field for String` after materializing an unaligned subbinary would be too late.

The bounded binary reader on `MapValueRef`:

```rust
pub fn with_binary_bytes_bounded<R>(
    &self,
    max_bytes: usize,
    read_fn: impl FnOnce(&[u8]) -> R,
) -> Result<Option<R>, ViewError>;
```

The operation checks whole-byte binary shape and exact visible byte length before
any allocation, bit-offset repacking or reader invocation. Nonbinary/non-whole-byte
values return `Ok(None)`. Oversize returns `Err(ViewError::LimitExceeded)`;
malformed backing returns `Err(ViewError::ProjectionRefused)`. An unaligned
whole-byte subbinary checks its visible byte length rather than the retained
parent backing size.

A proper list cannot be decoded recursively without consuming Rust stack frames
proportional to list length. `MapValueRef` provides an iterative visitor:

```rust
pub fn try_for_each_list(
    &self,
    max_items: usize,
    visit: impl FnMut(usize, MapValueRef<'_>) -> Result<(), ViewError>,
) -> Result<usize, ViewError>;
```

Its loop advances a `RawWord` cursor across `TurnRead` and `OverflowScratch`
and lends only the current item per iteration. Empty proper list succeeds with
count zero; nonlist and improper tail return `ViewError::InvalidField`; item
counts exceeding `max_items` return `ViewError::LimitExceeded` before visiting
the next head, including when `max_items` is zero. No per-cons allocation or
unsafe code is used.

Repeated field lookup charges useful actual work rather than reserving 4096
pairs per field:

```rust
pub struct MapLookupBudget { /* Cell ledger; new(per_lookup_limit, aggregate_limit) */ }
pub fn with_atom_map_value_budgeted<R>(
    &self, key: &Atom, work: &MapLookupBudget,
    read_fn: impl FnOnce(MapValueRef<'_>) -> R,
) -> Result<Option<R>, ViewError>;
// Equivalent with_binary_map_value_budgeted takes &[u8].
```

Flat-map lookups charge `arity` and HAMT collision leaves charge their collision
cohort before reading candidates, capped independently by `per_lookup_limit` and
debited from the shared `aggregate_limit`. Charging the full admitted cohort
even when an early candidate matches is conservative and avoids reserving 4096
for a six-field record. A lookup also charges one node step on `ProjectionBudget`
so zero-candidate routes remain bounded.

`Field::read(value, &ProjectionBudget)` and its paired bounded writer form
the one LiveView field codec. Generated Assigns/record decoders pass the same
budget to every nested operation. Payload `get`/`assign` use that budget's
`MapLookupBudget`. There is one fresh projection budget for a linked callback's
complete input phase and one checked output budget for its result; the bounds
and phase distinction are explicit, not hidden resets per field. `render_dynamics`
owns one budget for all selected root slots, row snapshots, prepared nested
descriptors, escaping and encoded output together. Host request and resume are
at most two bounded input/output phases, with the companion retaining the
original already-bounded assigns between them.

Default admission limits are logical container depth 16, 65,536
projected/built nodes, 1,024 rows per collection, 64 KiB per binary, 1 MiB aggregate
bytes per phase and 262,144 admitted candidate pairs per phase. A lookup retains
its 4096 candidate bound. These independent ceilings do not promise every
1024-row schema fits: the acceptance fixture must admit 1024 ordinary small
six-field rows within all defaults; larger records can hit nodes/bytes/work
first. This is feasible with cohort charging and impossible with 4096 reserved
per field. Maximum-size accepted cases are measured beside a runnable sibling
with explicit single scheduler topology and one reported-online scheduler. That configuration does not promise physical
same-thread placement. The current canonical optimized-test resource gate bounds
the first complete native template/render_dynamics interval to 100 ms in a fresh
VM. Full Adapter preparation separately requires positive sibling progress before,
during and after that exact preparation interval, with a maximum 100 ms gap;
retain the same checks through the complete child/row closure exercise. Report
cold/warm full Adapter latency and total closure time without relabeling them as
native time. These are measured fixture envelopes, not universal responsiveness
or physical preemption guarantees. Record the accepted envelope and review defaults
if either resource gate fails. A resumable native render remains a separate design
decision if useful sizes cannot meet the native boundary.

The initial full-preparation proxy fails at 132.965 ms, with 188.625 ms including
BEAM row closures and a 34.788 ms maximum sibling gap. Fresh-VM phase controls
separate complete native preparation (40.227 ms cold, 38.390 ms warm) from the full
Adapter path (134.012 ms cold, 128.461 ms warm). Both paths visit all 1,024 six-field
rows with identical native projection deltas and normalized output. Roughly 4 ms
of initial module loading does not explain the conversion cost.

Two independently reviewed local experiments retained the complete schema,
budgets and original 100 ms full-preparation stop condition:

| Experiment | Preparation / preparation + closure exercise | Disposition |
| --- | --- | --- |
| Materialize the nil reuse list only for tracked unchanged rows | 145.555 / 208.268 ms | Rejected; moves allocation into repeated unchanged calls without meeting the gate. |
| Reuse scalar-only dynamics lists after a bounded identity scan | 118.445 / 170.681 ms | Rejected; misses the gate and adds a prefix scan before mixed-list conversion. |

Their maximum sibling gaps were 35.086 ms and 35.945 ms, respectively.
Both changes are reverted; the original eager converter and normalized fixture
remain selected. Git retains the experiment designs and implementation history.
No renderer optimization or wider VM performance work is selected by these results.

### Reviewed resource-contract amendment

Two independent reviews accept replacing the conservative full-latency
proxy with the native-production and observed-progress gates above. This is an
acknowledged reduction of latency coverage, not an equivalent rewrite or a pass
of the old 100 ms full Adapter target. The original requirement is feasible
1,024-row admission, bounded native work and observable sibling responsiveness;
no user-facing 100 ms first-render SLA was specified. Native preparation includes
all projection, snapshots, escaping and native term construction; the remaining
bounded BEAM conversion cost is independently visible.

Make the direct cold native gate automatic in a fresh VM before parity exercises
warm its workload. Measure sibling progress specifically during full Adapter
preparation, not only during its later closure evaluation. Keep complete six-field
rows, default shared budgets, positive native projection deltas, unchanged counters
across repeated tracked/untracked closures, exact raw/prepared and independent
stock/Rust/browser parity, existing operation deadlines and strict Drained.
Report cold and warm full preparation and total closure time automatically.
Do not derive a new relaxed full-latency threshold from the failed measurements.

The roughly 134/128 ms cold/warm first-preparation latency remains an unmet
optimization target owned by this adapter's resource contract. Revisit conversion
when a concrete consumer misses its established interaction deadline, measured
latency materially regresses, or either resource gate fails. That trigger preserves
the evidence without turning an ownership migration into a VM performance campaign.

Depth counts nested containers (record/map, tuple and list); a list tail stays
at its list's depth, and its heads descend one level. Component/Option wrappers
that add no wire container add no extra level. A flat 1024-row list must not hit
the depth bound or recurse 1024 Rust frames. Nodes count every visited/built
container, cons, key and scalar. Bytes include UTF-8 data, escaped expansion,
row-comparison snapshots and descriptor metadata. Charge containers before
allocation/descent and binary bytes before copying. Checked arithmetic rejects
overflow. Output admission must inspect borrowed typed values before allocating
recursive encoded copies; it cannot build an oversized Value tree then reject it.
No prefix decode, partial output publication or silent truncation is success.

These bounds apply to metadata keys, events, params/session, records, row keys,
pushes and replies. They are independent of transport caps. Configuration may
lower them; increasing them needs a real consumer and fairness evidence. No
per-field, per-row or nested-component reset can bypass a phase's aggregate.

Browser params and form/event values are normally string-keyed binaries.
`Field for i64` remains a strict native integer decoder. Client handlers read
`String`, then call an explicit checked parser such as `parse::<i64>()`; declared
range/enum validation follows. No implicit scalar coercion joins the two protocols.
The browser fixture must send actual string-valued Phoenix event/form payloads.

Keep errors distinguishable in Rust (shape, limit, unknown protocol, host failure);
the linked adapter's existing badarg translation can remain for malformed wire
inputs. No newly interned atoms derive from untrusted field names, keys or events.

## Dynamic protocol and Phoenix ownership

Replace `Option<String>` render results with one internal typed descriptor:
Unchanged, Empty, Text(escaped bytes), Rendered(child descriptor) or
KeyedRows(collection descriptor). Descriptors contain bounded typed term data,
not HTML subtrees serialized into strings. Immutable registration may identify
compiled component templates; no mutable per-view table is introduced.

A root `render_dynamics` invocation eagerly prepares all selected changed
subtrees under one `NativeRender` budget before returning any descriptor. When
track is false, every root slot is selected. When track is true with a valid
changed map, unchanged root slots become Unchanged without subtree decoding.
Absent/nil changed metadata selects a complete render. Once a structural slot
is selected, prepare every possible nested dynamic and every row in that current
subtree completely, including values needed for untracked child rendering.
No child or row BEAM closure reenters Rust. This removes the aggregate-budget
reset hazard of lazy native rendering and is simpler than coordinating mutable
state across closure calls.

The companion constructs actual Rendered values with real BEAM `dynamic/1`
closures over bounded immutable prepared dynamics. Nested closures return their
full prepared list when invoked; coarse nested change tracking is sufficient.
The root closure owns the single native preparation invocation. Every static
list has one more element than its dynamic list. Fingerprints include framed
static segments and slot kinds/contexts, identify template shape rather than
row identity or mutable contents, and conflicting registrations are rejected.
`root` is conservatively false for all stateless templates. Lexical HTML
balance cannot prove browser tree shape because of implicit closing; no CID
consumer requires the optional single-root optimization. No registry retains a render tree or previous assigns.

Unchanged emits the Elixir nil atom only under actual root tracking. Empty
emits an empty binary, clearing removed optional content and its child
fingerprint. An absent optional child produces Empty even if its old child had
an unchanged internal value. A later reappearance has fully prepared dynamics
for Phoenix's untracked invocation. Never derive unchanged metadata by comparing
arbitrary Rust strings or storing a separate previous tree.

Rows map to Comprehension with row statics/fingerprint, `has_key?: true`,
`stream: nil`, and entries `{key, %{row: bounded_snapshot}, render_fun}`. The
snapshot is canonical bounded row assigns, separate from rendered bytes and
charged to the same NativeRender budget. Phoenix compares the row variable with
its previous value. The BEAM render closure captures only that row's prepared
full dynamics and accepts `(vars_changed, track)`. If track is false or
Map.has_key?(vars_changed, :row), return all prepared row dynamics; otherwise
return one Elixir nil per dynamic slot. Fresh rows receive false even with an
empty vars_changed map and therefore render fully. No typed Rust callback, map
lookup, escaping or unbudgeted subtree construction occurs inside these closures.

Phoenix handles movement, removal and static sharing. Empty rows still return
a real empty comprehension when their parent slot changed; Phoenix owns initial-
empty versus previously-populated behavior. Duplicate keys fail before returning
the complete root descriptor. Do not rename or index duplicate keys. Untracked
root rendering and changed template fingerprints have full prepared values ready
for Phoenix's ordinary child invocations. Coarse row tracking may resend more
fields; fine-grained field tracking is not needed for correctness or this cut.

No stream, stateful component, CID, raw HTML, client patch opcode or Rust-side
fingerprint tree is introduced.

## Host application capability without ambient state

The existing SDK already supplies the needed owner: a VM-local registered native
service can capture an application's Arc and handle its bounded protocols.
Registration resolution and `gen_server:call` run under the original BEAM caller.
`Node::with_process` creates an external caller and is therefore not a substitute
for a Phoenix callback's original pid.

Prefer a small companion-driven host exchange over new VmConfig type-erased
hooks or a global map keyed by view, pid, VM name or numeric app id. App startup
uses existing ServiceSpec/ServiceStart/registration APIs. The service's closure owns
its app capability; a fixed, compile-time registered name resolves within the
calling VM. Multiple apps within one VM either use distinct statically declared
service names or one app-owned dispatcher that validates their opaque claims.
Identical canonical pid/name projections in two VMs must never cross-bind.

Proposed callback result vocabulary has
`Ready { event_reply, assigns, effects }` and `Host { request, continuation }`.
The view declares a Host protocol with typed
Request/Reply and an encoded finite continuation enum; immutable registration
fixes a bounded service capability list, pure selector and request codec. Client/session data cannot
select the service. The host continuation carries only bounded ordinary values,
not a Rust closure, Arc, borrowed term or resource address. The default no-host
protocol preserves simple synchronous views. The following concrete signatures
are implemented:

```rust
pub enum ViewAction<V: LiveView> {
    Ready(ViewReady<V::Assigns>),
    Host { request: <V::Host as HostProtocol>::Request,
           continuation: <V::Host as HostProtocol>::Continuation },
}
pub struct ViewReady<A> {
    pub assigns: A,
    pub event_reply: EventOutcome,
    pub effects: ViewEffects,
}
pub struct HostEnvelope<Q> {
    pub subscriber: dreamvm_native::prelude::Pid,
    pub request: Q,
}
// Decode for HostEnvelope<Q> where Q: for<'a> Decode<'a> uses the exact tuple (Pid, Q).
pub trait HostProtocol {
    type Request: Field + for<'a> dreamvm_native::codec::Decode<'a>
        + dreamvm_native::messaging::Request<Reply = Self::Reply>;
    type Reply: Field + dreamvm_native::codec::Encode + for<'a> dreamvm_native::codec::Decode<'a>;
    type Continuation: Field; // finite app enum with bounded fields
    const SERVICES: &'static [HostService]; // at most eight static names/deadlines
    fn service_index(_request: &Self::Request) -> usize { 0 }
}
// LiveView callbacks return ViewAction<Self>.
// Mount/params/info Ready must use EventOutcome::NoReply.
fn resume_host(
    continuation: Host::Continuation,
    reply: Result<Host::Reply, HostError>,
    original: Option<Self::Assigns>,
    ctx: &ViewCtx<'_>,
) -> Result<ViewReady<Self::Assigns>, ViewError>;
```

`Field` supports the bounded LiveView record vocabulary and finite tagged enums;
its reader/writer is used at the linked boundary. Native Encode/Decode provides
the same request/reply shape at the existing typed service boundary, whose
input request was already bounded by the producer. The external compile/roundtrip
proof must establish shape agreement, including tuples, records, options and
canonical pid provenance. It must not call arbitrary native Decode on unbounded
client data. ViewCtx is read-only
(pid, connected state and shared input budget); pushes/navigation live in explicit ViewEffects.
Callbacks receive assigns by value. Selecting Host discards the temporary owned
assigns; the companion retains and later supplies the original socket assigns.
Host carries no effects or event reply, so pre-host pushes/navigation cannot be
queued or accidentally applied. Only the final ViewReady publishes assign
updates, ordered effects and the optional event acknowledgement. App-owned
admitted effects are separate and cannot be rolled back by discarded UI values.

On Host the companion invokes ordinary `GenServer.call` on that fixed VM-local
service from the original channel/static-render process. The BEAM companion
constructs `{self(), typed_request}` immediately before the call, preserving the
actual requester's pid and Phoenix's BEAM stack. The service receives
`HostEnvelope<Request> { subscriber: Pid, request: Request }` using the existing
native SDK Decode vocabulary. Client/session input cannot set subscriber. This
envelope is an address for the trusted local bridge, not authority for an
arbitrary hostile BEAM caller. App-run/auth-generation checks still apply.
When it returns, a linked resume
callback projects the bounded reply plus original assigns and invokes the typed
continuation. Mount uses an absent-original-assigns variant; later callbacks
use current assigns. Exactly one host exchange is allowed per Phoenix callback;
resume returns ViewReady directly and cannot request another host exchange.
Normal result or one caught host failure calls resume exactly once; process exit
or VM shutdown calls it zero times. The companion applies no intermediate updates,
effects or event replies.
Timeout, server death and malformed replies have explicit typed host-failure
inputs to resume; caller exit/VM shutdown suppresses it through ordinary BEAM
lifecycle. Do not create a Rust future that retains a heap loan. Keeping the
exchange in BEAM also avoids detaching an arbitrary whole apply result merely
to decode its selected fields.

This waits for a bounded admission/snapshot reply while BEAM schedules unrelated
processes. It must not wait for native I/O, RPC, worker settlement or a target
operation. App services return accepted/busy/rejected and immutable published
projections promptly; workers later notify the original channel mailbox with
bounded ordinary info messages. The host protocol owns an authenticated app-run
claim and subscription/operation ids. A public claim is not itself authority;
the service validates it against its captured app, auth generation and allowed
operation. A mount/reconnect only subscribes and reads; it cannot replay effects.

The library does not invent an application job system or priority policy. The
consumer must demonstrate that ordinary admission saturation does not block its
reserved cleanup controls. A single service mailbox full of queued unbounded
requests does not meet the bounded admission contract. The native service uses
existing ServiceContext.monitor on the actual subscriber
and retires its subscription upon the corresponding DOWN info message; it uses
ServiceContext.send for bounded notifications. There is no reliance on a LiveView
terminate hook or access to an absent native ServiceContext caller accessor.
Explicit unsubscribe is an optional early release; monitor DOWN is the lifecycle
authority. A dead-render mount creates no connected subscription. App work remains
with the app owner after disconnect. Timeout cannot prove an accepted effect did
not happen; applications retain idempotency/replay and read-only recovery.

Info protocol projection must also support bounded tagged tuples with typed
fields, not only atom-shaped unit variants. Unknown tags leave assigns
unchanged; malformed recognized messages fail with their typed projection error.
All server notifications enter Phoenix's ordinary mailbox and handle_info path.

Mount receives route params, session and framework connect_params as three separate
bounded Payload values before its ViewCtx. The companion gets connect params from
Phoenix during mount, normalizing dead-render nil to an empty map. Public replay
identity/high-water data is string-valued, app-validated nonsecret input; it does
not confer authority or replace the connected flag. No reserved session keys or
extra persistent context are introduced.

## Navigation and callback effects

Add `handle_params(params, uri, assigns, ctx)` to the typed view and companion.
Phoenix supplies params and the current URI for initial mount and live patches;
the hook defaults to no changes. Project bounded params and a checked local route
from that URI. Do not run it manually a second time from mount.

ViewEffects contains ordered PushEvent and at most one navigation action:
`PushPatch { to: InternalRoute, replace: bool }` or
`PushNavigate { to: InternalRoute, replace: bool }`. A second navigation action
is a typed callback error. The companion applies final assigns through
Phoenix.Component.assign and actions through Phoenix.LiveView.push_event,
push_patch or push_navigate. It never mutates __changed__ or crafts redirect
protocol messages. Protected adapter assigns cannot be overwritten by app output.
Routes that cross live sessions retain Phoenix's normal navigation/remount
behavior. Authentication, endpoint/session/origin/CSRF policy, long-poll enablement
and transport budgets remain app/framework composition responsibilities.

## Delivery and executable acceptance

First independently review this contract. Then implement the bounded binary
reader and aggregate codec budgets together with their LiveView consumer;
extend the macro/descriptor/BEAM adapter as one structural producer/consumer cut.
Regenerate the normalized committed adapter fixture through the pinned toolchain.
Remove the flat-only rejection/docs where replaced, while retaining unsupported
contexts as explicit diagnostics. Keep scope docs and public rustdoc/guide/example
current in that same cut. No crate outside the actual owning boundary needs a
new abstraction merely for future use.

Use existing focused library and real browser harnesses, not a second framework.
The integrated acceptance includes:

- Unit/compile checks for field types, contexts, escaping and rejection; bounded
  binary/unaligned subbinary before-copy refusal, allocation fault, aggregate
  bytes/nodes/logical-depth/list/candidate limits and failure before publication.
  A wide flat list proves iterative traversal; nested lists prove logical depth.
  Multiple individually legal rows/subtrees must fail their shared aggregate
  limit, including an untracked full render and data retained in row snapshots.
  1024 small six-field rows exercise feasible default admission, bounded complete
  native preparation and sibling progress specifically during full Adapter
  preparation and closure evaluation, using the revised native/gap bounds above.
  Configure explicit single topology and assert total and online counts. This does not claim physical
  same-thread preemption. Fixture-private root and row native-projection counters
  must increase during real preparation and remain unchanged while Phoenix
  evaluates prepared child/row closures in tracked and untracked modes. They
  observe this tested projection boundary, not a VM-wide NIF tracing guarantee.
- An independently authored ordinary Elixir HEEx template on stock OTP is the
  structural oracle; the Rust heex consumer on DREAM receives the same action
  sequence and semantic data. Compare normalized full HTML, meaningful diff
  results and DOM behavior for nested/optional replacement/removal/reinsert,
  empty rows, reorder/insert/delete/duplicate keys, changed row fields, unchanged
  branches and template changes. Shared handcrafted descriptors run on both VMs
  can supplement closure-protocol tests but cannot establish oracle independence.
- Real LiveSocket DOM assertions for focus, dirty input, checkboxes/boolean
  omission, escaped phx-value payloads, SVG title/geometry and form recovery;
  assert executable-context rejection and exact i64 text/key handling.
- Host mount/event/info/params, admission failure, service death/timeout,
  original caller pid, sibling process progress while waiting, disconnected
  versus connected mount, stale subscription reply, reconnect with no effect,
  live patch and navigate through Phoenix, event acknowledgement after host
  continuation, discarded pre-host UI mutation, and caller/VM termination while
  waiting. Kill a connected socket without a terminate hook and prove monitor-DOWN
  subscription release; timeout/lost acknowledgement preserves app operation state.
- Two VM instances with the same registered service name and same canonical
  pid projections, plus two apps in one VM, proving no capability or notification
  crosses its intended app. Priority cleanup remains available at ordinary caps.

Public APIs also need an external-shaped SDK compile proof. The integrator
coordinates focused builds and the broader required gate; no local host inventory,
raw log or session capture belongs in this repository. erly remains unchanged.

## Review disposition

The first two independent reviews required an enforceable eager render budget,
logical list depth with scoped iterative traversal, actual lookup-work metering,
complete host reply/effects rules, original-channel subscriber envelopes and DOWN
cleanup, explicit browser string parsing/SVG contexts and an independent ordinary
HEEx oracle. Round 2 integrated those corrections. A third fresh review approved
the design after the following codec clarification.

Native record Encode omits optional fields whose value is None, while NativeDecode
accepts both absent optional keys and explicit nil. LiveView Field record decoding
must accept both too. Socket assign update encoding remains explicit nil for None
so removing an existing optional child clears it rather than leaving stale data.
This is compatible value semantics, not a claim that the two writers emit identical
record keys. The external SDK roundtrip proves omitted and explicit-nil forms.

No new runtime owner, mutable view-state registry, DOM protocol, unsafe kernel or
erly change was approved. The integrator authorizes implementation of the reviewed
producer/consumer boundary with public docs, real fixtures and focused then broad
qualification.

The HTML component grammar is an explicit ordinary-content/control/table/list
allowlist in the tokenizer. Document roots/head/body, HTML title, frames,
unknown custom elements, declarations and processing instructions are unsupported.
HTML textarea is static RCDATA; SVG title remains escaped text. Comments must use
the `<!-- text -->` form; abrupt starts, nested `--` and alternate closing are unsupported.
This restriction prevents browser/parser context disagreement from moving a text
slot into an executable attribute. Application layouts own document/asset syntax.

## Reviewed fixed-address host routing refinement

A production operations view needs reserved cleanup admission independently of
ordinary query/upload queues. A single fixed registered service cannot supply
that boundary. After a separate fresh design review, replace HostProtocol's
SERVICE/TIMEOUT pair with a bounded compiled `SERVICES: &'static [HostService]`
list and pure `service_index(&Request) -> usize`, defaulting to zero. Each entry
contains a static registered name and finite timeout. NoHost declares an empty
list. Validate list length (at most eight), selected index, name and deadline
(positive whole milliseconds through u32::MAX, matching OTP receive-after)
before publishing a Host action. Delete the superseded constants rather than
maintaining two sources of configuration.

The application chooses among declared capabilities by matching its typed request;
browser/session strings never become service addresses. This adds no runtime
registry, generic priority policy, immediate ViewCtx effects or extra exchange.
The original caller still performs exactly one GenServer call and resumes only
into Ready. Routing supplies distinct admission addresses, not a priority guarantee.

The concrete application retains one subscription/DOWN owner. Its control service
captures the same application authority, validates existing replay/ownership
without calling the ordinary service or admitting a fresh subscription, and
returns a small acknowledgement without ordinary page construction, uploads or
worker settlement. Shared admission locks must remain short and contain no I/O.
Timeout remains unknown; read-only recovery survives caller death and subscription
removal. Phoenix serializes each socket's callbacks, so an already outstanding
ordinary exchange delays later events until reply/timeout: ordinary admission
must remain promptly bounded, with independent HTTP cleanup available.

Qualification requires actual same-VM routing, two-VM isolation, ordinary
saturation with successful known-owner cleanup at capacity, caller death and
lost-ack recovery. The fresh reviewer approved this finite capability refinement;
implementation and those executable checks remain required.

## Reviewed loopback hosting shutdown policy

The local example and its operations consumer choose one ThousandIsland acceptor,
sixteen connections and a one-second connection shutdown grace through the
framework's supported configuration. This is application policy; it changes
neither the SDK's five-second VM drain bound nor BEAM process ownership. Normal
writes retain their separate timeout. Supervisors own escalation after grace.
The connection DynamicSupervisor signals children concurrently, so this is not
sixteen sequential one-second waits. Both HTTP and HTTPS example branches use
this profile. Phoenix's drainer defaults remain until evidence requires another
setting.

An independent design review approved this bounded profile after diagnostics
located the historical default-100-acceptor teardown near the VM deadline and
noted a longer default per-connection grace. No runtime authority defect was
established; the wider default-workload cost remains a performance follow-up.
Acceptance retains all structural/browser assertions and strict Drained after
ordinary client close. A separate retained-TLS case covers joined WS, parked LP
and incomplete headers, observing server close_notify while the client's write
direction remains open. OTP's SSL connection close waits up to five seconds for
peer closure even after the endpoint's one-second grace. Matching the stock
runner's scope by stopping SSL as well reproduces that allowance; endpoint-only
stock stop is not an oracle for whole-VM completion. Independent fresh review
therefore approved exact SDK TimedOut for this specific retained-TLS case, with
bounded peer/listener retirement and process exit. VM deadlines and cancellation
ownership remain unchanged. Production HTTP hosting still requires strict
five-second Drained with joined WS, parked LP, incomplete headers and a
backpressured reader; that consumer qualifies its complete Quit/signal budget.
Smaller local-app capacity does not prove default-workload performance recovery.

## Tokenboard qualification harness and fixture maintenance

Maintainer verification notes for `examples/tokenboard/` (moved here so the
example README stays focused on application developers):

### Loopback endpoint profile and fixture producer

Both HTTP and HTTPS in `examples/tokenboard/beam/` use one ThousandIsland
acceptor, 16 connections, and a 1,000 ms connection shutdown grace. The
existing supervisor escalates unfinished connections after that grace; normal
write timeouts and Phoenix drainer defaults remain unchanged, and the embedding
VM retains its ordinary two-second shutdown bound. Host Mix is an explicit
fixture producer for `examples/tokenboard/beam/`; this does not establish
DREAM's default self-hosted Mix compilation behavior for Phoenix.

### Host-contract, resource-budget, and phase diagnostics

Run the optimized wire and browser test harness on a quiet host:

```console
export TOKENBOARD_BEAM_ROOT="$HOME/dream-tokenboard-disk/test"
export MIX_BUILD_PATH="$TOKENBOARD_BEAM_ROOT"
(cd examples/tokenboard/beam && MIX_ENV=test mise exec -- mix deps.get && MIX_ENV=test mise exec -- mix compile)
export TOKENBOARD_PLAYWRIGHT_MODULE="/path/to/installed/playwright"
export TOKENBOARD_CHROMIUM="/path/to/chromium"
CARGO_PROFILE_TEST_OPT_LEVEL=1 mise exec -- cargo test --manifest-path examples/tokenboard/Cargo.toml --test liveview_wire -- --test-threads=1
```

- **Host-contract tests:** Exercise two test-only routes and real native
  services through the production companion, verifying timeout/service-death
  outcomes, discarded temporary assigns, monitor-DOWN cleanup without a
  terminate hook, reconnect without replay, stale-reply isolation, and bounded
  `Drained` retirement (including destructor cleanup without panicking after a
  poisoned assertion).
- **Maximum-row resource checks:** Use 1,024 complete six-field records under
  default budgets on an explicit single-scheduler topology (checking total and
  online counts without claiming physical same-thread placement). Cold native
  template/descriptor production is bounded at 100 ms (observed ~40 ms), and
  full Adapter preparation requires positive sibling progress before/during/after
  with a maximum 100 ms progress gap (observed ~35 ms). Full Adapter preparation
  around 134/128 ms cold/warm remains an unmet optimization target under the
  [reviewed resource contract](#reviewed-resource-contract-amendment).
- **Optional phase diagnosis:** Supplements the automatic resource checks by
  running each mode in a fresh test process and VM:

```console
for phase in native adapter; do
  TOKENBOARD_HOST_PHASE="$phase" CARGO_PROFILE_TEST_OPT_LEVEL=1 mise exec -- cargo test \
    --manifest-path examples/tokenboard/Cargo.toml --test liveview_wire \
    diagnose_max_row_preparation_phases -- --ignored --test-threads=1 --nocapture
done
```

### Wire, browser, and stalled-TLS verification

- **Wire and browser parity:** Reuses DREAM's acceptance TLS/WebSocket client
  plus Playwright/Chromium (required explicit inputs, never silently skipped)
  over both WebSocket and forced long-poll. Compares independently authored
  ordinary `~H` templates on stock OTP (`beam/test_support/stock_counter_live.ex`
  and `beam/test_support/structural_live.ex`, available only under
  `MIX_ENV=test`) against Rust templates on DREAM for HTML diffs, keyed DOM
  identity, SVG namespace and tooltips, nested bracket-named forms, query and
  fragment encoding, Back/Forward/reconnect, and channel retirement + `Drained`
  within five seconds.
- **Stalled-TLS case:** Retains a joined WebSocket, parked long-poll GET, and
  incomplete HTTP headers on a third connection through `quit` while holding
  the client's write side open after server `close_notify`. Pinned OTP's SSL
  application waits up to five seconds for peer transport close (so the stock
  counterpart explicitly stops SSL as well); DREAM's unchanged two-second VM
  deadline reports `TimedOut` while verifying peer closure, listener
  retirement, and process exit within its bounded observation window.
  Backpressured response shutdown remains outside this example's proof.

### Regenerating the committed structural fixture

Regenerate `examples/tokenboard/fixtures/Elixir.Tokenboard.StockStructuralLive.beam`
with the pinned tools after compiling the test endpoint:

```console
(cd examples/tokenboard/beam && MIX_ENV=test mise exec -- mix run --no-start --no-compile -e 'source = File.read!("test_support/structural_live.ex"); for {module, bytes} <- Code.compile_string(source, "/workspace/examples/tokenboard/beam/test_support/structural_live.ex"), module == Tokenboard.StockStructuralLive, do: File.write!("../fixtures/Elixir.Tokenboard.StockStructuralLive.beam", bytes)')
mise exec -- cargo xtask normalize-fixture-paths examples/tokenboard/fixtures/Elixir.Tokenboard.StockStructuralLive.beam examples/tokenboard/beam/test_support/structural_live.ex
```

The lock retains the historical LiveView 1.1.30 oracle; production applications
must independently qualify their own patched dependency graph.
