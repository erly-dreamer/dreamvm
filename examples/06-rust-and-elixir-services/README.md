# Example 06: Rust and Elixir Services

## The Everyday Problem

An online store keeps an in-memory cache of stock levels so checkout can
reserve items without a database round trip for every click. The team wants
that cache in Rust, while the order workflow and the regional tax rules stay in
Elixir, where the business logic already lives.

The usual way to split the work is two services talking over HTTP or gRPC.
That adds serialization, a network hop on every reservation, and a second
deployment to keep running. This example runs both halves in one program: a
Rust binary boots DREAM, the Elixir application supervises the Rust cache like
any other child process, and each side calls the other directly.

## New Concepts in Plain English

- **Booting from the project file (`VmConfig::from_project`):** `main` reads
  `dreamvm.toml` to learn that the program needs Elixir, where the compiled
  Mix application is, and which application to start (`fulfillment`). The Rust
  code does not hard-code paths or versions.
- **A Rust service the Elixir supervisor starts (`register_service!`,
  `DreamVM.Native.spawn_link/3`):** The Rust crate registers its
  `InventoryCache` service under the name `inventory_cache`. Elixir's
  supervisor starts it with `DreamVM.Native.spawn_link/3`, which returns
  `{:ok, pid}` like a GenServer's `start_link`, so restarts and shutdown follow
  normal OTP rules. Elixir then talks to it with `GenServer.call/2`. For Rust
  developers: a supervisor is a process that starts child processes and
  restarts them when they fail.
- **Calling Elixir from Rust with types (`#[beam_module]`, `#[import]`):** A
  body-less Rust signature such as `fn calculate(region: String,
  subtotal_cents: i64) -> i64` becomes a function that runs
  `Fulfillment.TaxPolicy.calculate/2`. When the Elixir code raises, Rust gets
  `ImportError::Raised` with the Elixir exception instead of a crash. For
  Elixir developers: a Rust `Result` is either `Ok(value)` or `Err(error)`,
  much like `{:ok, value}` and `{:error, reason}`.
- **Shared data and live inspection (`#[resource]`, `#[derive(Inspect)]`):** A
  resource is Rust data that Elixir holds as an opaque reference. The catalog
  is created once in Rust; Elixir can keep and pass around its reference while
  every holder sees the same value. `#[derive(Inspect)]` lets
  `DreamVM.Native.inspect_state/1` show the cache's fields as an Elixir map,
  with `#[inspect(redact)]` fields replaced by `:"$redacted"`.

## Step-by-Step Walkthrough

`dreamvm run` compiles the Mix project in `beam/`, then runs `src/main.rs`:

1. **Step 1 - Boot from `dreamvm.toml` and place an order from Elixir:**
   `Vm::start_blocking(VmConfig::from_project()?)` starts DREAM and the
   `fulfillment` application, whose supervisor starts the Rust inventory cache.
   Rust then calls Elixir's `Checkout.place_order("mug", 2, "US-CA")`, which
   asks the cache for the price and reserves two mugs.
2. **Step 2 - Call Elixir from Rust:** Rust asks the cache for a poster's
   price, then calls `TaxPolicy.calculate/2` through the typed import for
   Germany. For `"Atlantis"`, which has no tax rate, the Elixir function raises
   and Rust receives `ImportError::Raised` with the exception message.
3. **Step 3 - Share the catalog and inspect the cache:** Elixir returns the
   catalog reference it got from the cache. Rust reads it and sees the lookup
   count from the earlier steps, because every handle points at the same
   catalog. `Checkout.cache_state/0` shows the cache's fields, with the
   warehouse API key redacted.
