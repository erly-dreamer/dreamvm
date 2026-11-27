# Your first DREAM service

In this guide you will build, run, and test a stateful Rust rate-limiter service
on DREAM. Each rate limiter runs as a lightweight actor with its own process ID
(`Pid`) and sequential message queue (`mailbox`), updating its credit balance
directly without mutexes while borrowing your application's Tokio runtime.

The multi-file version of this project lives in
[`examples/01-rust-rate-limiter/`](../../examples/01-rust-rate-limiter/).

## What you will build

An API gateway tracks prepaid request credits per workspace where quota checks
return an immediate allow/deny reply and billing webhooks grant burst credits
asynchronously:

- `CheckQuota`: a synchronous **call** (`handle_call`) that deducts credits and
  replies with `QuotaDecision::Allowed { remaining }` or
  `QuotaDecision::Exhausted { available }`.
- `GrantBurstCredits`: an asynchronous **cast** (`handle_cast`) that adds burst
  credits and returns as soon as the message is queued.

In BEAM and DREAM terminology, a **call** waits for a typed reply within an
explicit `Duration` timeout, while a **cast** queues a fire-and-forget update.

## Prerequisites

- Rust `1.100.0` (pinned in `rust-toolchain.toml`) and the `dreamvm` CLI on
  `PATH`. See [Install DREAM](install.md).

## Option 1: Run the repository example directly

If you want to run the finished example inside your DREAM checkout right away:

```console
cd examples/01-rust-rate-limiter
dreamvm run
dreamvm test
```

## Option 2: Build the project from scratch

To build the service in a new directory beside your `dreamvm/` checkout, create
the project folder:

```console
mkdir -p rust-rate-limiter/src
cd rust-rate-limiter
```

### 1. Write `Cargo.toml` and `dreamvm.toml`

Create `Cargo.toml`, selecting the pure-Rust `actors` profile on `dreamvm`:

```toml
[package]
name = "rust-rate-limiter"
version = "0.1.0"
edition = "2024"

[dependencies]
dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Create `dreamvm.toml` beside `Cargo.toml` so `dreamvm run`, `dreamvm test`, and
`dreamvm build` work with zero flags:

```toml
[project]
name = "rust-rate-limiter"
runtime = "none"

[rust]
manifest = "Cargo.toml"
```

Keep Cargo feature selection (`features = ["actors"]`) in `Cargo.toml`; see the
[features overview](../features.md) for all four compilation profiles. (When
starting future projects, `dreamvm new --native <dir>` scaffolds this layout
for you.)

### 2. Write `src/main.rs`

Paste the complete program below into `src/main.rs`:

```rust
use dreamvm::prelude::*;
use std::time::Duration;

// 1. Typed protocol: messages derive Encode + Decode, and Request + #[reply(...)]
// pairs CheckQuota with QuotaDecision at compile time.
#[derive(Clone, Debug, Decode, Encode, Request)]
#[reply(QuotaDecision)]
pub struct CheckQuota {
    pub cost: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
pub enum QuotaDecision {
    Allowed { remaining: u64 },
    Exhausted { available: u64 },
}

#[derive(Clone, Debug, Decode, Encode)]
pub struct GrantBurstCredits {
    pub credits: u64,
}

// 2. Actor state and TypedGenServer callbacks: messages run one turn at a time
// per actor, so handlers mutate &mut self directly without a Mutex.
pub struct RateLimiter {
    available_credits: u64,
}

impl RateLimiter {
    pub fn new(initial_credits: u64) -> Self {
        Self {
            available_credits: initial_credits,
        }
    }
}

impl TypedGenServer for RateLimiter {
    type Calls = calls![CheckQuota];
    type Cast = GrantBurstCredits;
    type Info = NoMessage;

    fn handle_cast(
        &mut self,
        msg: GrantBurstCredits,
        _ctx: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        self.available_credits = self.available_credits.saturating_add(msg.credits);
        TypedAction::Continue
    }
}

impl HandleCall<CheckQuota> for RateLimiter {
    fn handle_call(
        &mut self,
        req: CheckQuota,
        _ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<QuotaDecision, Self> {
        if self.available_credits >= req.cost {
            self.available_credits -= req.cost;
            TypedCallReply::Reply(QuotaDecision::Allowed {
                remaining: self.available_credits,
            })
        } else {
            TypedCallReply::Reply(QuotaDecision::Exhausted {
                available: self.available_credits,
            })
        }
    }
}

// 3. Lend the host Tokio runtime to Vm::start, exercise call + cast, and drain.
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = VmConfig::new().tokio_handle(tokio::runtime::Handle::current());
    let vm = Vm::start(config).await?;
    let node = vm.node();

