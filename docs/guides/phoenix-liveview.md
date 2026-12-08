# Phoenix and LiveView on DREAM

DREAM runs standard Phoenix applications (LiveView, Channels, PubSub, Presence,
HTTP/2, TLS, and distribution) as BEAM code, and also ships `dreamvm-liveview`
so you can write typed LiveViews in Rust that execute directly on Phoenix's
LiveView channel process through `use DreamVM.LiveView`.

See [the Phoenix and Rust LiveView example](../../examples/10-phoenix-rust-liveview/README.md)
for a runnable live service-health dashboard combining Phoenix with Rust views,
`heex!`, `heex_svg!`, `KeyedRows`, and PubSub. For exact template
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
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<CounterAssigns>, ViewError> {
        Ok(ctx.ready(CounterAssigns { count: 0 }))
    }

    async fn handle_event(
        Event::Set { count }: Event,
        mut assigns: CounterAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<CounterAssigns>, LiveViewError> {
        assigns.count = count.parse().map_err(|_| ViewError::InvalidField)?;
        Ok(ViewReady::new(assigns))
    }
}

register_live_view!(Counter);
```

Browser form values arrive as strings (parse numeric values explicitly), while
socket assigns support standard Rust integers (`i8` through `i64`, `isize`,
`u8` through `u64`, `usize`), finite `f64`, `bool`, `String`, `Option<T>`, and
bounded `Vec<T>`. Use `NoInfo` / `NoEvent` when a view handles no server
messages or browser events, and derive `#[derive(Field)]` on server `Info`
messages. `mount` and `handle_params` receive
`Payload` values that carry the active phase budget, so `params.get::<T>("key")?`
and `params.get_str("key")?` work directly. Return
`Ok(ViewReady::new(assigns).push_event("name", [("k", v)])?)` to push client
events, `.reply([("ok", true)])?` to acknowledge an event, or
`.push_patch` / `.push_navigate` with a checked `InternalRoute`.

## Call services and subscribe to PubSub

`handle_event` and `handle_info` are `async fn`s. Their `ViewCtx` can call a
Rust or Elixir service, call any BEAM function, send a message, or sleep,
without blocking a scheduler thread. `mount` and `handle_params` borrow the
request data, so they copy out what they need and return `ctx.async_step(...)`
to do the same.

Phoenix mounts a page twice: once for the plain HTTP response, and again when
the browser's WebSocket connects. Only the second process stays alive to
receive messages, so subscribe only when `ctx.connected()` is true.

This view subscribes to a topic when it mounts, and saves a form through a
Rust service. Deriving `Assigns` on `AlertDraft` decodes the nested inputs
`draft[label]` and `draft[note]`:

