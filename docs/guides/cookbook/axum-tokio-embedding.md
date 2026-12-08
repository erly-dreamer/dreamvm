# Call a DREAM service from Axum

Suppose your HTTP server sells tickets. Let one DREAM process own the price,
and give every Axum handler a reference to it. In Erlang or Elixir you'd
send a `gen_server` call to its PID (process ID). Here the Rust request type
also tells the caller what reply to expect.

Start with `cargo new ticket-desk`, then set the dependencies table in
`ticket-desk/Cargo.toml` to the following.

```toml
[dependencies]
dreamvm = "0.1"
axum = "0.8"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "net", "signal", "sync"] }
```

Put this in `src/main.rs`. The process holds the price in cents. Its callers
get a `PriceDesk`, a small application type that exposes just the quote
operation. Cloning it gives another handler access to the same process.

```rust
use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use dreamvm::prelude::*;
use tokio::{net::TcpListener, sync::Semaphore};

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(u64)]
struct Quote {
    tickets: u32,
}

struct Prices {
    cents_each: u64,
}

impl TypedGenServer for Prices {
    type Calls = Quote;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Quote> for Prices {
    fn handle_call(&mut self, req: Quote, _: &mut ServiceContext<'_>) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(u64::from(req.tickets) * self.cents_each)
    }
}

#[derive(Clone)]
struct PriceDesk(ProcessHandle);

impl PriceDesk {
    async fn quote(&self, tickets: u32) -> Result<u64, CallError> {
        self.0.call(Quote { tickets }, Duration::from_millis(250)).await
    }
}

#[derive(Clone)]
struct App {
    node: Node,
    desk: PriceDesk,
    callers: Arc<Semaphore>,
}

async fn quote(State(app): State<App>, body: String) -> Result<String, StatusCode> {
    let count = body.trim().parse().map_err(|_| StatusCode::BAD_REQUEST)?;
    let _slot = app.callers.try_acquire().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    match app.desk.quote(count).await {
        Ok(cents) => Ok(format!("{cents}\n")),
        Err(
            CallError::Timeout
            | CallError::ServerDown(_)
            | CallError::VmStopped
            | CallError::WorkerUnavailable(_),
        ) => Err(StatusCode::SERVICE_UNAVAILABLE),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn node_name(State(app): State<App>) -> String {
    app.node.name().to_string()
}

async fn serve(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
    let prices = node.spawn_service(ServiceSpec::typed(|| Prices { cents_each: 14 })).await?;
    let router = Router::new()
        .route("/quote", post(quote))
        .route("/node", get(node_name))
        .with_state(App {
            node: node.clone(),
            desk: PriceDesk(prices),
            callers: Arc::new(Semaphore::new(32)),
        });
    let listener = TcpListener::bind("127.0.0.1:3000").await?;
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            if let Err(err) = tokio::signal::ctrl_c().await {
                eprintln!("could not listen for Ctrl-C: {err}");
            }
        })
        .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(VmConfig::new()).await?;
    let http = serve(vm.node()).await;
    let stopped = vm.stop().await?;
    if stopped != ShutdownOutcome::Drained {
        return Err(format!("VM shutdown ended with {stopped:?}").into());
    }
    http
}
```

Run `cargo run` from the crate directory. In another terminal, ask for
three tickets.

```console
$ curl -sS -d 3 http://127.0.0.1:3000/quote
42
```

That price came back through the actor's mailbox. While the handler awaited
the reply, Tokio could serve another connection. Try `GET /node` to see the
name of the node that all those handlers share.

Up to 32 HTTP handlers can wait for a quote at once. When all the permits
are taken, the next request gets a 503 before it sends a message. A caller that
waits 250 ms can also get a 503, even if the actor later finishes its quote.
That distinction matters if you turn a price lookup into a purchase. The
[bounded work recipe](backpressure-and-bounded-work.md) shows how to cap work
at the receiver.

Press Ctrl-C in the server terminal. Axum stops accepting connections and
lets active requests finish. Only then does the owner stop the VM, so a
handler already waiting for its quote can still receive it.
