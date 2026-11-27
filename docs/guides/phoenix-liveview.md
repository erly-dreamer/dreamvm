# Phoenix and LiveView on DREAM

DREAM runs the Phoenix application under
[`acceptance/phoenix_app`](../../acceptance/phoenix_app/) as BEAM code. DREAM
drives LiveView, Channels, PubSub, Presence, HTTP, TLS, and distribution
through real daemon processes. That acceptance application uses Elixir views.
For Rust application logic, use the
[Tokenboard example](../../examples/tokenboard/) with the typed LiveView SDK
and shipped generic Phoenix companion.

## Write the view in Rust

The [Tokenboard example](../../examples/tokenboard/) runs the counter view,
while the [LiveView parity suite](../../acceptance/liveview_parity/) exercises
structural views, a native host service, and independent stock-Phoenix wire and
browser comparisons.
Phoenix retains socket assigns; callbacks decode only declared typed fields and
return final owned values:

```rust
use dreamvm_liveview::prelude::*;

#[derive(Assigns)]
struct CounterAssigns { count: i64 }
#[derive(LiveEvent)]
enum Event { Set { count: String } }
struct Counter;

impl LiveView for Counter {
    const NAME: &'static str = "counter";
    type Assigns = CounterAssigns;
    type Event = Event;
    type Info = Event;
    type Host = NoHost;

    fn template() -> &'static Template<CounterAssigns> {
        heex!(CounterAssigns, "<p>{@count}</p>")
    }
    fn mount(_: Payload<'_>, _: Payload<'_>, _: Payload<'_>, _: &ViewCtx<'_>)
        -> Result<ViewAction<Self>, ViewError>
    {
        Ok(ViewAction::ready(CounterAssigns { count: 0 }))
    }
    fn handle_event(Event::Set { count }: Event, mut assigns: CounterAssigns,
                    _: &ViewCtx<'_>) -> Result<ViewAction<Self>, ViewError>
    {
        assigns.count = count.parse().map_err(|_| ViewError::InvalidField)?;
        Ok(ViewAction::ready(assigns))
    }
}
register_live_view!(Counter);
```

Browser params/form values are strings; parsing is explicit. Native socket `i64`
fields remain strict integers across their complete range. `mount` receives route
params, session, and framework connect params as separate `Payload` values. Read
fields with `payload.get::<String>("name", ctx.budget())`. Connect params are empty
on dead render; public replay identity from connected clients still needs app
validation and supplies no authorization. `ctx.connected()` distinguishes the
mounts; `ctx.pid()` is their actual BEAM caller.

For nested forms, derive `Assigns` on the declared record and use it directly in
`LiveEvent`. For example, `Submit { draft: Draft }` with `Draft { label: String,
note: Option<String> }` accepts ordinary inputs named `draft[label]` and
`draft[note]`. Deeper bracket names such as `draft[limits][count]` follow nested
record types. Nested records read exact canonical atom or binary field names;
different fields may use different spellings, but both aliases for one field
are refused. Required fields stay required; a missing optional field or explicit
nil becomes `None`. Values are never implicitly coerced, so a numeric form input
still needs a `String` field and application parsing. Root socket assigns and
record output remain atom-keyed. Custom `Field` readers can use `read_named_field`
for this same bounded schema policy.

Return `ViewAction::Ready(ViewReady::new(assigns).push_event(...)?)` for an outgoing
client event, or `.reply(pairs)` for an event acknowledgement. `ViewEffects` also
supports one `push_patch`/`push_navigate` to a checked `InternalRoute`. `handle_params`
runs through Phoenix for initial route/patch changes; it is separate from `mount`.
Server notifications are ordinary typed atom or `{tag, atom_keyed_record}` messages
handled on the original channel process. No helper process owns view state.

## Compose typed components

A component assign type implements `ComponentAssigns` to select its own `heex!`
`Template`. Use `Component<A>` for a child, `Option<Component<A>>` for conditional
content, and checked `KeyedRows<A>` for ordered repetition. Each row has an exact
integer or string `RowKey`; duplicates fail. Stable DOM ids remain an application
choice for focus and dirty-form behavior. Native `Encode`/`Decode` for these wrappers
lets a typed app-service reply contain the same structure without a second DTO.

The macro accepts complete typed attributes, for example
`<button disabled={@busy}>Refresh</button>`, escaped `phx-value-*` identifiers,
and `<a href={@destination}>Open</a>` with `InternalRoute`. SVG has checked finite
`SvgNumber`/`ViewBox`/`Translate` types and an explicit geometry/text element subset.
SVG title tooltips support escaped text. Raw HTML, arbitrary dynamic URLs/style,
inline executable elements and foreign-content integration are unsupported. Keep
scripts/styles in the application's ordinary layout and packaged assets.

Use `heex_svg!` for a component or keyed row inserted inside an existing SVG:

```rust
# use dreamvm_liveview::prelude::*;
#[derive(Assigns)]
struct DiagramNode { label: String, destination: InternalRoute }
impl ComponentAssigns for DiagramNode {
    fn template() -> &'static Template<Self> {
        heex_svg!(Self, "<g><a href={@destination}><title>{@label}</title><circle r=\"4\"/></a></g>")
    }
}
```

