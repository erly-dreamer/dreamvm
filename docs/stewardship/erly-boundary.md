# The erly / DREAM boundary

Where functionality lives -- in erly or in DREAM -- and the policy for
deciding. This is a load-bearing axis: DREAM is built *on* erly, and a
wrong placement either forks an erly primitive (the pitfall ADR 0004
guards) or buries a reusable BEAM-world primitive inside the VM where no
other consumer can reach it.

## The two shapes

- **erly = composable, runtime-agnostic BEAM-world primitives.** Format
  parsers, identity types, protocol state machines, OTP-equivalent
  libraries, node/cluster participation. erly's consumers are plural
  and hypothetical: an analysis tool, a bespoke Rust server that joins a
  cluster, *a* VM. erly is bring-your-own-runtime by design -- it ships
  sans-io codecs and state machines and lets the consumer supply the
  scheduler, the I/O loop, the process model. erly's own
  concurrency-direction work names DREAM's exact profile as a target
  consumer: a custom BEAM-equivalent runtime in Rust that brings its own
  scheduler and process model and consumes erly's sans-io codecs and
  state machines without inheriting a runtime.

- **DREAM = one opinionated assembly of erly primitives.** A faithful
  OTP-compatible BEAM VM whose distinguishing bet is **first-class Rust
  processes that get the full BEAM treatment** (scheduling, reductions,
  links/monitors, GC, introspection). DREAM is not a toolbox; it is a
  decision about how the toolbox is wired into a running node.

## The test for where X lives

> "Would a Rust developer building something that *isn't* DREAM want X
> as a primitive?"

- Yes -> **erly.** It is a reusable BEAM-world primitive.
- "Is X a decision about how DREAM-the-VM is built?" -> **DREAM.**

Apply the test to the thing's *essence*, not to who happens to need it
first. DREAM is frequently the triggering consumer for an erly
primitive (it is the most demanding consumer in the ecosystem); being
the trigger does not make the primitive DREAM's to own.

## The sorting

- **Leaf primitives -> erly.** Format / term parsing, ETF,
  `.app` / `.boot` / `sys.config` / `vm.args`, **pure BIF computation**
  (lists / maps / binary / string / crypto), **`io_lib:format`**,
  **file / `prim_file`**. None of these need a runtime; all are wanted
  by non-DREAM consumers.

- **VM substrate -> DREAM.** The interpreter, the scheduler + reduction
  model, the process table, the mailbox, GC, term packing, the JIT, the
  daemon / node assembly, the trap/resume convention, distribution
  wired into DREAM's own process table, and the code-server's in-VM
  two-version / purge model. These are decisions about how *this* VM is
  built; another consumer would make them differently.

- **OTP-service runtimes -> erly long-term, DREAM-native for now.** The
  supervisor / gen_server / `application_controller` *logic*. These are
  reusable (a non-DREAM Rust server wants a supervisor), so their home
  is erly -- but only once erly's host-tier crates are generic over the
  process substrate rather than bound to a concrete erly node. Until
  that seam lands, DREAM ships its own (`dreamvm-application`), with the
  understanding (ADR 0011) that it is temporary-pending-convergence.

## The policy: erly-first for generic primitives

When functionality is generic BEAM/OTP semantics, **build or own it in
erly; DREAM keeps a thin dispatch / cost / trap wrapper.** The canonical
shape is `dreamvm-etf` wrapping `erly-etf`: a thin conversion layer, not
a fork. The slogan is **"wrap erly, don't fork."**

This applies in both directions:

- **New generic functionality** lands in erly first, then DREAM
  consumes it. File I/O is the live example: there is no local
  file-server / `prim_file` *host* in erly (only a codec + a blocking
  client), so the host gets built in erly (`erly-file-host`) and DREAM
  wraps it -- it does not grow a DREAM-native file subsystem as the
  default. (A DREAM-native fallback is allowed only if the erly-first
  route demonstrably cannot absorb the headline schedule; the default
  is erly-first.)

- **Existing DREAM code that is really a generic primitive** migrates to
  erly when a forcing function touches it. DREAM's
  `dreamvm-bif-erlang/src/io_format.rs` is an explicit *subset* of
  `io_lib:format/2`; `erly-io-lib` is the complete oracle-tested port,
  and it is on the boot path (every crash report and error message). The
  erly-first call is to consume `erly-io-lib` and delete the subset.
  Other candidates already noted: `phash2` (pure OTP-spec hash, erly has
  no hashing crate yet), pure binary bit-math helpers, the ASN.1 codec.
  No churn without a forcing function, but the *direction* is into erly.

## Why this is cheap to get right now

Pre-1.0, zero users, nothing on crates.io -> **no backcompat obligation
whatsoever.** Refactors are done cleanly, now, with no compat shims. A
boundary correction (move X from DREAM to erly, or land a seam erly's
hosts depend on) is a coordinated path-dep change across the two
workspaces, not a versioned migration. This is load-bearing for the
OTP-service-host convergence (the north star in ADR 0011 and the
roadmap): the seam gets done right rather than retrofitted later. The
moment DREAM goes 1.0 and erly has external consumers, the cost of a
boundary correction jumps; getting the sorting right pre-1.0 is the
discipline.

## Common shapes -> outcomes

- "Reimplement an erly codec/parser inside DREAM for convenience" ->
  decline; consume erly's, wrap thinly (ADR 0004 for identity types;
  this doc for everything else).
- "Grow a DREAM-native subsystem for a generic BEAM primitive (file I/O,
  io_lib, a hash)" -> default to erly-first; build it in erly, wrap in
  DREAM. DREAM-native only as a documented fallback with an engineering
  reason.
- "Bury a reusable primitive in a DREAM crate because DREAM is the only
  consumer today" -> the boundary test asks about the essence, not the
  current consumer count; if a non-DREAM consumer would want it, its
  home is erly.
- "Keep `dreamvm-application` as a permanent Rust controller" ->
  permitted now (the OTP-service-host seam is not built yet), but it is
  temporary-pending-convergence per ADR 0011, not a permanent fork; the
  disposition is recorded so it does not entrench.
