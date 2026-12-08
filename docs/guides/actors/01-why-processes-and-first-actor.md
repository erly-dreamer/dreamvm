# Your first actor

Give a book's price to an isolated process so that several clients can request
a quote while a bookseller updates the price. You'll register the actor under
a name, ask for a typed reply with a call, change the price with a
fire-and-forget cast, and use a `ReplyTo` when the answer has to wait.

## Call the price desk

A process owns its state and handles one mailbox message at a time.
Erlang's `gen_server` and Elixir's `GenServer` are the standard BEAM
interfaces for a request/reply server process. Both can call
the Rust desk by its registered name, the atom `book_prices` (Elixir's
`:book_prices`). An atom is an interned symbolic name. Run the calls on the
node hosting that desk. For an existing BEAM application, follow the
[Erlang integration guide](../polyglot/05-erlang-and-gleam-with-rust.md) or see how to
[supervise a Rust service from Elixir](../polyglot/04-elixir-with-rust.md).
Either client can set the unit price to 250 cents and ask for three books.

```erlang
ok = gen_server:cast(book_prices, {set_price, 250}).
750 = gen_server:call(book_prices, {quote, 3}).
```

```elixir
:ok = GenServer.cast(:book_prices, {:set_price, 250})
750 = GenServer.call(:book_prices, {:quote, 3})
```

The cast lets the bookseller move on as soon as it sends the update. The call
from the same process reaches the same server after that update, so the 750
is a quote at the new price. A successful cast alone gives no acknowledgement
from the server.

## Give the price an owner in Rust

Create a binary with `cargo new book-prices` and add these entries under
`[dependencies]` in its `Cargo.toml`.

```toml
dreamvm = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Put the program below in `src/main.rs`. A `TypedGenServer` is a
server whose Rust types describe the messages it accepts. On a Rust tuple
struct, `Encode` turns the type name into a snake_case atom and appends the
fields in order. That's why `Quote(3)` reaches Erlang as `{quote, 3}` and
Elixir as `{:quote, 3}`.

Each handler borrows the desk's state for one turn. `Calls` describes
requests that expect a reply, `Cast` describes fire-and-forget updates,
and `Info` describes unwrapped messages such as a monitor notification
when a watched process exits.
This desk uses `NoMessage` for `Info` because it only handles prices.

If clients need several kinds of reply, list the request types in `calls!`
and implement `HandleCall` for each one. A plain named-field map struct with
`#[derive(Request)]` rejects undeclared keys. A request for
`quantity` won't consume one that also carries `currency`. To accept extra
keys, opt in with `#[term(open_map)]` and put that request after more
specific ones because the first matching decoder handles the call. For an
Elixir struct, the module tag selects the request and extra keys are allowed.

Give `ServiceSpec::builder` a factory so each start gets a fresh desk. The
builder exposes the fields selected by `Inspect` to diagnostic tools,
sets a deadline for initialization, and registers the name callers use.
A process identifier (pid) addresses one particular desk even if a
replacement later takes its name.

```rust
use dreamvm::prelude::*;
use std::time::Duration;

#[derive(Encode, Decode, Request)]
#[reply(u64)]
struct Quote(u32);

#[derive(Encode, Decode)]
struct SetPrice(u32);

#[derive(Inspect)]
struct PriceDesk {
    cents: u32,
}

impl TypedGenServer for PriceDesk {
    type Calls = Quote;
    type Cast = SetPrice;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        price: SetPrice,
        _: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        self.cents = price.0;
        TypedAction::Continue
    }
}

impl HandleCall<Quote> for PriceDesk {
    fn handle_call(
        &mut self,
        qty: Quote,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        TypedCallReply::Reply(u64::from(self.cents) * u64::from(qty.0))
    }
}

type Error = Box<dyn std::error::Error>;

async fn quote_books(node: Node) -> Result<u64, Error> {
    let desk = ServiceSpec::builder(|| PriceDesk { cents: 100 })
        .inspectable()
        .init_timeout(Duration::from_secs(2))
        .named("book_prices")
        .build();
    node.spawn_service(desk).await?;
    node.cast("book_prices", SetPrice(250)).await?;
    Ok(node.call("book_prices", Quote(3), Duration::from_secs(2)).await?)
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let (quote, shutdown) = Vm::run(VmConfig::new(), quote_books).await?;
    println!("{} cents", quote?);
    assert_eq!(shutdown, ShutdownOutcome::Drained);
    Ok(())
}
```

Run `cargo run` from the project directory. The printed `750 cents` came
from the process that handled the cast. By the time you print the quote,
`Vm::run` has also stopped the VM. The first `?` checks the VM lifecycle,
while `quote?` checks the work done inside it. A separate shell has its
own node and name registry.

