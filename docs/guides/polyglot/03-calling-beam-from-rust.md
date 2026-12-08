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
other sizes. The suffix in an export is its arity (argument count), so
`quote/1` takes one argument and `caller/0` takes none.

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
and take the module from `build/dev/erlang/<package>/ebin/`. The `ebin/`
directory holds the compiled `.beam` modules.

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

`#[tokio::main]` starts Rust's async runtime for the entry point, while
`Box<dyn std::error::Error>` lets it return different kinds of errors.
In `eval::<Result<u64, Atom>>`, the `::<Type>` syntax (the *turbofish*)
selects the reply type. An atom is a symbolic name such as `unknown_size`.

```rust,no_run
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
response type. The outer Rust tuple groups the arguments for the call.

| To pass | Write in Rust |
| --- | --- |
| No arguments | `()` |
| One value | `(x,)` |
| Two separate values | `(x, y)` |
| One tuple | `((x, y),)` |
| One list | `(vec![x, y],)` |

Rust futures are lazy. Erlang's `spawn` and Elixir's `Task.async` schedule
work immediately. Here `node.eval` encodes its arguments up front, but the
BEAM process starts only when the future is polled, usually by `.await`.
A timeout terminates that helper. Dropping a polled future requests
termination and discards a late reply. Messages the helper has already sent
may still reach their recipients.

If the limits you care about are work and idle time, use `eval_bounded`.
After loading the pricing module, add this call to `caller/0` inside
`main`, before stopping the VM.

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# async fn bound(node: &Node, module: Atom) -> Result<(), Box<dyn std::error::Error>> {
use dreamvm::process::EntryBudget;

let budget = EntryBudget {
    max_reductions: 100_000,
    max_idle: Duration::from_secs(1),
};
let pid = node.eval_bounded::<Pid>(module.as_str(), "caller", (), budget).await?;
println!("Pricing ran on {pid:?}");
# Ok(())
# }
```

The returned PID identifies the helper that ran the function. Reductions
measure VM work, and idle time accrues while nothing is runnable. Use the
wall-clock timeout on `eval` when you need an elapsed-time deadline.

## Give repeated calls a Rust signature

Put the shared reply type at module scope in `src/main.rs`.
`#[derive(...)]` generates Rust trait implementations, including `Decode`
to recognize the application's error atom.

```rust
# use dreamvm::codec::Decode;
use dreamvm::imports::beam_module;

#[derive(Debug, Decode, PartialEq)]
pub enum QuoteError {
    UnknownSize,
}

pub type Quote = Result<u64, QuoteError>;
```

Below it, add the binding that matches the module you compiled. For Erlang,
each Rust name matches an export in `parcel_rates`.

```rust
# use dreamvm::{imports::beam_module, process::{Atom, Pid}};
# type Quote = Result<u64, Atom>;
#[beam_module("parcel_rates")]
mod rates {
    #[import]
    pub fn valid(size: &str) -> bool;

    #[import]
    pub fn quote(size: &str) -> Quote;

    #[import(process)]
    pub fn caller() -> Pid;
}
# fn main() {}
```

For Elixir, the macro supplies the `Elixir.` module prefix. The `name`
attribute preserves the question mark on `valid?` while Rust calls it
`valid`.

```rust
# use dreamvm::{imports::beam_module, process::{Atom, Pid}};
# type Quote = Result<u64, Atom>;
#[beam_module(elixir = "Parcel.Rates")]
mod rates {
    #[import(name = "valid?")]
    pub fn valid(size: &str) -> bool;

    #[import]
    pub fn quote(size: &str) -> Quote;

    #[import(process)]
    pub fn caller() -> Pid;
}
# fn main() {}
```

After `load_beam_bytes` and before `vm.stop()`, try both a valid parcel and
an unknown size.

```rust,ignore
use dreamvm::imports::ImportError;

node.verify_beam_module_exports()?;
let timeout = Duration::from_secs(2);
assert!(rates::valid(node, "small", timeout).await?);
assert_eq!(rates::quote(node, "small", timeout).await?, 350);
assert!(matches!(
    rates::quote(node, "large", timeout).await,
    Err(ImportError::Domain(QuoteError::UnknownSize))
));
```

Export verification checks the module, function name, and arity against the
loaded code. The returned term is checked when the function runs.
Because `Quote` is a Rust `Result<u64, QuoteError>`, the generated
wrapper returns the price on success and `ImportError::Domain` for the
rule's error tuple. A timeout, BEAM exception, or reply of the wrong shape
is a separate import error.

## Run an import as the calling process

A plain `#[import]` call through `&Node` has the fresh process and timeout
you used for the price lookup. The `#[import(process)]` on `caller` instead
takes a process context. In [a Rust actor](../actors/01-why-processes-and-first-actor.md)
with an async receive loop, pass its `AsyncCtx` to the binding.

```rust,ignore
use dreamvm::imports::ImportError;
use dreamvm::prelude::*;

async fn caller_pid(ctx: &mut AsyncCtx) -> Result<Pid, ImportError> {
    rates::caller(ctx).await
}
```

Here `caller/0` returns the Rust actor's own PID and can see its mailbox and
process dictionary (its private key-value store). Use a process import
when that identity is part of the contract. For callbacks initiated by Erlang or Elixir, follow
[Call back on the same BEAM process](02-reentrant-bifs-and-closures.md).