    let limiter = node
        .spawn_service(ServiceSpec::typed(|| RateLimiter::new(5)))
        .await?;

    let first = limiter
        .call(CheckQuota { cost: 4 }, Duration::from_secs(2))
        .await?;
    println!("first check: {first:?}");
    assert_eq!(first, QuotaDecision::Allowed { remaining: 1 });

    let denied = limiter
        .call(CheckQuota { cost: 4 }, Duration::from_secs(2))
        .await?;
    println!("second check: {denied:?}");
    assert_eq!(denied, QuotaDecision::Exhausted { available: 1 });

    limiter.cast(GrantBurstCredits { credits: 5 }).await?;

    let after_refill = limiter
        .call(CheckQuota { cost: 4 }, Duration::from_secs(2))
        .await?;
    println!("after burst credits: {after_refill:?}");
    assert_eq!(after_refill, QuotaDecision::Allowed { remaining: 2 });

    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn exhausts_and_replenishes_credits() {
        let config = VmConfig::new().tokio_handle(tokio::runtime::Handle::current());
        let vm = Vm::start(config).await.expect("VM starts");
        let limiter = vm
            .node()
            .spawn_service(ServiceSpec::typed(|| RateLimiter::new(3)))
            .await
            .expect("service starts");

        assert_eq!(
            limiter
                .call(CheckQuota { cost: 3 }, Duration::from_secs(2))
                .await
                .unwrap(),
            QuotaDecision::Allowed { remaining: 0 }
        );
        assert_eq!(
            limiter
                .call(CheckQuota { cost: 1 }, Duration::from_secs(2))
                .await
                .unwrap(),
            QuotaDecision::Exhausted { available: 0 }
        );

        limiter
            .cast(GrantBurstCredits { credits: 4 })
            .await
            .unwrap();
        assert_eq!(
            limiter
                .call(CheckQuota { cost: 2 }, Duration::from_secs(2))
                .await
                .unwrap(),
            QuotaDecision::Allowed { remaining: 2 }
        );

        assert_eq!(vm.stop().await.unwrap(), ShutdownOutcome::Drained);
    }
}
```

### 3. Run and test your new project

From inside `rust-rate-limiter/`, run the binary and its unit test:

```console
dreamvm run
dreamvm test
```

Standard Cargo commands run the exact same binary and test suite:

```console
cargo run
cargo test
```

## How the pieces fit together

- **Compile-time request/reply pairing:** `#[reply(QuotaDecision)]` makes
  `limiter.call(CheckQuota { cost: 4 }, timeout)` return
  `Result<QuotaDecision, CallError>` directly without runtime downcasting. Named
  structs encode as BEAM maps by default (or positional tuples with
  `#[term(tuple)]`).
- **Multiple call types:** `calls![CheckQuota, OtherCall]` lists every request
  type the service answers over the OTP `$gen_call` envelope, each with its own
  `HandleCall<R>` impl. When a `$gen_call` payload cannot decode into any listed
  request type, DREAM's typed service dispatcher stops the service with
  `{bad_call, Request}` (the typed-service counterpart to an unmatched
  `handle_call/3` exiting an Erlang `gen_server` with `function_clause`), while
  unmatched casts or info messages are ignored by default.
- **Explicit call timeouts:** Every `call` takes a `Duration` because a target
  actor may be busy, crashed, or located on a remote node.
- **Repeatable factories and clean drain:** `Vm` owns runtime threads and
  graceful shutdown (`ShutdownOutcome::Drained`), while `vm.node()` is a
  cloneable handle. `ServiceSpec::typed` takes a closure (`|| RateLimiter::new(5)`)
  so a supervisor can invoke it again to start a fresh replacement after a
  crash. (For synchronous `fn main()`, use `Vm::start_blocking(VmConfig::new())?`,
  `spawn_service_blocking`, `call_blocking`, `cast_blocking`, and
  `stop_blocking`.)

## What to read next

- [Supervision](supervision.md) and
  [`02-rust-supervised-workers`](../../examples/02-rust-supervised-workers/):
  automatic crash recovery behind a registered name.
- [Process homes](process-homes.md) and
  [`03-rust-process-homes`](../../examples/03-rust-process-homes/): mixing
  `Async` I/O, bounded `Thread` pools, and sequential `Fiber` workflows.
- [Messages and terms](messages-and-terms.md): maps vs. tuples, `Bytes`, enums,
  and `OwnedTerm`.
- [Durable virtual actors](durable-grains.md) and
  [`04-rust-durable-grains`](../../examples/04-rust-durable-grains/): waking
  keyed entities on demand backed by a write-ahead log.
- [Configuration reference (`dreamvm.toml`)](../reference/configuration.md) and
  [Application assembly](assembly.md): packaging projects into `build/<name>`.