To try the Erlang client in this program, install OTP (Erlang's runtime
and standard libraries) and pass `VmConfig::with_otp()?` to `Vm::run`.
Replace the final `Ok(...)` in `quote_books` with these lines to call the
standard library's `gen_server:call/2` (two arguments).

```rust,ignore
let args = (atom("book_prices"), Quote(3));
Ok(node.eval("gen_server", "call", args, Duration::from_secs(2)).await?)
```

With Elixir installed, use `VmConfig::with_elixir()?` and the module name
`"Elixir.GenServer"` for `GenServer.call/2`. Either version prints the same
750 cents because the desk receives the same tagged request.

## Start the desk from a BEAM application

In a mixed application, put the original desk definition and handlers in
the Rust crate linked into the BEAM application. Add this constructor so
the caller can supply the opening price. `register_service!` decodes the
BEAM argument into an owned Rust value, here a `u32`. The constructor moves
that price into the factory so a later start can use it again.

```rust,ignore
fn open_desk(cents: u32) -> ServiceSpec {
    ServiceSpec::builder(move || PriceDesk { cents })
        .inspectable()
        .build()
}

dreamvm::register_service!("price_desk", open_desk);
```

Start the service from either shell in the linked application. The first
name selects the constructor and the last names this running desk.

```erlang
{ok, _Pid} = dreamvm_native:spawn_link(price_desk, 100, book_prices).
100 = gen_server:call(book_prices, {quote, 1}).
```

```elixir
{:ok, _pid} = DreamVM.Native.spawn_link(:price_desk, 100, :book_prices)
100 = GenServer.call(:book_prices, {:quote, 1})
```

The reply comes from the Rust desk initialized with the price your shell
supplied. Another desk can use the same constructor with a different name
and opening price.

If setup needs I/O, use `ServiceSpec::builder_async`. Its initializer takes
an owned `ServiceInitContext` and can return an `async move` block directly.
The future must be `Send + 'static`, so it can keep that context across an
await without `Box::pin`. Calls through the context expire when startup
finishes or its deadline passes. If your Rust
host already owns a single initialized instance, pass it to
`node.spawn_service_once_with(instance, OnceServiceOptions::named("book_prices")).await?`
with `OnceServiceOptions` from `dreamvm::process`.

## Reply after the handler returns

Suppose a quote now needs a price from a supplier over the network. A
callback can hand the caller's single-use return address (`ReplyTo`) to the
task fetching the price. Returning `NoReply` frees the desk to take the next
message while the supplier is still working.

Return to the standalone `book-prices` project for this variation. The
synchronous handler runs on a VM scheduler. To launch the lookup on
your application's Tokio runtime, replace the original desk definition
with one that holds a handle to that runtime.

```rust
# use dreamvm::prelude::Inspect;
#[derive(Inspect)]
struct PriceDesk {
    cents: u32,
    #[inspect(skip)]
    tasks: tokio::runtime::Handle,
}
```

Inside `quote_books`, replace the `let desk = ...;` statement with these
lines so that each new desk gets a handle.

```rust,ignore
let tasks = tokio::runtime::Handle::current();
let desk = ServiceSpec::builder(move || PriceDesk {
    cents: 100,
    tasks: tasks.clone(),
})
.inspectable()
.named("book_prices")
.build();
```

Replace the original `impl HandleCall<Quote> for PriceDesk` with this block
and its helper. The task yields once in place of waiting on a real supplier,
so you can run it with the same dependencies.

```rust,ignore
impl HandleCall<Quote> for PriceDesk {
    fn handle_call(
        &mut self,
        qty: Quote,
        ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<u64, Self> {
        let unit_price = self.cents;
        reply_when_ready(&self.tasks, ctx, async move {
            tokio::task::yield_now().await;
            u64::from(unit_price) * u64::from(qty.0)
        })
    }
}

fn reply_when_ready(
    tasks: &tokio::runtime::Handle,
    ctx: &mut ServiceContext<'_>,
    quote: impl std::future::Future<Output = u64> + Send + 'static,
) -> TypedCallReply<u64, PriceDesk> {
    let to = ctx.take_reply_to().expect("active quote call");
    let node = ctx.node().clone();
    tasks.spawn(async move {
        let cents = quote.await;
        if let Err(error) = node.reply(to, cents) {
            eprintln!("could not reply to quote: {error}");
        }
    });
    TypedCallReply::NoReply
}
```

Run `cargo run` again. The caller still receives 750 cents. This time the
Tokio task sends the reply using the token it took from the handler.
A different VM rejects the token with `SendError::ForeignReplyHandle`.
If the caller times out, its reply address expires while the supplier's
task can keep running. Retrying can send the supplier a second request.

Try the [rate limiter](../../../examples/01-rust-rate-limiter/README.md) to
see two independent actors spend and replenish their own credits. Continue
with [messages, terms, and codecs](02-messages-terms-and-codecs.md) to design
the values your own clients will send.
