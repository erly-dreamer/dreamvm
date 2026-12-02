# Phoenix and LiveView on DREAM

DREAM runs standard Phoenix applications (LiveView, Channels, PubSub, Presence,
HTTP/2, TLS, and distribution) as BEAM code, and also ships `dreamvm-liveview`
so you can write typed LiveViews in Rust that execute directly on Phoenix's
LiveView channel process through `use DreamVM.LiveView`.

See [the Phoenix and Rust LiveView example](../../examples/10-phoenix-rust-liveview/README.md)
for a runnable live service-health dashboard combining Phoenix with Rust views,
`heex!`, `heex_svg!`, `KeyedRows`, and `HostProtocol`. For exact template
allowlists, phase budgets, and `InternalRoute` rules, read the
[Phoenix LiveView Rust SDK reference](../reference/rust-sdk/liveview.md).

## Write a typed LiveView in Rust

Phoenix retains the socket assigns, change tracking, and diffing; your Rust
callbacks decode declared typed fields and return the updated assigns:

```rust
use dreamvm_liveview::prelude::*;

#[derive(Assigns)]
struct CounterAssigns {
    count: i64,
}

#[derive(LiveEvent)]
enum Event {
    Set { count: String },
}

struct Counter;

impl LiveView for Counter {
    const NAME: &'static str = "counter";
    type Assigns = CounterAssigns;
    type Event = Event;
    type Info = NoInfo;
    type Host = NoHost;

    fn template() -> &'static Template<CounterAssigns> {
        heex!(
            CounterAssigns,
            "<div><p>{@count}</p><button phx-click=\"set\" phx-value-count=\"10\">Set to 10</button></div>"
        )
    }

    fn mount(
        _params: Payload<'_>,
        _session: Payload<'_>,
        _connect_params: Payload<'_>,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        Ok(ViewAction::ready(CounterAssigns { count: 0 }))
    }

    fn handle_event(
        Event::Set { count }: Event,
        mut assigns: CounterAssigns,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        assigns.count = count.parse().map_err(|_| ViewError::InvalidField)?;
        Ok(ViewAction::ready(assigns))
    }
}

register_live_view!(Counter);
```

Browser form values arrive as strings (parse numeric values explicitly), while
socket assigns support standard Rust integers (`i8` through `i64`, `isize`,
`u8` through `u64`, `usize`), finite `f64`, `bool`, `String`, `Option<T>`, and
bounded `Vec<T>`. Use `NoInfo` / `NoEvent` when a view handles no server
messages or browser events, and derive `#[derive(Field)]` on server `Info`
messages or `HostProtocol` continuations. `mount` and `handle_params` receive
`Payload` values that carry the active phase budget, so `params.get::<T>("key")?`
and `params.get_str("key")?` work directly (`ctx.connected()` distinguishes
dead renders from live WebSocket mounts). Return
`ViewAction::Ready(ViewReady::new(assigns).push_event("name", [("k", v)])?)`
to push client events, `.reply([("ok", true)])?` to acknowledge an event, or
`.push_patch` / `.push_navigate` with a checked `InternalRoute`.

## Handle nested forms and call a Rust service (`HostProtocol`)

Derive `Assigns` on a record to decode nested Phoenix form inputs such as
`draft[label]` and `draft[note]` directly inside `LiveEvent`. When a callback
needs data or admission from a VM-local Rust service, implement `HostProtocol`
and return `ViewAction::host(request, continuation)`:

```rust
use std::time::Duration;
use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;

#[derive(Assigns, Decode, Encode)]
struct AlertDraft {
    label: String,
    note: Option<String>,
}

#[derive(LiveEvent)]
enum DashboardEvent {
    Submit { draft: AlertDraft },
}

#[derive(Assigns, Decode, Encode, Request)]
#[reply(bool)]
struct SaveAlert {
    draft: AlertDraft,
}

struct AlertHost;

impl HostProtocol for AlertHost {
    type Request = SaveAlert;
    type Reply = bool;
    type Continuation = AlertDraft;

    const SERVICES: &'static [HostService] = &[
        HostService::new("alert_registry", Duration::from_secs(2)),
    ];

    fn service_index(_req: &Self::Request) -> usize {
        0
    }
}

#[derive(Assigns)]
struct DashboardAssigns {
    status: String,
}

struct DashboardView;

impl LiveView for DashboardView {
    const NAME: &'static str = "dashboard";
    type Assigns = DashboardAssigns;
    type Event = DashboardEvent;
    type Info = NoInfo;
    type Host = AlertHost;

    fn template() -> &'static Template<DashboardAssigns> {
        heex!(
            DashboardAssigns,
            "<div><p>{@status}</p><form phx-submit=\"submit\"><input name=\"draft[label]\"/><input name=\"draft[note]\"/><button type=\"submit\">Save</button></form></div>"
        )
    }

    fn mount(
        _params: Payload<'_>,
        _session: Payload<'_>,
        _connect_params: Payload<'_>,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        Ok(ViewAction::ready(DashboardAssigns {
            status: "idle".to_owned(),
        }))
    }

    fn handle_event(
        DashboardEvent::Submit { draft }: DashboardEvent,
        _assigns: DashboardAssigns,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        let label = draft.label.clone();
        Ok(ViewAction::host(
            SaveAlert { draft },
            AlertDraft { label, note: None },
        ))
    }

    fn resume_host(
        continuation: AlertDraft,
        reply: Result<bool, HostError>,
        _original: Option<DashboardAssigns>,
        _ctx: &ViewCtx<'_>,
    ) -> Result<ViewReady<DashboardAssigns>, ViewError> {
        let status = match reply {
            Ok(true) => format!("saved {}", continuation.label),
            Ok(false) => format!("rejected {}", continuation.label),
            Err(_) => "service unavailable".to_owned(),
        };
        Ok(ViewReady::new(DashboardAssigns { status }))
    }
}

register_live_view!(DashboardView);

#[derive(Default)]
struct AlertRegistry;

impl TypedGenServer for AlertRegistry {
    type Calls = HostEnvelope<SaveAlert>;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<HostEnvelope<SaveAlert>> for AlertRegistry {
    fn handle_call(
        &mut self,
        envelope: HostEnvelope<SaveAlert>,
        _ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<bool, Self> {
        TypedCallReply::Reply(!envelope.request.draft.label.trim().is_empty())
    }
}

async fn start_alert_registry(
    node: &Node,
) -> Result<ProcessHandle, dreamvm::process::SpawnError> {
    node.spawn_service(
        ServiceSpec::typed(AlertRegistry::default).registered(atom("alert_registry")),
    )
    .await
}
# fn main() {}
```

