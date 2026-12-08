# Call a DREAM actor from Axum

This Rust host recipe connects an Axum HTTP handler to a DREAM actor on Tokio.
Share one actor across handlers, give requests a deadline, and finish admitted calls during shutdown.

- [Share a node and actor in Axum state](#share-a-node-and-actor-in-axum-state)
- [Map actor call failures to HTTP responses](#map-actor-call-failures-to-http-responses)
- [Cap concurrent calls with a semaphore](#cap-concurrent-calls-with-a-semaphore)
- [Drain actor calls on HTTP shutdown](#drain-actor-calls-on-http-shutdown)

## Share a node and actor in Axum state

Start the service once and put its handle in `axum::extract::State`. Cloning
the handle gives each handler the same destination, much like sharing a PID
(process ID) in Erlang or Elixir. Use `dreamvm = "0.1"`, `axum = "0.8"` and
Tokio 1 with the `macros`, `rt-multi-thread`, `net`, `signal` and `sync` features.

```rust,ignore
use axum::{Router, extract::State, routing::get};
use dreamvm::prelude::*;

#[derive(Clone)]
struct App {
    node: Node,
    prices: ProcessHandle,
}

async fn node_name(State(app): State<App>) -> String {
    app.node.name().to_string()
}

fn node_routes(app: App) -> Router {
    Router::new().route("/node", get(node_name)).with_state(app)
}
```

For a price service, this is the request and its receiver. Start it with
`node.spawn_service(ServiceSpec::typed(|| Prices)).await?` and use the
returned handle as `App::prices`. Keep the owning `Vm` in the server startup code.

```rust
# use dreamvm::prelude::*;
#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(u64)]
struct Quote {
    tickets: u32,
}

struct Prices;

impl TypedGenServer for Prices {
    type Calls = Quote;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Quote> for Prices {
    fn handle_call(&mut self, req: Quote, _: &mut ServiceContext<'_>) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(u64::from(req.tickets) * 14)
    }
}
```

`#[term(tuple)]` encodes `Quote` as a tagged BEAM tuple, such as
`{quote, 3}` in Erlang or `{:quote, 3}` in Elixir. A `TypedGenServer` is a
Rust server that declares which messages it handles. `Calls` expect a reply,
`Cast` is for one-way requests, and `Info` is for ordinary mailbox messages.
`NoMessage` marks a category this server does not handle.

## Map actor call failures to HTTP responses

Give an HTTP client a 504 when its upstream actor misses the reply deadline.
Use 503 when the actor or VM is unavailable, and keep unexpected errors visible as 500s.

```rust,ignore
use axum::http::StatusCode;
use std::time::Duration;

fn http_error(err: CallError) -> StatusCode {
    match err {
        CallError::Timeout => StatusCode::GATEWAY_TIMEOUT,
        CallError::ServerDown(_) | CallError::VmStopped | CallError::WorkerUnavailable(_) => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn quote(prices: &ProcessHandle, tickets: u32) -> Result<String, StatusCode> {
    let cents = prices.call(Quote { tickets }, Duration::from_millis(250))
        .await.map_err(http_error)?;
    Ok(format!("{cents}\n"))
}
```

A 504 tells the client when you stopped waiting. The actor can still complete
the request, which matters if you adapt a read-only quote into a purchase.

## Cap concurrent calls with a semaphore

Use a shared permit pool when a burst of connections could leave too many
handlers waiting for replies. Attach it to the quote route and keep each
permit alive across the call.

```rust,ignore
use axum::{Extension, routing::post};
use std::sync::Arc;
use tokio::sync::Semaphore;

const QUOTE_LIMIT: u32 = 32;

fn quote_routes(app: App, slots: Arc<Semaphore>) -> Router {
    Router::new()
        .route("/quote", post(limited_quote))
        .layer(Extension(slots))
        .with_state(app)
}

async fn limited_quote(
    State(app): State<App>,
    Extension(slots): Extension<Arc<Semaphore>>,
    body: String,
) -> Result<String, StatusCode> {
    let tickets = body.trim().parse().map_err(|_| StatusCode::BAD_REQUEST)?;
    let _permit = slots.try_acquire().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    quote(&app.prices, tickets).await
}
```

With 32 outstanding calls, the next valid quote gets a 503 before it sends
anything. The permit comes back on reply, timeout, or handler cancellation.
For a limit on work held by the receiver, [bound the grain queue](backpressure-and-bounded-work.md#reject-excess-grain-calls).

## Drain actor calls on HTTP shutdown

Use Axum's `with_graceful_shutdown` hook when the HTTP server owns the VM.
On Ctrl-C, request the whole permit pool. Calls already holding a permit
can finish against the live VM while new quote requests receive a 503.

```rust,ignore
use tokio::net::TcpListener;

async fn serve(
    listener: TcpListener,
    vm: Vm,
    prices: ProcessHandle,
) -> std::io::Result<()> {
    let app = App { node: vm.node().clone(), prices };
    let slots = Arc::new(Semaphore::new(QUOTE_LIMIT as usize));
    let router = node_routes(app.clone()).merge(quote_routes(app, slots.clone()));

    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            if let Err(err) = tokio::signal::ctrl_c().await {
                eprintln!("shutdown signal unavailable: {err}");
            }
            // Queuing for every permit gives outstanding calls time to finish.
            let _all = slots.acquire_many(QUOTE_LIMIT).await;
            slots.close();
            match vm.stop().await {
                Ok(ShutdownOutcome::Drained) => {}
                Ok(other) => eprintln!("VM shutdown ended with {other:?}"),
                Err(err) => eprintln!("VM shutdown failed: {err}"),
            }
        })
        .await
}
```

Every route that calls this actor must use the same pool for the drain to
cover it. Once the hook returns, Axum stops accepting connections and lets
the remaining HTTP responses finish.

To run the price endpoint, put the Rust snippets in `src/main.rs` with this
entry point. Start it with `cargo run`, then send
`curl -d 3 http://127.0.0.1:3000/quote` for a 42-cent quote.

```rust,ignore
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:3000").await?;
    let vm = Vm::start(VmConfig::new()).await?;
    let prices = vm.node()
        .spawn_service(ServiceSpec::typed(|| Prices))
        .await?;

    eprintln!(
        "Serving {} on http://{}",
        vm.node().name(),
        listener.local_addr()?,
    );
    serve(listener, vm, prices).await?;
    Ok(())
}
```
