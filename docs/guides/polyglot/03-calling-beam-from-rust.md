# Call BEAM from a Rust application

Reuse a parcel pricing rule in Rust by loading the same compiled module your
BEAM application uses. You'll run the rule with a deadline, decode the price
into a Rust integer, and give repeated calls a typed Rust interface.

## Compile a rule in your language

A Rust host embeds the VM in its own executable. Erlang, Elixir, and Gleam
(with the Erlang target) all produce `.beam` files it can load. If you're
coming from BEAM, the pricing module below is ordinary application code.
Cargo builds the program that calls it.

Create a Rust binary project with `cargo new parcel_host` and enter its
directory. Choose one of these pricing modules and save it at the project
root. Each quotes the price of a small parcel and returns a domain error for
other sizes. The last export will let you check who made a call.

**Erlang** (`parcel_rates.erl`)

```erlang
-module(parcel_rates).
-export([valid/1, quote/1, caller/0]).

valid(Size) -> Size =:= <<"small">>.
quote(<<"small">>) -> {ok, 350};
quote(_) -> {error, unknown_size}.
caller() -> self().
```

**Elixir** (`parcel_rates.ex`)

```elixir
defmodule Parcel.Rates do
  def valid?(size), do: size == "small"
  def quote("small"), do: {:ok, 350}
  def quote(_size), do: {:error, :unknown_size}
  def caller, do: self()
end
```

Install Erlang/OTP for `erlc` or Elixir for `elixirc` using the
[build tool instructions](../start/01-install.md). With the compiler on your
shell's search path, compile your choice with `erlc parcel_rates.erl` or
`elixirc parcel_rates.ex`.
The outputs are `parcel_rates.beam` and `Elixir.Parcel.Rates.beam`,
respectively. For Gleam, run `gleam build` in your Erlang-target project
and take the module from `build/dev/erlang/<package>/ebin/`.

## Load the bytes and make one call

Add these entries to the existing `[dependencies]` section of `Cargo.toml`.

```toml
dreamvm = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Put this in `src/main.rs`. `VmConfig::with_otp()` finds the Erlang/OTP
runtime libraries for Erlang and Gleam. For the Elixir module, change that
line to `let config = VmConfig::with_elixir()?;` to make both Elixir and OTP
available. Load any application modules your rule calls as well.

```rust
use dreamvm::prelude::*;
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("pass a compiled .beam file")?;
    let bytes = std::fs::read(path)?;
    let config = VmConfig::with_otp()?;
    let vm = Vm::start(config).await?;
    let node = vm.node();
    let module = node.load_beam_bytes(&bytes).await?;

    let reply = node.eval::<Result<u64, Atom>>(
        module.as_str(), "quote", ("small",), Duration::from_secs(2),
    ).await?;
    assert_eq!(reply, Ok(350));
    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

Run `cargo run -- parcel_rates.beam` for Erlang or
`cargo run -- Elixir.Parcel.Rates.beam` for Elixir. A successful run passes
the assertion and exits. Rust got the atom naming the module from the loaded
bytecode, and the codec decoded its tagged reply into `Ok(350)`. To exercise
the error case, change `"small"` to `"large"` in the call and change the assertion to
`assert_eq!(reply, Err(atom("unknown_size")))`.

## Choose arguments and an execution bound

In `node.eval::<Resp>(module, function, args, timeout)`, specify only the
response type. `EvalArgs` infers the arguments from their values. Use `()`
for zero arguments, `(x,)` for one, and `(x, y)` for two. Use `((x, y),)`
to pass one tuple, or `(vec![x, y],)` to pass one list.

Each eval starts a fresh BEAM process when the Rust future is first polled.
A timeout terminates the helper. Dropping the future after polling requests
termination and discards a late reply. An unpolled future starts no
process. Messages already sent by the helper may still reach their recipients.

If the limits you care about are work and idle time, use `eval_bounded`.
After loading the pricing module, add this call to `caller/0` inside
`main`, before stopping the VM.

```rust
use dreamvm::process::EntryBudget;

let budget = EntryBudget {
    max_reductions: 100_000,
    max_idle: Duration::from_secs(1),
};
let pid = node.eval_bounded::<Pid>(module.as_str(), "caller", (), budget).await?;
println!("Pricing ran on {pid:?}");
```

The returned PID identifies the helper that ran the function. Reductions
measure VM work, and idle time accrues while nothing is runnable. Use the
wall-clock timeout on `eval` when you need an elapsed-time deadline.

## Give repeated calls a Rust signature

A `#[beam_module]` block declares the exports Rust expects. Put these
declarations at module scope in `src/main.rs` for the Elixir target.

```rust
use dreamvm::imports::beam_module;

#[derive(Debug, Decode, PartialEq)]
pub enum QuoteError {
    UnknownSize,
}

pub type Quote = Result<u64, QuoteError>;

#[beam_module(elixir = "Parcel.Rates")]
mod rates {
    #[import(name = "valid?")]
    pub fn valid(size: &str) -> bool;

    #[import]
    pub fn quote(size: &str) -> Quote;

    #[import(process)]
    pub fn caller() -> Pid;
}
```

For the Erlang target use `#[beam_module("parcel_rates")]` and change
`#[import(name = "valid?")]` to `#[import]`, since Erlang exports
`valid/1`. The Rust call sites below stay the same. In the Elixir binding
the macro adds the `Elixir.` module prefix, while `name` preserves the
question mark in the function atom.

After `load_beam_bytes` and before `vm.stop()`, try both a valid parcel and
an unknown size.

```rust
use dreamvm::imports::ImportError;

node.verify_beam_module_exports()?;
let timeout = Duration::from_secs(2);
assert!(rates::valid(&node, "small", timeout).await?);
assert_eq!(rates::quote(&node, "small", timeout).await?, 350);
assert!(matches!(
    rates::quote(&node, "large", timeout).await,
    Err(ImportError::Domain(QuoteError::UnknownSize))
));
```

Export verification checks the module, function name, and arity against the
loaded code. The returned term is checked when the function runs.
`ImportResultPolicy` follows the Rust type, so the `Quote` alias gets the
same handling as `Result<u64, QuoteError>`: the success wrapper yields the
price and the error tuple yields `ImportError::Domain`. A timeout, BEAM
exception, or reply of the wrong shape is a separate import error.

## Run an import as the calling process

A plain `#[import]` call through `&Node` has the fresh process and timeout
you used for the price lookup. The `#[import(process)]` on `caller` instead
takes a process context. Inside a Rust async actor, use it like this:

```rust
use dreamvm::imports::ImportError;

async fn caller_pid(ctx: &mut AsyncCtx) -> Result<Pid, ImportError> {
    rates::caller(ctx).await
}
```

Here `caller/0` returns the Rust actor's own PID and can see its mailbox and
process dictionary. Use a process import when that identity is part of the
contract. For callbacks initiated by Erlang or Elixir, follow
[Call back on the same BEAM process](02-reentrant-bifs-and-closures.md).