4. **Step 4 - Replace Elixir code under a running Rust service:** Rust
   compiles `beam/updates/tax_policy.ex`, a new version of `TaxPolicy` with
   Germany's rate raised to 20%, into the running VM with
   `Code.compile_file/1`. Elixir prints a "redefining module" warning, and the
   next German quote uses the new rate. The cache keeps its process id and its
   reservation count, because replacing a module does not restart the
   processes that call it.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `src/stock_service.rs` | **DREAM (Rust)** | The `InventoryCache` service, its requests (`reserve`, `price`, `catalog`), and `register_service!` |
| `src/catalog_resource.rs` | **DREAM (Rust)** | `CatalogIndex`, the `#[resource]` that Rust and Elixir share |
| `beam/lib/fulfillment/checkout.ex` | **DREAM (Elixir)** | Places orders with `GenServer.call/2` and reads the cache state with `DreamVM.Native.inspect_state/1` |
| `beam/lib/fulfillment/tax_policy.ex` | **DREAM (Elixir)** | Regional tax rates; raises for an unknown region |
| `src/tax_import.rs` | **DREAM (Rust)** | The `#[beam_module]` declaration that calls `TaxPolicy.calculate/2` from Rust |
| `beam/updates/tax_policy.ex` | **DREAM (Elixir)** | The next version of `TaxPolicy`, which Step 4 loads into the running program |
| `beam/lib/fulfillment/application.ex` | **Host Support (OTP)** | The Elixir supervisor that starts the Rust cache with `DreamVM.Native.spawn_link/3` |
| `src/lib.rs` | **Host Support** | Makes the service a library, so `dreamvm test` can load it into the ExUnit VM |
| `src/main.rs` | **Entrypoint & Tests** | Boots DREAM from `dreamvm.toml`, runs Steps 1-4, and checks the results in a test |
| `beam/test/fulfillment_test.exs` | **Tests (ExUnit)** | Orders, stock limits, tax errors, redaction, and restarts through the supervisor |
| `dreamvm.toml` | **Config** | Declares the Elixir runtime, the `beam/` Mix project, and the application to start |
| `Cargo.toml` | **Build Manifest** | Depends on `dreamvm` with its default features |
| `beam/mix.exs` | **Build Manifest** | The Mix project for the `fulfillment` application |

The project uses the default `dreamvm` profile, which links the BEAM engine,
OTP and Elixir support, and Rust services. Elixir and Erlang come from the
versions installed for the project (for example with `mise install`).

## Run and Test

```bash
cd examples/06-rust-and-elixir-services
dreamvm run
dreamvm test
```

`dreamvm run` compiles the Mix project before it starts the Rust program, and
`dreamvm test` runs the ExUnit suite in `beam/` and then `cargo test`. Plain
`cargo run` and `cargo test` also work once the Mix project is compiled:
`VmConfig::from_project()` finds the compiled Elixir code in
`beam/_build/dev/lib` (or the environment `MIX_ENV` names).

Expected output from `dreamvm run`:

```text
Step 1: Elixir placed an order through the Rust cache: OrderSummary { remaining: 3, subtotal_cents: 2400, tax_cents: 174 }
Step 2: a 2500 cent poster has 475 cents of German tax
Step 2: Atlantis -> ImportError::Raised: no tax rate for region "Atlantis"
Step 3: the catalog handle Elixir holds has served 2 lookups
Step 3: cache state seen from Elixir: %{available: %{"mug" => 3, "poster" => 2, "tote" => 10}, reservations: 1, warehouse_api_key: :"$redacted"}
Step 4: after the TaxPolicy update the poster has 500 cents of German tax; same cache process: true, reservations kept: 1
```

### Try It Live

```bash
dreamvm dev --once
```

`dreamvm dev --once` compiles the Mix project and builds the Rust program the
same way `dreamvm dev` would, then exits, which makes it a quick check that
both halves build. A full `dreamvm dev` session rebuilds and restarts the
program when you save a file under `src/` or `beam/lib/`, but this program
runs its four steps and stops, so the session ends with it. To change code
while the program keeps running, follow Step 4: compile the new module into
the running VM, and the Rust service keeps its state.
