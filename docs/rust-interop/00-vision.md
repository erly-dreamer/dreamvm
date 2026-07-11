# 00 -- Vision: what v0.8 is, who it serves, and the story it tells

## The premise

Every serious backend is secretly two systems: a COORDINATION layer
(connections, sessions, supervision, distribution -- where Erlang-class
runtimes are the proven answer) and a COMPUTATION layer (parsing,
crypto, media, storage engines -- where systems languages win by
orders of magnitude). The industry glues them -- sidecars, gRPC seams,
C NIFs -- and the glue is where the outages, the serialization tax,
and the org friction concentrate. (The decision-maker-facing statement
of this argument, with the honest when-NOT cases, is
`docs/why-dream.md`.)

Every runtime that hosts native code makes the same trade: the host gets
speed, the native code loses the host's virtues. C NIFs on BEAM lose
isolation (a segfault kills the node), fairness (a long NIF stalls a
scheduler), and observability (the crash dump goes dark at the boundary).
Rust embedded via async runtimes loses the *feel* -- everything is
colored, `Send`-bounded, and framework-shaped.

DREAM is positioned to refuse the trade. The VM is Rust; the "native
boundary" is not a foreign-function cliff but an internal seam. v0.8
makes native Rust a **first-class BEAM citizen**: every native process
is a real pid -- linkable, monitorable, supervisable, introspectable --
and every promise BEAM makes about a process (isolation, let-it-crash,
fair scheduling, honest introspection) holds for the Rust ones too.

The magic being claimed is precise. It is not actors; Rust has a dozen
actor frameworks. It is that on BEAM, **blocking-looking code is free**:
a `receive` parks a process, not a thread; sequential code scales to a
million processes. v0.8 gives Rust that property -- supervised processes
whose code reads top-to-bottom with no `async`/`await`, no `Send`
infection, no manual executor -- while staying wire-invisible to the
BEAM side.

## The design law

**BEAM protocols on the wire, Rust types on the Rust side, abstraction
at compile time.**

- An Elixir `GenServer.call` to a Rust process is a plain
  `{'$gen_call', From, Msg}` -- the caller cannot tell the target is
  Rust, and no Elixir file needs Rust-aware code beyond a child spec.
- A Rust process sees that call as a typed `Delivery::Call { msg, from }`
  over its own protocol enum -- decoded once, matched exhaustively,
  replied to through a typed handle.
- Nothing translates at runtime: derives compile protocol types to
  canonical term shapes (maps for structs, tagged tuples for enums), so
  the same message literally is idiomatic on both sides.

Two corollaries carry most of the safety story:

1. **No ambient authority.** All privileged VM effects flow through
   `Env`; a function that does not receive one cannot touch the VM.
   This is what keeps a future capability-narrowed or sandboxed tier
   buildable without an API break.
2. **Cost is legible in the signature.** `&[u8]` borrows, `Vec<u8>`
   copies; `Term`-view borrows, `OwnedTerm` detaches; `#[import]`
   spawns a helper, `#[import(inline)]` runs on your reductions. An
   author can read the cost of a boundary crossing off its types.

## Who it serves (the two-way test)

**The BEAM team adding Rust.** A Phoenix team with no Rust workspace
keeps `mix deps.get` / `mix release`; a native-backed hex package is
declared, not vendored; the Rust process sits in their supervision tree
under the restart strategy they already know; observer and `recon` show
it honestly. Their Elixir stays Rust-unaware. When it crashes, it
crashes like a process, not like a node.

**The Rust team adopting BEAM.** A Rust developer gets supervision,
clustering, hot-reloadable orchestration, and mailbox concurrency
without surrendering their language: plain structs and enums as
protocols (serde-feel derives), `?` error flow, `!Send` locals on the
stack of a process that reads top-to-bottom. And in embedded mode the
relationship inverts: DREAM links INTO a Rust binary the way SQLite
links into an app -- a plain `main()` can host a supervision tree and
join a BEAM cluster (`14-embedding.md`). The persona is attested twice
over in the design archaeology, in nearly identical words: "DREAM as a
crate they include, not a runtime they deploy to."

Both audiences get the same honest deal on trust: compiled-in Rust is
full-trust code, strictly safer than a C NIF (safe Rust + panic
isolation) but not a sandbox. The sandboxed tier has a named home
(below) and does not pretend to exist before it does.

## The story chapters