The macro emits a fragment without a wrapper. Insert its `Component` or
`KeyedRows` field inside the parent's `<svg>`. Ordinary `heex!` components enter
HTML slots; a complete `<svg>` authored inside `heex!` remains ordinary HTML
content. Mismatched structural insertion returns `ViewError::InvalidContext`
before publishing a render. SVG `title`/`desc` slots accept escaped scalar text,
with structural children refused even for empty rows. An absent option safely
clears content; a present option is checked. LiveView roots use `heex!`, while
`heex_svg!` is for SVG children. These checks share the original render budget.

Build query strings with an ordinary query serializer, then validate the resulting
local path with `InternalRoute::parse`. Percent-encoded backslash (`%5C` or `%5c`)
is supported in query keys, query values and fragments. This preserves identities
containing quoted text or backslash paths without changing the selected path.
For example, `/inspect?key%5Cname=value%5Cpath#section%5Ctail` stays a local route.
Raw backslashes are rejected everywhere; encoded slash/backslash remains rejected
in the path. Raw ASCII controls/spaces, encoded ASCII controls and malformed
percent escapes also fail validation.

Validation preserves the encoded route and never decodes it. Let Phoenix decode
query parameters normally; a literal `%5C` value encoded as `%255C` must not be
URL-decoded a second time. A fragment is separate from the HTTP request target;
its effect follows ordinary browser/Phoenix navigation. Applications still validate
selection and authorize work independently of this route type.

One native call prepares the complete selected render tree under shared depth,
node, byte, row and map-work bounds. Child/row closures use immutable prepared
values; Phoenix owns actual `Rendered`/`Comprehension` diffing. Removing an optional
child clears it with empty content; an unchanged tracked slot uses nil. Untracked
rendering always includes every dynamic. Limits are correctness backstops, not
hostile-tenant isolation or transport budgets.

## Reach an app-owned Rust service

Use `HostProtocol` when a callback needs bounded admission or a published snapshot.
Its compiled `SERVICES` resolve inside the executing VM; a pure `service_index`
match selects among at most eight `HostService::new(name, timeout)` capabilities.
The native service captures its app capability through ordinary `ServiceSpec`
construction or `Node::spawn_named_service_once`. Its `Request` implements native `Request` with the same
`Reply` type as `HostProtocol`; records derive both `Assigns` and native `Encode`/`Decode`,
and finite messages derive `LiveEvent` plus matching native codecs. Explicit renames
must agree in both derives.

Return `ViewAction::host(request, continuation)`. The companion calls the real
service with `{self(), request}`. Native `HostEnvelope<Q>` implements
`Encode`/`Decode`/`Request` and is directly usable as `TypedGenServer::Calls` with a
`HandleCall<HostEnvelope<Q>>` handler. The envelope subscriber is the channel
address, not an authentication claim. Validate app-run/auth-generation claims in
the app service and use existing `ServiceContext::monitor`/`send` plus `DOWN` handling
for subscription cleanup. A disconnected mount must not subscribe.

`resume_host(continuation, reply, original, ctx)` returns `ViewReady` directly.
Original is `None` for mount and contains socket assigns for later callbacks.
Temporary pre-host assigns are discarded, and no intermediate push, navigation
or event acknowledgement is applied. Host failure is a typed `Timeout`/`ServerDown`/
`InvalidReply` input; caller exit or VM stop suppresses the continuation. A timeout
cannot establish that the service refused an effect: retain operation identity
and use read-only acknowledgement recovery rather than automatically retrying.

The service must reply promptly with accepted/busy/rejected or already published
data. Native I/O/RPC/worker settlement runs under its existing worker owners,
which later send ordinary info messages. Reserved cleanup admission and replay
rules belong to the app protocol. No global app map or host-runtime hook is needed.

The [Tokenboard example README](../../examples/tokenboard/README.md) gives its
host-Mix setup, and the
[LiveView parity README](../../acceptance/liveview_parity/README.md) documents
the independent stock-Phoenix wire and browser comparisons. A production
application owns its locked BEAM application, endpoint,
router, layout, framework assets and offline runtime packaging. Compile the public
`dreamvm_liveview_adapter.ex` source or load the shipped fixture. A consumer using
a newer patched framework graph must qualify that exact graph separately.

## Run the Elixir acceptance application

Install the pinned tools and prepare the fixture from the workspace root:

```console
mise install
just acceptance-fixtures
```

Run the Phoenix feature check or the full acceptance suite:

```console
just acceptance-test phoenix_features
just acceptance
```

The feature test covers JSON endpoints and BEAM application behavior. Other
acceptance binaries cover LiveView WebSocket joins and events, cross-node
PubSub and Presence, Channels, HTTP/2, and TLS. See the
[acceptance guide](../reference/rust-sdk/acceptance.md) for the exact test
surface and commands.

## Develop and deploy

The assembled executable can run the application's Mix commands:

```console
./build/bin/dreamvm mix phx.server
```

`just acceptance-phoenix-reload` edits an Elixir module and resource, then
checks that Phoenix serves the new revision. For an existing Mix release,
use DREAM's compatibility entries as described in [Deployment](deployment.md).

Runtime-installed compiled Rust service factories can be started from BEAM;
see [Use Erlang and Rust](erlang-with-rust.md). Use a service when Rust should
own its receive loop and service state. A Rust LiveView instead supplies
callbacks to Phoenix while its socket retains the assigns.

See the [Rust LiveView SDK reference](../reference/rust-sdk/liveview.md) for
exact template allowlists, default phase admission budgets, `InternalRoute`
rules, and `HostProtocol` contracts, [known limitations](../reference/known-limitations.md)
before a production trial, and [What works today](../reference/what-works.md)
for the checked scenarios.