Bind `DashboardView` to an ordinary Phoenix LiveView module with
`use DreamVM.LiveView, view: "dashboard"` so multiple Rust and Elixir LiveViews
share a single `live_session` in your router:

```elixir
defmodule MyAppWeb.DashboardLive do
  use DreamVM.LiveView, view: "dashboard"
end

# In router.ex
live_session :default do
  live("/dashboard", MyAppWeb.DashboardLive, :index)
end
```

Mounting `DreamVM.LiveView.Adapter` directly with
`session: %{"dreamvm_view" => "dashboard"}` remains available as a fallback.

When a callback returns `ViewAction::host(SaveAlert { draft }, continuation)`,
`DreamVM.LiveView.Adapter` calls the registered Rust service with
`{self(), request}` (decoded on the service side as `HostEnvelope<SaveAlert>`),
and invokes `resume_host(continuation, reply, original_assigns, ctx)` with
either the typed reply or `HostError` (`Timeout`, `ServerDown`, or
`InvalidReply`, each implementing `Display` and `std::error::Error`). Validate
authorization claims inside the service and monitor `envelope.subscriber` for
`DOWN` cleanup rather than subscribing on a disconnected mount.

## Compose typed HTML and SVG components

Implement `ComponentAssigns` to reuse nested templates via `Component<A>`,
`Option<Component<A>>`, and `KeyedRows<A>` (ordered rows with unique integer or
string `RowKey` values). Deriving `Encode` and `Decode` alongside `Assigns`
lets a Rust service reply carry the same component types directly without a
separate DTO.

Use `heex!` for HTML roots and components, and `heex_svg!` for fragments
inserted inside an existing `<svg>` element:

```rust
# use dreamvm_liveview::prelude::*;
#[derive(Assigns)]
struct DiagramNode {
    label: String,
    destination: InternalRoute,
}

impl ComponentAssigns for DiagramNode {
    fn template() -> &'static Template<Self> {
        heex_svg!(
            Self,
            "<g><a href={@destination}><title>{@label}</title><circle r=\"4\"/></a></g>"
        )
    }
}
```

`heex!` and `heex_svg!` validate elements, attributes, and `{@field}` slots at
compile time (for example, `disabled={@busy}` for HTML booleans, `href={@destination}`
with `InternalRoute::parse`, and finite `SvgNumber` / `ViewBox` / `Translate`
for SVG geometry). Keep JavaScript and stylesheets in your Phoenix layout and
static assets. See the
[LiveView SDK reference](../reference/rust-sdk/liveview.md) for the full
element allowlist, `InternalRoute` rules, nested record key policy, and phase
`Limits`.

## Run, live-reload, and deploy

Inside a `dreamvm.toml` Phoenix project, start the interactive development loop
with:

```console
cd examples/10-phoenix-rust-liveview
dreamvm dev
```

`dreamvm dev` prepares `Elixir.DreamVM.LiveView.Adapter.beam`, preloads linked
Rust LiveView crates, starts Phoenix, and reloads Elixir, HEEx, and Rust edits
together. For production deployment, assemble one executable with
`dreamvm build --locked` (producing `build/<project.name>`) or run an existing
Mix release tree as described in the
[deployment reference](../reference/operations/deployment.md).

Use a release build of `dreamvm` (`cargo build --release -p dreamvm-cli`, see
[Install DREAM](install.md)) for Phoenix projects. A debug build compiles
Phoenix and its dependencies very slowly, so the first `dreamvm dev` or
`dreamvm build` can take many minutes.

To verify DREAM's Elixir Phoenix acceptance suite (HTTP/2, TLS, LiveView
WebSockets, Channels, PubSub, Presence, and multi-node clusters):

```console
just acceptance-fixtures
just acceptance-test phoenix_features
just acceptance
```

The [LiveView parity suite](../../acceptance/liveview_parity/README.md)
compares a Rust LiveView's wire output and browser behavior with stock Phoenix.

## Related reading

- [Phoenix and Rust LiveView example](../../examples/10-phoenix-rust-liveview/README.md)
- [Phoenix LiveView Rust SDK reference](../reference/rust-sdk/liveview.md)
- [Interactive development and hot reload](dev-workflow-and-hot-reload.md)
- [Test from BEAM](testing-from-beam.md) for running acceptance suites
- [DREAM features](../features.md) and [Known limitations](../reference/known-limitations.md)
