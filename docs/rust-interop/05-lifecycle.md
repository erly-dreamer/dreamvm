# 05 -- Lifecycle: spawn, exit, panics, supervision

## Spawn

`ProcessSpec::{sync, async_fn, thread}` + the in-scheduler registration
(`01-tiers.md`) all mint real pids in one name registry. Builders:
`stack_size` (fiber), `link_to_parent`, `trap_exit`. Registration of
spawnable types happens via link-time inventory -- no init order, no
manual wiring, name collisions fail at boot, loudly.

**The closure's return value IS the exit reason.**

```rust
ProcessSpec::sync("signer", |fib| -> Result<(), ExitReason> {
    let hsm = Hsm::connect().map_err(|_| ExitReason::shutdown("hsm_unavailable"))?;
    ..
    Ok(())        // exit reason: normal
})
```

`Ok(_)` exits `normal`; `Err(reason)` exits with that reason (and the
supervisor's restart policy reads it: `:transient` +
`{:shutdown, :hsm_unavailable}` behaves exactly as an Elixir child
would); suspend-verb errors convert `Into<ExitReason>` so `?` is the
let-it-crash default. A panic exits `{rust_panic, Msg}` (below). The
exit-reason variant is the supervisor contract, same as BEAM.

## The panic contract (let-it-crash, honestly)

The guarantees: a native failure kills exactly one process; its state
dies with it; the reason reaches supervisors/loggers; cleanup cannot
escalate to VM death. Status against the shipped tree:

- A `#[bif]` body panic surfaces as `error:rust_panic` to the caller.
- A native-process body panic is caught at its drive boundary and
  becomes an abnormal `{rust_panic, Msg}` exit through the BEAM-
  faithful exit path -- link propagation, monitor DOWN, VM survives.
  `Msg` is a bounded binary (256B cap -- a correctness bound, since
  every linked process receives it).
- A fiber panic propagates cleanly across the stack switch to the same
  contract (spike-verified), and a killed fiber's stack unwinds running
  destructors (also spike-verified).
- Poisoned resources serve `closed`, never torn state; destructor
  panics are caught, logged, and leaked rather than aborted; crash-path
  backtraces are captured; isolated panics keep the daemon quiet.

**The v0.8 close: exit-to-peers (P2).** The one shipped gap: a panic in
a host's tokio drive-task is caught and logged loudly but not yet
translated into a BEAM exit signal -- linked peers see closed channels
instead of `{'EXIT', .., rust_panic}`. This is v0.8-blocking (the
supervision story is not honest without it) and small, with the design
verified against the tree: the supervising watcher already owns the
JoinHandle and the host pid is in scope at every spawn site; on panic
it sends the existing host-op drain a widened terminate op carrying
`Abnormal(rust_panic_reason)`, which runs the same full exit sequence
the in-scheduler path uses (links + monitors fire with the right
reason, within one slot). The queued-signal path is explicitly NOT used
-- hosts do not drain signals. One two-phase spawn site (pg) reorders to
mint its pid first.

**What still kills the VM** (irreducible for full-trust native code,
same classes every BEAM deployment accepts for C NIFs -- strictly safer,
same category): unsafe/FFI memory corruption; allocation-failure abort;
fiber guard-page overflow (v1 -- see the mitigation ladder in
`01-tiers.md`); deliberate `process::exit` or a panic inside a user
`Drop` during unwind (double panic). The last one is more reachable on
the fiber kill path than authors expect: **destructors must not panic**
is documented at the tier, not buried in a footnote.

Build prerequisite: `panic = "unwind"`. The assembly generator refuses
a manifest that sets `panic = "abort"`; embedded hosts carry the same
requirement in their contract.

## Supervision from the Elixir tree

A native process is an ordinary child:

```elixir
children = [
  SkutterWeb.Endpoint,
  {DreamNative, type: :skutter_planner, restart: :permanent},
  {Skutter.Fleet.Twin, []}
]
Supervisor.init(children, strategy: :rest_for_one)
```

Restart strategies, shutdown escalation, intensity limits -- all the
supervisor's, unchanged; the native process participates through the
same exit-signal fabric as every other pid. Rust-side, service
processes get the full behaviour treatment from the erly cores (Home 1
in `01-tiers.md`): `init` failure semantics, `terminate` on shutdown
with the BrutalKill/Timeout/Infinity ladder, `handle_sys` so `:sys`
tooling works.

**Rust as supervisor:** v0.8 ships Rust processes as *children* of BEAM
supervisors and, through the erly supervisor-host core, supervision
*of* Rust service trees where the whole subtree is Rust. A Rust process
supervising arbitrary BEAM children is not a v0.8 surface (the erly
core makes it reachable later without new seam capability; trigger: a
real consumer).

## Restart-time state (the code_change question)

Native crate upgrades roll via supervised restart + rolling deploy
(`06-imports.md` and `07-assembly.md` carry the reload story). On
restart there is no live in-memory state to migrate -- so there is no
native `code_change`, and that is BEAM-faithful: OTP runs `code_change`
only on in-place hot upgrade, never on crash-restart. The migration
story is **init-from-durable-state**: the process reconstructs from
persistent_term / ETS / its supervisor's handoff in `init`, exactly as
a restarted gen_server does. (This is why native persistent_term read
access is in the v0.8 scope -- `10-increments.md`.) A `#[migrate]`-style
typed state migration belongs to a future in-place-swap tier (dev
reload / WASM), where old state actually survives a code change.

## The two-home rule, restated

Service-shaped Rust runs erly-hosted (default); latency-coupled
VM-internal shapes run in-scheduler (specialist). One behaviour layer
(erly's), one substrate, no second gen_server implementation. See
`01-tiers.md` for the ratification and its reasoning.
