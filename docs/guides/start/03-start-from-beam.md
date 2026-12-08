# Start from Erlang, Elixir, or Gleam

Call a Rust function from a test written in your own language. You'll generate
a project, run its tests on DREAM, and try the same function with fresh inputs
in a development shell.

| If you know BEAM | What you'll see on the Rust side |
| --- | --- |
| A package built by rebar3, Mix, or Gleam | A *crate* is a Rust package. Cargo builds it from its `Cargo.toml` manifest. |
| An exported function like `add/2` | `#[bif]` exposes a Rust function to BEAM. The arity (`2`) counts its arguments. |
| An integer in a function spec | `i64` accepts a signed integer that fits in 64 bits. DREAM converts the value at the call. |
| A stateful `gen_server` | A Rust service can own state behind a PID and handle the same call messages. |

## Create a project in your language

Follow the [installation guide](01-install.md) for the CLI and build tools.
You'll need Cargo to build Rust and your project's language toolchain on your
development machine. Run **one** of these commands in the directory where you
want to create `parcel`.

```sh
dreamvm new --erlang parcel
```

```sh
dreamvm new --elixir parcel
```

```sh
dreamvm new --gleam parcel
```

Each starter puts the BEAM application and tests in the usual places for its
language. From the project root, DREAM reads `dreamvm.toml` to find the native
crate and pick the test runner.

```sh
cd parcel
dreamvm test
```

A passing test means your language's test runner called Rust and compared the
returned integer to `42`. You can trace the whole call in two files.

## Read the two ends of the call

Open `native/service/src/lib.rs`. This is the addition function in all three
starters, along with the import that makes the attribute available.

```rust
use dreamvm::bif::bif;

#[bif(module = "dreamvm_math")]
pub fn add(a: i64, b: i64) -> i64 {
    a + b
}
```

The attribute gives BEAM the module name. Rust's `pub fn` declares a public
function, and the final expression supplies the return value. Here's where
the generated test uses it in each language.

**Erlang** (`test/parcel_tests.erl`, EUnit)

```erlang
rust_add_test() ->
    ?assertEqual(42, dreamvm_math:add(20, 22)).
```

**Elixir** (`test/parcel_test.exs`, ExUnit)

```elixir
test "Rust adds two integers" do
  assert :dreamvm_math.add(20, 22) == 42
end
```

**Gleam** (`test/parcel_test.gleam`, Gleeunit)

```gleam
@external(erlang, "dreamvm_math", "add")
fn add(a: Int, b: Int) -> Int

pub fn rust_add_test() {
  assert add(20, 22) == 42
}
```

Gleam uses the external declaration to type-check the call. In all three
languages the inputs reach the same Rust function on the calling process.

## Try another pair of inputs

Start the development session from the same directory.

```sh
dreamvm dev
```

At the Erlang shell (also used by the Gleam starter), try this call.

```erlang
dreamvm_math:add(-3, 10).
```

In the Elixir project's IEx shell, use the same inputs.

```elixir
:dreamvm_math.add(-3, 10)
```

Both expressions return `7`. The process that evaluated the expression can
use that integer immediately. The starter's `run/0` shows how to keep state
between calls. It starts a counter with its own PID and sends it an increment request.

## Bring an existing application

Run `dreamvm init` from the directory containing `mix.exs`, `rebar.config`,
or `gleam.toml` to generate a manifest for the project you already have.
Then use `dreamvm test` to exercise your own suite. The `add/2` example
comes with `dreamvm new`.

Keep routing, supervision, and business rules in the language where you
maintain them. Reach for a native function when you have a measured hot
calculation or a Rust library you want to call. To give one of those calls
a signature and test its failure cases, continue with
[Rust functions for BEAM callers](../polyglot/01-rust-bifs-for-beam.md).