The keystone is one system told in chapters, not a feature list. The
first six are v0.8 buildout; the horizon chapters are named so the
design keeps their seams honest, and carried by the backlog until their
triggers fire.

**v0.8:**

1. **Processes** -- four process homes for native code (erly-hosted
   service, fiber, async task, OS thread) plus the in-scheduler
   specialist, every one a real pid; BIFs stay call-entry shapes, not
   processes. And, opt-in (a stretch increment), processes are MOBILE:
   hibernation + state handoff let a long-running Rust server move
   across nodes during a rolling deploy, the way OTP moves things --
   state, never stacks (`01-tiers.md`, `05-lifecycle.md`).
2. **Typed messaging** -- one protocol definition serving Elixir
   callers, Rust callers, and tests alike (`02`, `04`).
3. **Blocking-looking Rust** -- the fiber tier: suspend verbs, `!Send`
   locals, zero coloring; spike-verified, shipped at experimental
   stability (`01`, `03`).
4. **Typed imports** -- calling Elixir like a Rust function, boot- and
   reload-validated, crash-isolated by default (`06-imports.md`).
5. **The Phoenix-team story** -- declarative native assembly with an
   honest trust posture (`07-assembly.md`), and NIF-package
   interception: the same hex package runs its `.so` on C BEAM and its
   compiled-in Rust kernels on DREAM, with zero Elixir change.
6. **Honest introspection** -- native pids answer `process_info`,
   observer, and crash dumps without lying (`08-observability.md`).

**Horizon (named, not built in v0.8):**

- **The sandboxed tier** -- WASM guest processes (epoch preemption as
  the reduction analog, WIT-typed contracts) double as the untrusted-
  plugin story and the only credible in-place native reload. ADR-gated,
  v0.9-class; the workspace backlog carries the cross-reference.
- **Serverless / snapshot** -- boot-snapshot restore makes ms-class cold
  start plausible, and BEAM apps are idiomatically snapshot-tolerant
  (supervision + reconnect-on-crash IS the external-state fixup story).
  Backlog CONTINGENT; sequenced after the AOT boot-set work.
- **AOT sidecar archives** -- `dreamvm build` emitting a native archive
  next to the release pairs naturally with the v0.8 assembly story.
  v0.9 deployment work.
- **Deterministic simulation** -- the tiers are designed sim-aware (no
  wall-clock or ambient randomness reached outside `Env`/substrate
  seams), so a future FoundationDB-class sim harness is not foreclosed.
- **Session-typed conversations** -- if multi-step native<->native
  protocols emerge, the typestate-protocol shape is the known answer
  (see `open-questions.md`); single call/reply via `Request` is the
  v0.8 idiom.

## Non-goals (explicit, so the story stays honest)

- **No C `erl_nif` ABI.** Permanent, per ADR 0025. "NIF support" means
  the Erlang-visible contract is satisfied by compiled-in Rust,
  differentially verified -- not that a `.so` loads.
- **No production dynamic loading of native code.** Compiled-in only;
  the dev-mode dlopen reload is an opt-in inner-loop tool, never a
  deployment mechanism. In-place swap belongs to the WASM tier when it
  lands.
- **No sandbox claims for the native tiers.** Full-trust, review-what-
  you-compile. No capability-profile manifest field until something
  enforces it.
- **Native processes are node-local; only STATE moves.** A native
  process's stack and code never migrate (the code is in the binary);
  cross-node behavior routes through messages -- and, for opted-in
  processes, through the hibernation/handoff contract
  (`05-lifecycle.md`), which moves a state term the OTP-takeover way.
  Stated now so it is a scope boundary, not a field discovery.
- **No transparent preemption of native code.** Preemption requires
  safepoints arbitrary Rust does not have; OTP's own answer (cooperative
  yield + dirty schedulers) is the model. The scheduler-guarantee ladder
  in `01-tiers.md` is the honest alternative.

## Why now

v0.7 closed the substrate: the outcome protocol, the trap seam, panic
isolation, resources, the JIT program, and full OTP parity. The erly
behaviour cores (gen_server, supervisor-host) exist and are conformance-
tested against DREAM's substrate transport -- the service tier is wiring,
not invention. The one genuinely new VM seam v0.8 needs (native
selective receive) is already reserved in the outcome protocol. The
remaining work is concentrated exactly where a keystone should be: the
public surface, its soundness, and its story.