```rust
use std::time::Duration;

use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;

// `process` runs the call on the LiveView's own process, which makes that
// process the subscriber.
#[beam_module("Elixir.Phoenix.PubSub")]
mod pubsub {
    #[import(process)]
    pub fn subscribe(pubsub: Atom, topic: String) -> Atom;
}

#[derive(Assigns, Decode, Encode)]
struct AlertDraft {
    label: String,
    note: Option<String>,
}

#[derive(LiveEvent)]
enum DashboardEvent {
    Submit { draft: AlertDraft },
}

/// Broadcast as `{:raised, %{label: "disk full"}}`.
#[derive(Field)]
enum DashboardInfo {
    Raised { label: String },
}

/// Asks the registry to save a draft. The reply says whether it was accepted.
#[derive(Decode, Encode, Request)]
#[reply(bool)]
struct SaveAlert {
    draft: AlertDraft,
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
    type Info = DashboardInfo;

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
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<DashboardAssigns>, ViewError> {
        Ok(ctx.async_step(|ctx| {
            Box::pin(async move {
                if ctx.connected() {
                    let topic = "alerts".to_owned();
                    pubsub::subscribe(ctx, atom("Elixir.MyApp.PubSub"), topic).await?;
                }
                Ok(ViewReady::new(DashboardAssigns {
                    status: "idle".to_owned(),
                }))
            })
        }))
    }

    async fn handle_event(
        DashboardEvent::Submit { draft }: DashboardEvent,
        mut assigns: DashboardAssigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<DashboardAssigns>, LiveViewError> {
        let label = draft.label.clone();
        let save = SaveAlert { draft };
        let timeout = Duration::from_secs(2);
        assigns.status = match ctx.call(atom("alert_registry"), save, timeout).await {
            Ok(true) => format!("saved {label}"),
            Ok(false) => format!("rejected {label}"),
            Err(error) => format!("could not save {label}: {error}"),
        };
        Ok(ViewReady::new(assigns))
    }

    async fn handle_info(
        DashboardInfo::Raised { label }: DashboardInfo,
        mut assigns: DashboardAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<DashboardAssigns>, LiveViewError> {
        assigns.status = format!("alert: {label}");
        Ok(ViewReady::new(assigns))
    }
}

register_live_view!(DashboardView);

#[derive(Default)]
struct AlertRegistry;

impl TypedGenServer for AlertRegistry {
    type Calls = SaveAlert;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<SaveAlert> for AlertRegistry {
    fn handle_call(
        &mut self,
        request: SaveAlert,
        _ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<bool, Self> {
        TypedCallReply::Reply(!request.draft.label.trim().is_empty())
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

### What Phoenix sees

Phoenix still owns the socket, and every Rust callback runs on the LiveView
process, just as an Elixir callback would:

- **`self()` is the LiveView.** `ctx.pid()`, `self()` in any BEAM function the
  callback calls, and the caller a `GenServer` sees are the same process. A
  Rust service reads it with `ctx.client_pid()`, and can monitor it to clean up
  when the page closes.
- **One callback at a time.** While a callback waits, the LiveView handles no
  other event or message. Other processes keep running.
- **Assigns change at the end.** Phoenix sees new assigns, pushed events, and
  replies only when the callback returns `Ok`.
- **Errors crash the LiveView unless you handle them.** `?` on a failed call
  re-raises the original exception, or exits with `timeout` when `ctx.call`
  ran out of time. Phoenix logs it and the browser rejoins. Match on the
  result instead, as `handle_event` does above, to keep the page open.
- **A timeout does not undo work.** The service may still finish the request.
  Its late reply is dropped and never reaches `handle_info`.
- **Process exit cancels the callback.** If the LiveView process exits during a
  call, Rust drops the callback's future, runs its destructors, and publishes
  nothing. Work a service already accepted continues. A browser that
  disconnects does not stop the process by itself: Phoenix learns of it from a
  `:DOWN` message, which waits in the mailbox until the callback returns. Give
  each call a timeout so a closed page does not linger.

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
with `InternalRoute::parse` or `Href::parse` for external links, and finite
`SvgNumber` / `SvgPath` / `ViewBox` / `Translate` for SVG geometry). Static `href` and
`action` values are validated after HTML entity decoding, rejecting `javascript:`,
`data:`, and protocol-relative `//` schemes at expansion time. `<time datetime>`
accepts dynamic text only on `<time>` elements. The reserved field names
`flash`, `live_action`, and `streams` are rejected by `#[derive(Assigns)]`.

A `LiveStream<Row>` field declares a Phoenix-owned stream collection for
large or append-only lists. Put the stream field directly inside an element
with a non-empty static `id` and `phx-update="stream"`.

```rust
use dreamvm_liveview::prelude::*;

#[derive(Assigns)]
struct Message {
    body: String,
}

impl StreamRow for Message {
    const TEMPLATE: &'static Template<Self> =
        heex!(Self, "<li id={@stream_dom_id}>{@body}</li>");
}

#[derive(Assigns)]
struct Chat {
    messages: LiveStream<Message>,
}

let template = heex!(Chat, r#"<ul id="messages" phx-update="stream">{@messages}</ul>"#);
let ready = ViewReady::new(Chat { messages: LiveStream::new() }).stream(
    Chat::MESSAGES,
    [("message-42", Message { body: "Hello!".into() })],
    StreamInsert::append(),
).expect("stream rows fit the view budget");
```

`#[derive(Assigns)]` generates `Chat::MESSAGES` as a `StreamKey<Message>`.
Use that key with `stream` to queue a batch, `stream_insert` to queue one
row, and `stream_delete_by_dom_id` or `stream_clear` to remove rows. The
adapter fills `id={@stream_dom_id}` from the operation's DOM ID. Phoenix
applies the operations and prunes pending rows after each render.

For deletions, derive the stream-scoped DOM ID on the server from the
application key.

| Container | Rows owned by | Rust access | Use when |
|---|---|---|---|
| `KeyedRows<R>` | Rust assigns | `get`, `iter`, `get_mut` | The view inspects or sorts rows |
| `LiveStream<R>` | Phoenix socket | None (pending ops only) | Large or append-only lists |

Use `ctx.host_assign::<T>("key")` to read host-side socket assigns in `mount`
and `handle_params`, and `ctx.try_host_assign::<T>("key")` for three-state
`HostAssign::Absent | Nil | Present(val)` classification. Queue flash messages
with `ctx.put_flash("kind", "message")` and read the router action with
`ctx.live_action()`.

Keep JavaScript and stylesheets in your Phoenix layout and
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
