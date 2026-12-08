# Run tenant rules inside a Rust host

Run tenant-supplied Erlang or Elixir bytecode in Rust with hard limits on BEAM
execution work, VM-managed memory, and the operations a rule can call. Use
`ScriptSandbox` for a one-off calculation, or keep workers alive in a
`VmIsolate` and exchange typed values through an `IsolateBridge`.

| If the host needs to... | Choose | What the boundary covers |
| --- | --- | --- |
| Evaluate a rule and return its price | `ScriptSandbox` | One synchronous call on the Rust thread. The default pure surface allows arithmetic and denies file and network access. |
| Keep a tenant's workers and mailboxes between calls | `VmIsolate` | Private process state, per-tenant quotas, and execution the host can pause between turns. |
| Contain hostile bytecode or native code, or enforce a wall-clock kill deadline | [A separate OS process](../concepts/trust-and-isolation.md) | Give the worker its own OS permissions and resource limits. In-process controls can't contain hostile native code or prevent speculative side channels. |

## Evaluate a one-off rule with ScriptSandbox

Suppose a carrier charges 125 cents per parcel. You can write the pricing rule
in either language because both compilers produce a `.beam` file the Rust host
can load. Run `cargo new rule-host`, change into `rule-host`, and add the
`dreamvm` crate (Rust library package) under `[dependencies]` in `Cargo.toml`.

```toml
dreamvm = { version = "0.1", default-features = false, features = ["beam-core"] }
```

For Erlang, save `tenant_rules.erl` at the project root and compile it with
`erlc tenant_rules.erl`. The compiler comes with OTP, Erlang's runtime and
standard libraries. The export `fee/2` names a function with two arguments.

```erlang
-module(tenant_rules).
-export([fee/2]).

fee(Parcels, Rate) -> Parcels * Rate.
```

For Elixir, save `tenant_rules.ex` and run `elixirc tenant_rules.ex` in the
same directory. The compiler names the module `Elixir.TenantRules` on the
BEAM, so the file is called `Elixir.TenantRules.beam`.

```elixir
defmodule TenantRules do
  def fee(parcels, rate), do: parcels * rate
end
```

Put this in `src/main.rs`. A reduction is a unit of BEAM execution work. The
policy caps fuel for module load hooks as well as calls, and `eval_call` takes
the budget for this particular quote. Rust's `Result` carries a value on
success or a typed error on failure.

```rust,no_run
use dreamvm::sandbox::{IsolateMemoryQuota, SandboxPolicy, ScriptEvalError, ScriptSandbox};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os().nth(1).ok_or("pass a compiled rule file")?;
    let mut sandbox = ScriptSandbox::builder()
        .with_policy(SandboxPolicy::pure_script().with_max_fuel(Some(50_000)))
        .with_memory_quota(IsolateMemoryQuota {
            max_total_bytes: 16 * 1024 * 1024,
            max_binary_bytes: 256 * 1024,
            ..IsolateMemoryQuota::default()
        })
        .build()?;
    let module = sandbox.load_beam(&std::fs::read(path)?)?;
    match sandbox.eval_call::<i64>(module.as_str(), "fee", (3_i64, 125_i64), 10_000) {
        Ok(cents) => println!("{cents} cents"),
        Err(ScriptEvalError::FuelExhausted { budget_reds }) => {
            return Err(format!("quote exceeded {budget_reds} reductions").into());
        }
        Err(ScriptEvalError::MemoryQuotaExceeded) => return Err("quote exceeded memory".into()),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
```

The `::<i64>` syntax (called turbofish in Rust) selects a signed integer for
the reply. Run `cargo run -- tenant_rules.beam`, or pass
`Elixir.TenantRules.beam` for the Elixir version.

```text
375 cents
```

The rule priced three parcels using just the arguments Rust supplied. The host
read a module it approved from disk, while the rule needed no filesystem
permission. For signed tenant uploads, use the verifier and `load_signed_beam`.

Fuel bounds work on the calling thread. For a wall-clock timeout, build the
worker first with `cargo build`, then have its parent enforce the deadline.
For example, with GNU `timeout` and Cargo's default target directory, this
gives the entire worker two seconds, including startup and module loading:

```sh
timeout --signal=KILL 2s target/debug/rule-host tenant_rules.beam
```

## Keep tenant workers in VmIsolate

Give each tenant an isolate ID and load only the modules the host has approved
for that tenant. The default I/O policy denies raw files, sockets, and
subprocesses. Loaded code counts toward the total byte cap. If your policy
also limits the number of modules, enforce that count in the host's loader.

