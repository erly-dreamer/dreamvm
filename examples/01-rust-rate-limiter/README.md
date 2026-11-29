# Example 01: Rust Rate Limiter

## The Everyday Problem

An API gateway limits how many requests each customer workspace may send. A
quota check has to answer right away (allow the request, or tell the client how
long to wait), while billing events arrive in the background and add extra
burst credits to a workspace.

The usual Tokio approach keeps every bucket in one `Mutex<HashMap<...>>` shared
by all request tasks. That works, but every check for every workspace takes the
same lock, and a busy workspace slows down quiet ones. This example gives each
workspace its own small process that owns its bucket, so checks for different
workspaces never wait on each other, and it runs inside the application's
existing Tokio runtime.

## New Concepts in Plain English

- **Typed service (`TypedGenServer`, `ServiceSpec::typed`):** A long-lived
  piece of state with its own process id (`Pid`) and mailbox. Messages are
  handled one at a time, so the service changes its fields directly with no
  lock. Elixir and Erlang developers know this as a `GenServer`; Rust
  developers can think of it as a task that owns its state and is reached
  through typed messages instead of a channel.
- **Call vs. cast:** A call (`handle_call`) is a request that waits for a
  reply, with an explicit timeout: `CheckQuota` returns a `QuotaDecision`. A
  cast (`handle_cast`) is fire-and-forget: `GrantBurstCredits` updates the
  bucket and the sender moves on. Messages from one sender arrive in the order
  they were sent, so a cast followed by a call is seen in that order.
- **Lending your Tokio runtime (`VmConfig::tokio_handle`, `Vm`, `Node`):**
  DREAM can run on a Tokio runtime the application already owns. `Vm` owns
  DREAM's schedulers and its graceful shutdown; `vm.node()` returns a
  cloneable `Node` handle for spawning and calling processes. Stopping the `Vm`
  drains DREAM and leaves the borrowed runtime running.

## Step-by-Step Walkthrough

`dreamvm run` executes `src/main.rs`, which prints one line per step:

1. **Step 1 - Start DREAM on the host Tokio runtime:** `Vm::start` borrows
   `tokio::runtime::Handle::current()`, and one `RateLimiter` service is
   spawned for each of two workspaces, `acme` and `globex`. Each bucket holds 5
   tokens and refills one token every 10 seconds.
2. **Step 2 - Check quota with calls:** Three bursts of `CheckQuota { cost: 2 }`
   drain acme's bucket. The first two are allowed; the third is answered with
   `RetryAfterMs`. A check for globex is still allowed, because its bucket
   lives in a different process.
3. **Step 3 - Top up with a cast:** `GrantBurstCredits { credits: 4 }` is cast
   to acme, and the next check is allowed right away.
4. **Step 4 - Drain DREAM:** `vm.stop().await` returns
   `ShutdownOutcome::Drained`, and the program confirms the host Tokio runtime
   still runs tasks.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `src/rate_limiter.rs` | **DREAM (Rust)** | `CheckQuota`, `QuotaDecision`, `GrantBurstCredits`, and the `RateLimiter` typed service |
| `src/main.rs` | **Entrypoint & Tests** | Lends Tokio to `Vm::start`, spawns one limiter per workspace, runs Steps 1-4, and checks the results in a test |
| `dreamvm.toml` | **Config** | Marks the directory as a pure-Rust DREAM project (`runtime = "none"`) built from `Cargo.toml` |
| `Cargo.toml` | **Build Manifest** | Depends on `dreamvm` with the `actors` feature, plus `tokio` |

The project uses the `dreamvm` `actors` profile, which links processes,
mailboxes, typed services, and supervision without the BEAM bytecode engine,
so it needs only Cargo and `rustc`.

## Run and Test

```bash
cd examples/01-rust-rate-limiter
dreamvm run
dreamvm test
```

Expected output from `dreamvm run` (the retry delay depends on timing):

```text
Step 1: started one rate limiter process each for acme and globex
Step 2: acme burst 1: Allowed { remaining: 3 }
Step 2: acme burst 2: Allowed { remaining: 1 }
Step 2: acme burst 3: RetryAfterMs(9999)
Step 2: globex is unaffected: Allowed { remaining: 4 }
Step 3: after a burst grant, acme gets Allowed { remaining: 3 }
Step 4: DREAM stopped (Drained); host runtime still running: true
```

Standard Cargo commands work the same way:

```bash
cargo run
cargo test
```
