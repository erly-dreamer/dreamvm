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
[Erlang integration guide](../polyglot/05-erlang-and-gleam-with-rust.md) or the
[mixed Elixir and Rust example](../../../examples/06-rust-and-elixir-services/README.md).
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

Put the next three Rust blocks in `src/main.rs`. A `TypedGenServer` is a
server whose Rust types describe the messages it accepts. On a Rust tuple
struct, `Encode` turns the type name into a snake_case atom and appends the
fields in order. That's why `Quote(3)` reaches Erlang as `{quote, 3}` and
Elixir as `{:quote, 3}`.

```rust
use dreamvm::prelude::*;
use std::time::Duration;

#[derive(Encode, Decode, Request)]
#[reply(u64)]
struct Quote(u32);

#[derive(Encode, Decode)]
struct SetPrice(u32);

struct PriceDesk {
    cents: u32,
}
```

Each handler borrows the desk's state for one turn. `Calls` describes
requests that expect a reply, `Cast` describes fire-and-forget updates,
and `Info` describes unwrapped messages such as a monitor notification
when a watched process exits.
This desk uses `NoMessage` for `Info` because it only handles prices.

```rust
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
```

`ServiceSpec::typed` takes a factory for the initial state. Callers can look
up the registered name each time. A process identifier (pid) addresses one
particular desk, even if a replacement later takes its name.

```rust
type Error = Box<dyn std::error::Error>;

async fn quote_books(node: Node) -> Result<u64, Error> {
    let desk = ServiceSpec::typed(|| PriceDesk { cents: 100 })
        .registered(atom("book_prices"));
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

```rust
let args = (atom("book_prices"), Quote(3));
Ok(node.eval("gen_server", "call", args, Duration::from_secs(2)).await?)
```

With Elixir installed, use `VmConfig::with_elixir()?` and the module name
`"Elixir.GenServer"` for `GenServer.call/2`. Either version prints the same
750 cents because the desk receives the same tagged request.

## Reply after the handler returns

Suppose a quote now needs a price from a supplier over the network. A
callback can hand the caller's single-use return address (`ReplyTo`) to the
task fetching the price. Returning `NoReply` frees the desk to take the next
message while the supplier is still working.

The synchronous handler runs on a VM scheduler. To launch the lookup on
your application's Tokio runtime, replace the original desk definition
with one that holds a handle to that runtime.

```rust
struct PriceDesk {
    cents: u32,
    tasks: tokio::runtime::Handle,
}
```

Inside `quote_books`, replace the `let desk = ...;` statement with these
lines so that each new desk gets a handle.

```rust
let tasks = tokio::runtime::Handle::current();
let desk = ServiceSpec::typed(move || PriceDesk {
    cents: 100,
    tasks: tasks.clone(),
})
.registered(atom("book_prices"));
```

Replace the original `impl HandleCall<Quote> for PriceDesk` with this block
and its helper. The task yields once in place of waiting on a real supplier,
so you can run it with the same dependencies.

```rust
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
