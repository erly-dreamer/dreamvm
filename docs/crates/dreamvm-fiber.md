# dreamvm-fiber

Layer: 7 (see `crates/xtask/src/check_layers.rs`)

`dreamvm-fiber` runs blocking-style Rust process bodies on VM-owned coroutine
stacks. A fiber has a normal BEAM pid and mailbox, but waiting parks the
coroutine rather than an operating-system thread.

Most developers use this crate through `dreamvm-native`:

```rust,ignore
use dreamvm_native::prelude::*;
use dreamvm_native::process::SpawnError;

#[derive(Decode)]
enum Command {
    Stop,
}

fn start_worker(node: &Node) -> Result<ProcessHandle, SpawnError> {
    let spec = ProcessSpec::fiber(|fiber| loop {
        match fiber.recv::<Command>() {
            Delivery::Info(Command::Stop) => return Ok(()),
            _ => {}
        }
    })
    .registered(atom("worker"));

    node.spawn_process_blocking(spec)
}
```

The fiber tier is experimental.

## Purpose

This crate owns the stackful coroutine, the straight-line `Fiber` handle, and
the one-step request channel between a suspended body and its host driver. It
does not schedule anything itself. `dreamvm-host-runtime` constructs fibers
through `ProcessSpec::fiber`, pins each one to a scheduler shard of the core
actor kernel, and answers every park request.

It is not a general-purpose green-thread library and does not provide detached
fibers.

## Public surface

- `Fiber` is the body's handle: `recv`, `try_recv`, `recv_timeout`, `sleep`,
  `send`, `cast`, `reply`, `call`, `link`, `unlink`, `monitor`, `demonitor`,
  `exit`, `trap_exit`, `register`, one-shot timers, same-pid `apply`,
  `apply_caught`, and `apply_typed_caught` (`BeamCohortEncode` cohorts with
  pre-encode arity checking and `FiberApplyError::ResultDecode(DecodeFailure)`),
  and isolated `eval` / `eval_args`. Each verb encodes its arguments into a
  detached slab, records a `FiberDesire`, and yields.
- `Delivery<T>` classifies one mailbox message as a typed call (with its
  `ReplyTo`), cast, info message, trapped exit, monitor `Down`, or foreign
  term. Exit and down reasons keep the exact `OwnedTerm`.
- `FiberDest` addresses a raw local pid, a canonical `erly_symbols::Pid`, or a
  registered name.
- `FiberExit` is the body's failure reason; `FiberSendError`,
  `FiberCallError`, `FiberApplyError` and `RecvTimeout` report verb failures.
  `FiberTimeout` distinguishes a finite wait from `infinity`.

Identity types come from `erly-symbols`; this crate defines no pid, atom, or
reference type of its own.

## Driver contract

The host driver installs a `FiberHostContext` (pid, resource owner, atom,
node-identity and resource tables, local node identity, BEAM availability, and
an optional `FiberTimerProvider`) before the first step. Each
`PinnedCoroutine::step` resumes the body with one `FiberResume` and returns a
`FiberStepOutcome`: either the next `FiberDesire` or a `FiberTerminal`.

Teardown resumes the parked coroutine outside an installed channel so Rust
destructors run. A verb called during that unwind cannot park: verbs that
return a `Result` report their closed-process refusal, and the rest continue
the unwind. If a body catches the unwind in a loop, at most
`MAX_TEARDOWN_VERBS` verbs run before the coroutine stack is leaked rather
than spinning inside drop.

## Safety invariants

`coroutine` is the crate's single audited module that allows `unsafe`. It
implements `Send` for `PinnedCoroutine` even though a corosensei coroutine is
thread-affine, under ADR 0033:

- An unstarted coroutine has no live user frames and records its owning thread
  on the first step.
- A started fiber is pinned to its shard; the core actor kernel refuses to
  migrate it. Every step checks thread identity in release builds.
- Normal teardown drops the fiber on its owning thread, so stack destructors
  unwind there and the stack returns to the thread-local pool. A drop of a
  started coroutine on any other thread leaks the stack instead of running
  thread-affine destructors.

The tier deliberately permits ordinary `!Send` locals inside a body, which is
why a suspended fiber stays fixed to its shard.

## Dependencies

`corosensei`, the core word, heap and BIF crates for detached slabs and
tables, `dreamvm-nif` for the codec and typed imports, `dreamvm-resources` for
the owner capability, and `erly-symbols`. No async runtime.

## Verification

- `tests/allocation_lifetime.rs` covers stack recycling, `!Send` locals across
  yields, panic containment, and wrong-thread drop safety.
- `dreamvm-native` supervision and boundary tests exercise fibers through the
  public `ProcessSpec::fiber` path.