```rust
use dreamvm::sandbox::{
    IsolateBootError, IsolateConfig, IsolateId, IsolateMemoryQuota, VmIsolate,
};

fn tenant(id: u64, approved_rule: &[u8]) -> Result<VmIsolate, IsolateBootError> {
    let config = IsolateConfig::new(IsolateId(id)).with_memory_quota(IsolateMemoryQuota {
        max_total_bytes: 16 * 1024 * 1024,
        max_binary_bytes: 256 * 1024,
        max_processes: 32,
        ..IsolateMemoryQuota::default()
    });
    let worker = VmIsolate::new(config)?;
    worker.load_beam(approved_rule)?;
    let usage = worker.memory_snapshot();
    println!(
        "{} processes, {} bytes ({} for code)",
        usage.processes, usage.total_bytes(), usage.code_bytes
    );
    Ok(worker)
}
```

Keep the returned worker for the next order. Its memory total includes
binaries (buffers of bytes) and ETS (Erlang's in-memory tables), so you can
see what the tenant uses outside its worker heaps.

Suppose a trusted billing service knows the tenant's rate. Give the worker
that rate through an `IsolateBridge`. The host holds the endpoints, copies
the rate as a BEAM term (a value), and passes it into the rule. The tenant
can price a parcel without getting the billing service's database connection.

```rust
use dreamvm::sandbox::{IsolateFuelBudget, IsolateOutcome, VmIsolate};

fn quote(
    billing: &VmIsolate,
    worker: &VmIsolate,
    rate_cents: i64,
    module: &str,
) -> Result<IsolateOutcome<i64>, Box<dyn std::error::Error>> {
    let (send, receive) = billing.connect_bridge(worker.isolate_id(), 128);
    send.send(&rate_cents)?;
    let rate = worker.bridge_recv::<i64>(&receive)?.ok_or("missing rate")?;
    Ok(worker.eval_call(module, "fee", (3_i64, rate), IsolateFuelBudget::new(4_000))?)
}
```

The bridge caps each encoded message at 128 bytes and charges receipt against
the worker's quotas. A successful receive returns an `Option`, Rust's type for
a value that may be absent, because an open queue can be empty. A PID (a BEAM
process address) crosses as the atom `undefined` (a symbolic name), so the
recipient can't contact the original process with it.

On `IsolateOutcome::FuelExhausted`, Rust can serve another
tenant before calling `worker.resume_with_fuel::<i64>(4_000)` or discard the
pending call with `worker.cancel_call()`.

From a clone of the DREAM repository, run the [multi-tenant isolates example](../../examples/10-multi-tenant-isolates/README.md)
with an Erlang compiler on your build machine.

```sh
cd examples/10-multi-tenant-isolates
cargo run
```

While the scorer is paused, the reviewer refuses a binary allocation under
its own smaller cap. When the scorer resumes, the reviewer receives its score
through the bridge and adds ten. The built executable embeds the rules.

## Share host resources at VM startup

Use the VM's typed extension store for a configuration or
connection pool that several Rust services need. Register the inputs first.
A closure (an inline Rust function) passed to `with_extension_init` can read
them and build the dependent value once at boot, before applications start.

```rust
use dreamvm::prelude::{ShutdownOutcome, Vm, VmConfig};
use dreamvm::sandbox::{IsolateConfig, IsolateId, VmIsolate};

struct RateSetting(&'static str);
struct BillingConfig { cents_per_parcel: i64 }

fn share_config() -> Result<(), Box<dyn std::error::Error>> {
    let vm_config = VmConfig::new()
        .with_extension(RateSetting("125"))
        .with_extension_init(|ctx| -> Result<BillingConfig, &'static str> {
            let setting = ctx.extension::<RateSetting>().ok_or("missing rate")?;
            let cents_per_parcel = setting.0.parse().map_err(|_| "invalid rate")?;
            Ok(BillingConfig { cents_per_parcel })
        });
    let vm = Vm::start_blocking(vm_config)?;
    let config = vm.node().extension::<BillingConfig>().ok_or("missing billing config")?;
    let worker = VmIsolate::new(IsolateConfig::new(IsolateId(1)).with_extension_arc(config))?;
    let billing = worker.extension::<BillingConfig>().ok_or("missing tenant config")?;
    assert_eq!(billing.cents_per_parcel, 125);
    drop(billing);
    let _ = worker.stop();
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

A host service can call `ctx.extension::<BillingConfig>()` on its service
context. Each isolate has its own store, so the host explicitly shares the
handle with `with_extension_arc`. The guest receives the rate through the bridge.
At shutdown the VM releases its references in reverse registration order
(last in, first out), here `BillingConfig` before `RateSetting`. A handle retained
by another service or isolate keeps the shared value alive.

## Next steps

- [Sandbox and isolate reference](../reference/rust-sdk/sandbox.md) for capability policies, signed modules, and quota errors.
- [Embedding reference](../reference/rust-sdk/embedding.md) for extension lookup and shutdown behavior.
- [Trust and isolation](../concepts/trust-and-isolation.md) for choosing OS controls around a worker.
