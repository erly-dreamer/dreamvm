# Metrics, logging, and top

When requests pile up, use `dreamvm top` to find the process with the
growing mailbox and inspect its state to see whether it's making progress.
You'll check a Rust token vault's counter from Erlang or Elixir while its
signing key stays redacted.

## Find the worker

If you have a distributed node, run this from a terminal on its host. Replace
the node name and use the owner-only cookie file that matches the node.
The cookie authenticates the connection over Erlang distribution.

```sh
dreamvm top --node ops_demo@127.0.0.1 --cookie-file "$HOME/.erlang.cookie" \
  --sort mailbox --limit 10
```

Read down the `MBOX` column to find the process with the most unread messages
and note its process identifier (pid). Run the command again during a burst.
If the same pid's queue keeps growing,
you've found a consumer that isn't keeping up. `EXEC_US` shows how much time
that process has accumulated on a scheduler, so the change between samples
helps you tell whether it's getting time to work.

Add `--native` to see just the Rust processes, or sort by `memory` to rank
processes by VM storage plus attributed Rust heap bytes. For a service built
around grains (workers addressed by a key, such as a session ID), add
`--grains` to the live query. Look at active grains and passivations alongside
the mailbox depths of the busiest grains.

Already in a shell on the affected DREAM node? Call `dreamvm:top().` in
Erlang or `DreamVM.top()` in IEx to get a map with process rows and
scheduler queues.

Bare `dreamvm top` starts its own short-lived VM. To try the tool without a
server, the [token-vault example](../../../examples/13-single-binary-and-ops/README.md)
can give you a snapshot. From the root of a DREAM checkout, run the example
and open its file.

```sh
cd examples/13-single-binary-and-ops
dreamvm run
dreamvm top --dump live_sample.dump.cbor --native
```

The example issues three tokens and saves the process rows while the vault is
still running. By the time you read the file, the example has exited, yet you
can still see the vault's VM and Rust memory side by side.

## Read the counter and redact the key

The vault exposes the parts of its state an operator needs. In Rust, the
`Inspect` derive describes how to render a struct as a BEAM map. The vault
marks its signing key for redaction where it declares the field.
If you operate the vault from Elixir, skip the Rust definition and
[inspect its state in IEx](#inspect-the-vault-in-iex).

```rust
use dreamvm::prelude::*;

#[derive(Inspect)]
struct TokenVault {
    #[inspect(redact)]
    signing_key: String,
    tokens_issued: u64,
    last_tenant: Option<String>,
}
```

For your own typed service, pass its constructor to
`ServiceSpec::builder(factory).inspectable().build()` to enable that view. The example uses
`ServiceSpec::typed` and supplies the same view through its
`TypedGenServer::inspect` method. Both let the caller use ordinary BEAM
inspection while the Rust service owns its key.

In a shell on a node running the vault, look it up by its registered name
and match the fields you're interested in. In Erlang, bind the count and
require the redaction marker in the same pattern.

```erlang
Pid = whereis(token_vault).
{ok, #{tokens_issued := Count, signing_key := '$redacted'}} =
    dreamvm_native:inspect_state(Pid).
```

### Inspect the vault in IEx

Use `DreamVM.Native.inspect_state` to read the counter and check the
redaction marker in one pattern.

```elixir
pid = Process.whereis(:token_vault)
{:ok, %{tokens_issued: count, signing_key: :"$redacted"}} =
  DreamVM.Native.inspect_state(pid)
```

The count tells you how many tokens the service issued, and the marker
confirms the key was redacted in this view. If you just need the map,
`sys:get_state(Pid)` in Erlang and `:sys.get_state(pid)` in IEx return it directly.
For a dashboard, the [tagged inspection result](../../reference/rust-sdk/observability.md)
also lets you distinguish a busy service from one that has exited. Redaction
applies to the state projection, so keep secrets out of application logs too.

## Match the signal to the question

**Can this node take traffic?** Enable the daemon's HTTP listener with
`--healthz-addr 127.0.0.1:9090` or set `health_bind` in the
`[observability]` table of `dreamvm.toml`. Query both endpoints from the
same host while the application boots.

```sh
curl -i http://127.0.0.1:9090/healthz
curl -i http://127.0.0.1:9090/readyz
```

A 200 from `/healthz` means the daemon's listener answers. Readiness can
still be 503 while applications start. Once boot completes, `/readyz`
returns 200. During teardown, `/readyz` returns 503 while `/healthz` keeps
returning 200 until the listener closes.

**Which requests are slow?** In an application using the BEAM `telemetry`
library, emit an event when a token request completes. With a duration
already measured in microseconds, record it under the same event name in
either language.

```erlang
telemetry:execute([vault, issue, stop], #{duration_us => ElapsedUs}, #{}).
```

```elixir
:telemetry.execute([:vault, :issue, :stop], %{duration_us: elapsed_us}, %{})
```

Attach your metrics handler to that event to build a latency distribution.
To compare request latency with pressure on the Linux host, use OTP's
operating-system monitor.

| What to read | Erlang | Elixir |
| --- | --- | --- |
| Start the monitor | `application:ensure_all_started(os_mon)` | `Application.ensure_all_started(:os_mon)` |
| Host memory | `memsup:get_system_memory_data()` | `:memsup.get_system_memory_data()` |
| One-minute load, in Unix `top` units | `cpu_sup:avg1() / 256` | `:cpu_sup.avg1() / 256` |

**Are Rust handles accumulating?** Call `dreamvm_native:resource_info()` in
Erlang or `DreamVM.Native.resource_info()` in Elixir. Each registered
resource type has a `live` count and a `leaked_destructors` count across the
host process. Compare the same type before the burst and after its requests
finish. A handle stays live as long as someone still holds it.

**What happened during the slow request?** DREAM sends its logs to stderr
by default. If you suspect a native function is holding up a scheduler,
the fairness log target lets you see which calls overrun their time slice.

```sh
DREAMVM_LOG='info,dreamvm::fairness=warn' \
  dreamvm daemon --manifest dreamvm.toml
```

Fairness overruns emit warnings directly to host tracing. Look for the
function name and CPU time at the timestamp of the slow request. Here
`dreamvm::fairness=warn` selects those warnings and `info` sets the host
level elsewhere. `DREAMVM_LOG` takes priority over `RUST_LOG`. To see debug
messages from the VM logger too, set both `DREAMVM_LOG_LEVEL=debug` and a
host filter that admits debug events, such as `DREAMVM_LOG=debug`.

Try the same burst twice. If the vault's counter advances but latency keeps
climbing, take its pid and the slow input into [Profiling and tuning](02-profiling-and-tuning.md).
