# Why DREAM (and when not): the two-runtime problem

Audience: a technical decision-maker -- a dev lead or CTO who will be
accountable for the choice. This is not marketing; it includes the
cases where DREAM is the wrong answer. Numbers cited here are measured
(method + raw data: `docs/rust-interop/15-performance.md`).

## The problem you already have

Every serious backend is secretly two systems:

- a **coordination layer** -- connections, sessions, routing,
  supervision, cluster membership, graceful failure -- where
  Erlang-class runtimes are the proven best answer (WhatsApp, Discord,
  the telecom switches BEAM was built for);
- a **computation layer** -- parsing, crypto, media, compression,
  storage engines, numeric work -- where systems languages win by an
  order of magnitude or more.

The industry's standard answer is to run both and glue them: Elixir +
a Rust sidecar over gRPC, or BEAM + C NIFs, or Go services fronting a
C++ core. The glue is where the pain concentrates: a second deploy
surface, a second observability stack, serialization at every seam,
NIFs that can segfault the node, sidecars that turn one logical
failure into a distributed-systems incident, and an org chart split
along the RPC boundary.

**DREAM is one VM where both layers are first-class citizens of the
same process model.** It is a ground-up Rust implementation of a
BEAM-compatible VM: your existing `.beam` files -- Erlang, Elixir,
Gleam -- run with behavioral parity against OTP (differentially tested
against the reference, byte-faithful on the wire), AND native Rust
runs as *real processes* -- supervised, linked, monitored,
introspectable pids in the same tree, speaking the same protocols. An
Elixir `GenServer.call` cannot tell its target is Rust. That is a
design law, not an aspiration.

## The two numbers that make the architecture decidable

Measured, order-of-magnitude framing (because that is the granularity
that should drive structure):

1. **Crossing the language boundary costs less than one order of
   magnitude -- effectively nothing.** A call from Elixir to a Rust
   server on DREAM costs about 0.6-0.7x the same call to an Elixir
   server. Decision rule: *choose the language of a process body on
   ergonomics and team fluency, never on hop cost.*
2. **The process fabric itself costs 2.5-3.3 orders of magnitude over
   a local function call -- on every runtime.** C BEAM's own
   gen_server call is ~294x a function call; even raw Rust tokio
   channels are ~231x. Message-passing concurrency costs the orders of
   magnitude; DREAM did not add them and cannot remove them. Decision
   rule: *use processes where you would use processes on any BEAM --
   the calculus is unchanged.*

And the crossover between the worlds: a Rust body is ~31x leaner than
the same work in Erlang on C BEAM, so a Rust server on DREAM beats an
Erlang server on C BEAM once handler work exceeds roughly *tens of
microseconds per call* -- and loses below that, where the hop
machinery dominates. (DREAM's fabric is currently within one order of
C BEAM's and closing; the crossover moves toward zero as the perf
program lands.)

## What each side is genuinely best at

Keep the coordination layer BEAM-shaped because Erlang-class code has
properties Rust cannot offer by construction:

- **In-place hot code reload** -- live modules updated against live
  state, per module, cluster-wide. Rust code rolls (restart /
  state-handoff); Erlang code *changes while running*.
- **Uniform preemptability as a safety property** -- Erlang has no
  loops, only calls, so every code path yields automatically; a
  misbehaving handler *cannot* starve its neighbors. In Rust that
  fairness is structural + cooperative (and DREAM makes it auditable),
  but it is a discipline, not a guarantee.
- **Live-ops interactivity** -- a shell into a production node that
  can evaluate brand-new code against live state. Compiled languages
  cannot conjure new behavior into a running system.
- **Crash totality** -- NIF-free Erlang cannot corrupt shared state or
  kill the VM, full stop.

Put the computation layer in Rust because it wins what BEAM cannot:

- **~31x per unit of work**, and no GC pause inside the handler --
  deterministic memory in the hot path is a p99.9 property.
- **Memory density** -- native structs instead of boxed terms; for
  connection-heavy fleets this can matter more than CPU (measure it).
- **The crate ecosystem and compile-time protocols** -- the compiler
  checks what dialyzer only advises.

DREAM's contribution is that the seam between them stops being glue:
same supervision tree, same pid fabric, sub-order-of-magnitude
boundary, one observability surface (observer and recon work on Rust
pids; crash reports arrive in the format your tooling already parses;
causal tracing crosses the boundary automatically), and native code
that is *strictly safer than C NIFs* -- a Rust panic is an isolated
process crash with a supervisor restart, not a dead node.

