# dreamvm-node-substrate

Status: documented / sequenced post-v0.5 (scope doc precedes the crate per
  ADR 0005; this is the north-star seam, not v0.5 critical-path work)
Milestone: post-v0.5 (the Rust-native application-controller convergence; ADR
  0011 north star)
Layer: projected 7+ (it adapts DREAM's scheduler/process-table, both layer 7,
  to erly's host-tier trait; finalized against the `layer_map` when it lands)

## What this crate is (and why it is documented now, not built now)

The DREAM-side implementation of erly's `NodeSubstrate` trait: DREAM's
scheduler + process-table presented to erly's OTP-service host crates
(`erly-supervisor-host`, `erly-genserver`, `erly-code-host`, `erly-io-host`,
`erly-net-kernel-host`, `erly-global-host`, `erly-pg-host`, `erly-app-control`)
as the process substrate they run their logic against.

This is the **keystone seam** of the post-v0.5 north star (ADR 0011,
`docs/design/02-roadmap.md`, `docs/stewardship/erly-boundary.md`): the pure-Rust
single-binary DREAM = **erly's OTP-service hosts (on `NodeSubstrate`) + DREAM's
VM substrate.** When this seam exists and the erly hosts target it, the
Rust-native OTP services (supervisor / gen_server / `application_controller`
logic) live in erly and DREAM's bespoke `dreamvm-application` converges away
(it is temporary-pending-convergence, not a permanent fork).

It is documented now -- ahead of the crate -- because the *design* is settled
and the seam must be threaded into erly's anticipated host scope docs from day
one (the anti-relapse obligation: erly's hosts are written generic over
`NodeSubstrate` from the start, never bound to a concrete erly node, so there is
no fleet to retrofit). DREAM's half is the trait *impl*; capturing the what/why
here lets the eventual implementer build against a known shape. Per ADR 0005,
the scope doc precedes the dependents; this doc is that precedence.

## The problem the seam solves

erly's OTP-service host crates are (today) specified against a **concrete
`&mut Node`** -- erly's `erly-node-blocking`, whose `NodeCore` is
`Rc<RefCell<…>>` / `!Send`. That binds the host logic to one runtime and breaks
erly's own bring-your-own-runtime promise at the host tier: DREAM, which brings
its own scheduler and process model, cannot consume hosts bound to a concrete
erly node.

The decision (canonical brief §3, an erly ADR amending erly's host-tier ADR) is
that **erly's host logic becomes generic over a `NodeSubstrate` trait, not bound
to concrete `erly-node`.** Both `erly-node-{blocking,tokio}` and DREAM's
scheduler implement the trait; the host logic targets the trait.

## Shape (the design, for the implementer)

- **Sans-io applied to the *process* substrate.** The trait exposes only
  **non-blocking operations** (state mutations); **all *waiting* is
  driver-supplied.** The consumer polls and feeds mailbox events in -- exactly
  how erly's host scope docs already spec `handle_mailbox_event` /
  `drive_retries` + `node.poll(timeout)`. erly-node-blocking's driver blocks on
  recv; erly-node-tokio's awaits; **DREAM's yields to its cooperative scheduler
  (the K1 trap/resume convention) and feeds events when they land.** The trait
  itself never blocks or awaits, so one sync trait serves all three runtimes.

- **Operation surface (sketch; the implementer reads the real `erly-node` API to
  finalize):** `self` / pid alloc; `spawn_local` / `spawn_local_named`; `send` /
  `send_reg`; `monitor` / `demonitor`; `link` / `unlink`; `exit`; `register` /
  `unregister` / `whereis`; `start_timer` / `cancel_timer`; `reply_gen_call`;
  and the `MailboxEvent` delivery model (driver-supplied, not a blocking `recv`
  baked into the trait).

- **DREAM's impl additions.** DREAM maps "charge reductions / yield" onto its
  scheduler in its `NodeSubstrate` impl (the K1 reduction-accounting + trap
  hooks); erly-node's impl is a no-op there. The mailbox-event delivery folds
  into the scheduler's per-slot drain (the same place A7's socket delivery and
  ERLY-4's pg outbound already drain), and waiting maps to parking the process
  (the A4 idle-park / unpark contract).

- **Performance: effectively nil.** The trait covers coarse-grained
  per-message / per-lifecycle operations, NOT the VM hot path (instruction
  dispatch / reduction loop, which stays DREAM-owned and untouched). Built as
  generics it monomorphizes to zero dispatch overhead; called single-threaded on
  the owning thread (matches both erly-node's `!Send` model and DREAM's
  single-scheduler model), so no forced locking.

## Scope (when built)

- Implement erly's `NodeSubstrate` trait for DREAM's scheduler/process-table:
  the operation surface above, mapping each op onto the existing process-table /
  registry / timer / signal primitives DREAM already owns.
- Map waiting onto the scheduler: a host that "waits for a mailbox event" parks
  the hosting process (A4 contract) and is unparked when the scheduler drains
  the event into it (A7 / ERLY-4 drain shape).
- Map reduction charging + yield onto the host operations so an erly host driven
  on DREAM participates in DREAM's fairness model.
- Provide the wiring for an erly host (starting with the supervisor / gen_server
  hosts) to run unmodified on DREAM's substrate -- the de-risk spike (brief §3):
  one unmodified host loop driven from both erly-node-blocking and DREAM's
  scheduler proves the abstraction.

## Out of scope

### Out of domain

- **The trait definition itself.** `NodeSubstrate` is defined in erly (its
  host-tier crate); DREAM implements it. Identity types stay canonical in
  `erly-symbols` (ADR 0004).
- **The host logic.** supervisor / gen_server / `application_controller`
  semantics live in erly's host crates; this crate only supplies the substrate
  they run against.

### Sequenced-later (the pure-Rust variants)

These are documented-but-deliberately-deferred, with enough what/why to pick up
later -- not omissions:

- **Rust-native OTP services on this seam.** Once erly's hosts target
  `NodeSubstrate` and DREAM impls it, the Rust supervisor / gen_server /
  `application_controller` run on DREAM via erly's hosts. This is what lets
  `dreamvm-application` converge away. Sequenced after the v0.5 headline (which
  boots on the OTP path, ADR 0011) -- the headline does not need the seam.
- **Pure-Rust single-binary DREAM.** The Cargo-feature build that excludes the
  OTP-interp boot path (ADR 0011) and runs only the Rust-native controller on
  this seam. The single-binary distribution shape; sequenced post-convergence.
- **M:N vs 1:1 selectable process models.** The `rust-first-class` vision (pure-
  Rust + hybrid apps; native Rust processes getting the full BEAM treatment
  alongside interpreted BEAM processes). This seam is the substrate that makes a
  Rust OTP service a first-class scheduled DREAM process.

## Why post-v0.5

The v0.5 headline boots on the **OTP path** (the real
`application_controller.erl` via the `.boot` executor, ADR 0011), which needs no
`NodeSubstrate` seam -- it runs interpreted BEAM. The seam is the convergence
mechanism for the *Rust* path, which is the selectable benchmark alternative
today and the pure-Rust binary tomorrow. Building it is a coordinated
erly + DREAM effort (erly lands the trait + makes its hosts generic; DREAM lands
this impl). It is the right design and is recorded so the erly-side host work is
written generic from the start -- but it is not on the v0.5 critical path, and
the no-backcompat posture (pre-1.0) means it can land cleanly when sequenced
rather than retrofitted.

## Dependencies (projected)

- `dreamvm-sched`, `dreamvm-process` (layer 7) -- the scheduler/process-table
  this crate adapts.
- The erly host-tier crate that defines `NodeSubstrate` (erly workspace) --
  the trait being implemented (the erly-prep dependency; confirm the seam has
  landed in erly before building this impl).
- `erly-symbols` -- canonical identity (ADR 0004).

## Open questions

- The exact `NodeSubstrate` operation surface -- finalized by reading the real
  `erly-node` API at implementation time (brief §3 gives the sketch).
- Whether DREAM's `MailboxEvent` delivery can reuse the existing per-slot drain
  registries (A7 socket delivery / ERLY-4 pg outbound) wholesale or needs a
  dedicated host-event channel -- decide against the spike.
- Reduction-charging granularity for host operations vs the K1 per-BIF declared
  cost model -- align with `docs/design/03-concurrency-run-loop.md` when built.