## What this looks like for your workload

- **Messaging / presence / IoT fleets** (millions of connections, tiny
  per-message work): keep the connection fabric in Elixir -- it is
  below the crossover, and hot reload + automatic fairness matter most
  exactly here. Put codecs, crypto, and compression in Rust (the
  classic NIF shapes, now safe), and *measure* the RAM win of native
  session state -- density, not speed, is the sleeper benefit for this
  shape.
- **Streaming / media / switch-like systems**: the control plane rides
  the process fabric; the data plane belongs *below* it -- Rust tasks
  whose per-packet path never crosses a process hop (that hop costs
  2+ orders even in pure Rust). This control/data split is the
  architecture these systems always wanted (it is how telecom switches
  were built); DREAM's new offer is both halves in one node, one
  supervision tree, one deploy -- instead of an Erlang node, a Rust
  service, and a gRPC seam between them.
- **Phoenix product teams**: nothing changes -- `mix deps.get`,
  `mix release`, your supervision tree. Native-backed hex packages are
  *declared*, not vendored; the same package runs its `.so` on stock
  BEAM and its compiled-in Rust kernels on DREAM with zero Elixir
  changes. When your team writes its first Rust process, it is a child
  spec.
- **Compute-heavy services** (ETL, inference pre/post, image/video,
  document processing): Rust bodies above the crossover beat C BEAM
  outright while keeping OTP's operational model -- supervision,
  clustering, rolling deploys with state handoff.
- **Rust-first teams building distributed systems**: DREAM links into
  your binary as a crate (the SQLite relationship): supervision,
  clustering, hot-reloadable orchestration from `cargo add`, no
  Erlang required on day one -- and Elixir available later as the
  "hot layer" if live-ops interactivity earns its place.

## When DREAM is the wrong answer

- **You only have one of the two layers.** A CRUD web app is happier
  on plain Phoenix/OTP; a compute service with no
  connection/coordination story is happier on plain Rust. DREAM earns
  its keep where the two layers meet.
- **Maturity risk is disqualifying for you.** DREAM is pre-1.0. OTP
  has 25+ years of production hardening and a foundation behind it;
  DREAM has a differential test suite against OTP and a young
  codebase. The BEAM-compat posture caps the blast radius (your
  `.beam` files remain portable -- you can walk back to stock OTP),
  but a conservative org should treat DREAM as an engine swap you
  pilot, not a default.
- **Your fabric must be the fastest thing on earth today.** DREAM's
  process fabric is currently behind C BEAM's (same order, single-digit
  multiple, actively closing). If your workload is pure thin-message
  fabric AND you have no computation layer, stock OTP is faster right
  now.
- **Hard real-time.** Neither BEAM nor DREAM is a hard-RT system, and
  native-code fairness is cooperative -- a team that will not carry
  that discipline (the linter helps; it does not absolve) should not
  put latency-critical work in scheduler-resident native code.
- **Your computation layer lives elsewhere** -- GPU kernels, the
  Python ML ecosystem. DREAM's boundary is Rust<->BEAM; it does not
  solve Python.
- **Edges**: a pinned OTP version per release (deliberate, no silent
  drift), no GUI (wx) support, and the honest known-limitations list
  (`docs/known-limitations.md`).

## Adoption without a leap of faith

1. **Run what you have.** DREAM is a drop-in for your existing release
   -- same `.beam`, same wire protocol, joins your existing C-BEAM
   cluster as a peer. Pilot one node type; diff behavior and numbers.
2. **Adopt one native crate.** A codec or crypto hotspot -- the same
   hex package your app already uses, now compiled-in instead of a
   `.so`. Rollback = redeploy on stock BEAM.
3. **Write your first Rust process** when a workload crosses the
   crossover -- it is a child spec in the tree you already operate.
4. Reversibility is structural: the BEAM half of your system never
   stops being portable. The only DREAM-specific asset you accumulate
   is the native crates you chose to write -- which are ordinary Rust,
   reusable outside DREAM if you leave.

## The one-paragraph verdict

If your system is one layer, use the runtime built for that layer. If
it is two layers -- and most systems that matter are -- you are today
paying a glue tax measured in deploy surfaces, incident complexity,
serialization, and org friction. DREAM's proposition is that the two
layers become one operational system: BEAM's coordination virtues and
Rust's computational virtues, in one process model, with a measured,
sub-order-of-magnitude seam and each side kept for exactly what it is
best at. Where that describes your system, DREAM is not a compromise
between two worlds -- it is the first runtime where you stop choosing.
