# 02: Roadmap

This is the planned sequence in which crates land, and what each
one is for. The roadmap is a living doc, not a contract; reality
moves it as we learn.

## Sequencing principles

- **Foundations before applications.** A crate at tier N does not
  ship before tier N-1 is solid for the consumers tier N has in
  mind. Skipping this is the failure mode where every layer is
  built on the previous one's TODOs.
- **Validate with a real consumer at each plateau.** A foundation
  is "solid" only when something real uses it. After each
  foundation phase, build a small application that exercises the
  surface; gaps that don't show up in unit tests show up here.
- **Focused crates earn their place.** A crate enters the
  roadmap when it has a clear, single responsibility, a
  notional consumer profile (the kind of tool builder who
  would reach for it), and a clean boundary against its
  neighbours. A specific external consumer is not required;
  tool builders rarely push us to build crates and the
  toolbox grows by adding focused, well-shaped pieces. What
  we decline is the *shapeless* new crate: unclear
  responsibility, overlaps an existing crate, no articulable
  consumer profile. See
  `docs/stewardship/scope-and-completeness.md`.
- **Adapter crates exist to keep foundations focused.** Per
  ADRs 0002 / 0003, foundations stay sans-io and salsa-free.
  Adapter crates (`-sync`, `-salsa`, `-blocking`) are
  separate crates rather than features on their bases
  precisely so each piece stays focused on one
  responsibility. They land when their shape is clear,
  not strictly when an external consumer asks.
- **Static parsing is not the whole toolbox.** Static parsers
  read what BEAM tools wrote; live-node adapters trigger
  BEAM functionality and surface the result. Both are
  toolbox primitives. The live family (phase 9.5) wraps
  RPC calls with typed shapes, safety guardrails, and
  BEAM-aware semantics so tool builders writing redbug-style
  ad-hoc tracers, automated profiling harnesses, observability
  dashboards, and cluster control planes have the building
  blocks they need. Live crates compose `rizer-rpc` and
  `rizer-erldist-blocking` for the wire layer.
- **Follow the OTP reference, not memory.** Format and protocol
  crates cite the OTP docs (`erts/doc/guides/erl_ext_dist.md`,
  `erl_dist_protocol.md`) and `erts/preloaded/src/` /
  `lib/kernel/src/dist_util.erl` as canonical. We do not guess
  bit layouts or message shapes.

## What "ready" means per crate

Reiterating from ADR 0005, since this doc is the place that
decides when a phase is over: a crate is ready when its scope
doc declares it so, the API has no obvious footguns,
the declared tests pass (real fixtures, round-trip properties,
fuzz where applicable, differential against OTP where
applicable), and the performance budget is met. This is mindset,
not tooling. The next phase starts when the previous phase's
crates are actually used by something real and stand up.

## Foundation buildout (cross-phase)

A directed "fully build out the foundations" wave that brings
forward work which was implicitly phase 5+ and widens four
existing foundation crates beyond their original narrow scope.
The buildout does not fit a single phase number: it crosses
layers 3 through 7 and touches the protocol stack
(phase 3 / 4), the cluster tier (phase 5), and the source-
rewriter tier (phase 6). It is tracked here as a cross-phase
effort rather than renumbered into a new phase, since the
existing phase scaffolding still describes where each crate
sits in the dependency graph.

Nine new crates land as part of the buildout:
`rizer-anchor`, `rizer-dist-pool`, `rizer-cluster-strategy`,
`rizer-cluster-fanout`, `rizer-erldist-tls-blocking`,
`rizer-node`, `rizer-erl-rewrite`, `rizer-cover-live`, plus the
peer-side Erlang library `rizer_companion` that backs
`rizer-anchor` and gives `rizer-cluster` the ETS-key helpers it
needs to lift the `ets::first_keys` deferral. Four existing crates --
`rizer-erldist`, `rizer-erldist-blocking`, `rizer-rpc`,
`rizer-cluster` -- widen their declared scope. Each was
`ready (v0.1)` under its previous narrower domain; the
already-shipped surface remains in tree, but the at-a-glance
table flips Status to `anticipated (widened scope)` until the
new work catches up to the wider declared domain. Per
project discipline this is not framed as a version bump: pre-
1.0, scope is declared by the live scope doc and shipped
against; the previously declared narrow domain stops being a
release contract the moment the wider scope doc lands.

The buildout proceeds in five waves, sequenced by dependency
order rather than priority:

- **Wave 1.** Fill out `rizer-erldist`, `rizer-erldist-blocking`,
  and `rizer-rpc` against their widened scope. `rizer-erldist`
  gains the atom-cache machinery (DFLAG_DIST_HDR_ATOM_CACHE),
  the SPAWN family (DFLAG_SPAWN), per-phase typed handshake
  errors, and concurrent in-flight RPC verification.
  `rizer-erldist-blocking` gains the acceptor flow (the
  `DistListener` half of the adapter), the
  `DistConnectionEvent` lifecycle stream, proactive
  backpressure, a `ClockSource` trait, `health_check`, and
  `DistConnectionStats`. `rizer-rpc` gains `erpc_call` (over
  SPAWN_REQUEST), `server_call`, the direct
  `gen_server_call` shape, and cancellation. Nothing
  downstream moves before Wave 1 is solid; the rest of the
  buildout sits on these.
- **Wave 2.** `rizer-anchor` (and its peer-side dep
  `rizer_companion`), `rizer-dist-pool`, and
  `rizer-cluster-strategy` land together. The companion
  library also unblocks `rizer-cluster`'s `ets::first_keys`
  helper (previously deferred for lack of a peer-side
  primitive) and the `Session` delegation to the net-kernel
  / global codecs that the widened cluster scope declares.
- **Wave 3.** `rizer-cluster-fanout` composes the pool +
  strategy + cluster pieces into multi-node fan-out with per-
  target failure isolation. `rizer-erldist-tls-blocking`
  ships rustls-backed TLS dist as the sibling of the
  plaintext blocking adapter. `rizer-erl-rewrite` lands as
  the AST-rewriter framework (desugar, renumber, instrument,
  uninstrument passes) over `rizer-erl-ast` forms.
- **Wave 4.** `rizer-node` brings Mode B (peer-only node
  participation) and Mode C (full listener + peer registry +
  mailbox + process registry), built on the pool, strategy,
  fanout, and the widened erldist-blocking acceptor flow.
- **Wave 5.** `rizer-cover-live` lands as the live-coverage
  capstone: a single-crate lifecycle surface that composes
  `rizer-cover` (sans-io codec, already shipped), `rizer-rpc`
  (native-path BIF calls), `rizer-erl-rewrite` (form-patch
  Instrument pass), `rizer-anchor` (cleanup-on-disconnect),
  `rizer-dist-pool` + `rizer-cluster-fanout` (fleet-wide
  surveys), and the widened `rizer-cluster` into one
  consumer-facing handle for live coverage instrumentation
  and survey. This is the "last mile" application that
  motivated the buildout; it depends on essentially everything
  the earlier waves land.

`rizer-cluster` is the phase-5 forcing function for the
foundation stack; the buildout is what makes the full
phase-5 surface real. The previous narrower v0.1 was
sufficient for the explorer plateau; the widened scope is
what tool builders writing pool-aware, multi-node, or
node-participating tooling expect to find in the toolbox.

## Phase 0 -- bootstrap (DONE)

Workspace skeleton, layer enforcement, ADRs, stewardship, design
overview, this roadmap.

## Phase 1 -- identity foundation

The single layer-1 crate. Everything depends on it; it changes
slowly and on purpose.

### `rizer-symbols`

Identity types reused across multiple crates:

- `Atom` -- hash-consed Erlang atom. UTF-8 backing; latin1 names
  decoded into UTF-8 at construction. Cheap to clone, hash, and
  compare.
- `ModuleRef` -- cross-language module reference. Carries enough
  to distinguish Erlang `foo`, Elixir `Elixir.Foo`, and Gleam
  `mod/sub`.
- `Pid`, `Port`, `Ref` -- BEAM identity terms. Carry node + creation
  + (id/serial/words) per the dist protocol versions we support.
  Constructable without a live connection (handles for received
  values, not capabilities).
- `NodeName` -- a validated `name@host` string.

No salsa, no I/O, no `serde`, no logging. `Send + Sync + 'static`
identity types only. ADR 0004 is the rationale.

**Risks.** Atom interner choice (global vs scoped) affects
ergonomics. Default to a global lock-free interner with a clear
escape hatch for tests; revisit if memory pressure surfaces.

## Phase 2 -- BEAM format readers

The format-reader trio plus a tiny auth-helper crate. After this
phase, anyone can open a `.beam` and walk its chunks, encode and
decode any term someone hands them, parse abstract Erlang from a
Dbgi blob, and read an Erlang cookie file.

### `rizer-etf`

Erlang external term format encode and decode. Reference:
`~/github/erlang/otp/erts/doc/guides/erl_ext_dist.md`.

- `Term` enum covers the full tag set we expect to see in BEAM
  chunks and on the distribution wire: integers (small + big),
  floats, atoms (UTF-8 + legacy latin1), tuples, lists, nil,
  binaries, bit-binaries, maps, strings, references, pids, ports,
  external funs.
- Round-trip property tests: `decode(encode(t)) == t` for every
  variant in scope.
- Differential test against OTP: emit with our encoder, decode
  with `binary_to_term/1` in a subprocess; emit with OTP
  `term_to_binary/1`, decode with us.
- Fuzz target with a corpus of real captures (Dbgi blobs from
  fixtures, dist captures from the protocol crate later).
- Borrowed-slice decode where the term shape allows; the hot path
  is decoding chunk payloads and dist messages.

**Out of scope:** distribution-cache atom refs (TAG_ATOM_CACHE_REF
86) get rejected with a clear error -- they require connection
state we do not own at this layer; the dist protocol crate
handles them.

**Note vs diarizer.** Diarizer's `diarizer-beam::term` decodes
only. `rizer-etf` adds the encoder. The decoder is a fine
starting point to copy.

### `rizer-beam-format`

BEAM IFF container plus chunk readers.

- Parser produces a `ParsedBeam` with chunks indexed by 4-byte id,
  payloads as borrowed slices.
- Chunk decoders for: `AtU8`, `Atom` (legacy), `ExpT`, `ImpT`,
  `LocT`, `Attr`, `CInf`, `Dbgi`, `Type`, `Spec`, `Docs`, `Line`,
  `LitT`. Compressed `LitT` from OTP <= 27 supported via `flate2`.
- Atom table pre-decoded at construction; everything else
  references atoms by index.
- Differential test: read each fixture with us and with
  `beam_lib:chunks/2`; verify match for atoms, exports, imports,
  attrs, line tables.

**Depends on:** `rizer-symbols` (atoms), `rizer-etf` (Dbgi / Attr /
Docs payloads are ETF blobs).

**Out of scope:** running the bytecode (we read, we do not
execute), `Code` / `LocS` chunks (interpreter-internal, we do not
need them for any planned consumer).

### `rizer-erl-ast`

Erlang abstract format AST plus parser from the form list inside
a Dbgi blob. Reference: `erl_parse(3)` in OTP, plus
`lib/stdlib/src/erl_parse.yrl`.

- Forms: `module`, `export`, `import`, `attribute`, `function`,
  `behaviour`, `compile`, `file`, `record`, `type`, `opaque`,
  `spec`, `callback`, plus the expression and clause shapes.
- Pretty-printer that round-trips parsed forms to byte-identical
  Erlang source where the abstract form preserves the original
  shape (formatting differences are expected; round-trip property
  is structural, not textual).
- Position info preserved (line + column where available).

**Depends on:** `rizer-symbols`, `rizer-etf`. Sits at layer 2
alongside `rizer-beam-format`; both consume Dbgi indirectly.

**Out of scope:** preprocessor handling (`-include`, `-define`,
`-ifdef`). Dbgi already contains the post-preprocessor form list.
Source-level preprocessing lives elsewhere if and when needed.

### `rizer-cookie`

Reads `~/.erlang.cookie`, validates permissions, exposes the
cookie atom. Used by both EPMD and erldist.

Tiny crate (a single file's worth). Justified because it has two
distinct consumers and centralising the path / permission rules
prevents drift.

### `rizer-boot-script` (v0.1 ready)

`.boot` files are ETF-encoded
`{script, {Name, Vsn}, Instructions}` where `Instructions` is
a typed list of `apply`, `primLoad`, `kernelProcess`,
`progress`, etc. They are the load-time program the BEAM
emulator executes. Foundation-tier format crate: parse + typed
instruction enum + round-trip property tests against committed
fixtures generated from `systools:make_script/1,2`. Pairs
naturally with the existing release-toolkit cluster
(`rizer-release`, `rizer-relup`, `rizer-appup` generate boot
scripts; this reads them). Likely consumers: release
validators, hot-swap orchestrators, custom bootloader
builders. **Depends on:** `rizer-etf`, `rizer-symbols`.

## Phase 3 -- wire protocol (sans-io)

The piece that unlocks everything cluster-side. Per ADR 0002,
all three crates here are pure state machines with no I/O.

The three crates in this phase are not symmetric. `rizer-epmd`
is small and well-bounded; it goes first as the lightest
validation of the protocol-crate cadence (which differs from the
format-crate cadence in that fixtures come from packet captures
rather than compiled artefacts, and the oracle pins
message-shape parsing rather than encode/decode round-trips).
`rizer-erldist` is the largest and riskiest crate in the
foundation stack; it goes second once the cadence has been
exercised. `rizer-rpc` sits on `rizer-erldist` and goes third.

A note on plateau-validation. Phase 2's crates each had an
in-phase consumer (`rizer-beam-format` exercised `rizer-etf`
before phase 2 closed; `rizer-erl-ast` re-exercised it via Dbgi).
Phase 3's `rizer-erldist` has no in-phase consumer; the
validation plateau spans phases 3+4+5, with the explorer in
phase 5 being the first non-trivial exerciser. v0.1 of
`rizer-erldist` is therefore a lighter commitment than v0.1 of
`rizer-etf` was: oracle + captured fixtures are the bar, with
the understanding that phase 5 may surface ergonomic gaps that
prompt a follow-on release.

### `rizer-epmd`

Erlang Port Mapper Daemon client. Reference:
`erts/doc/guides/erl_dist_protocol.md` (EPMD section) and
`lib/kernel/src/erl_epmd.erl`.

- State machine for the four messages we care about:
  `ALIVE2_REQ` / `ALIVE2_RESP`, `PORT_PLEASE2_REQ` /
  `PORT2_RESP`, `NAMES_REQ`, `KILL_REQ`.
- Captures from a real EPMD as fixtures.
- Differential: list nodes with `epmd -names` and verify our
  parser produces the same set.

Small crate, <1kLoC.

### `rizer-erldist`

Distribution protocol state machine. Reference:
`erts/doc/guides/erl_dist_protocol.md`,
`lib/kernel/src/dist_util.erl`. Largest crate in the foundation
stack.

- Handshake: capabilities flags, distribution version
  negotiation (target dist version 6, OTP 23+; reject lower),
  cookie auth (MD5 historically, SHA-256 in modern), name
  registration via EPMD callback.
- Framing: length-prefixed messages, distribution headers, type
  tags (`SEND`, `REG_SEND`, `LINK`, `EXIT`, `MONITOR`,
  `DEMONITOR`, etc.).
- ETF terms in payloads via `rizer-etf`. The atom-cache-ref tag
  (86) lives here, in dist context.
- Captures of real handshakes and message exchanges as fixtures.
- Replay test: run a captured byte stream through the state
  machine, assert on the sequence of emitted events / writes.
- Differential: connect a real Erlang node to our state machine
  (via the blocking adapter in phase 4) and verify a successful
  handshake.

**Out of scope (initial v0.1):** TLS dist (use the blocking
adapter with `rustls` if needed), node monitoring fanout above
the protocol layer (lives in `rizer-cluster`), reconnection
policy (lives in adapter / app).

**Risks.** This is the riskiest crate in the foundation. Erlang
distribution accumulated capability flags over decades. Plan to
target dist version 6 only; flags omitted from the first release
are documented as deferred (with engineering reason) per
`docs/stewardship/scope-and-completeness.md` and picked up in
subsequent releases as the engineering blockers clear, not when
internal consumers ask.

### `rizer-rpc`

Typed `rpc:call(Node, Mod, Fun, Args)` shape on top of
`rizer-erldist`. Sans-io. Layered above `rizer-erldist`.

- Encodes the call as a `gen_server` cast to `rex` per the OTP
  rpc protocol; matches the response.
- Surface: `Rpc::call(remote_module, remote_function, args) ->
  pending_id`, `Rpc::poll(pending_id) -> Status`.
- Timeouts owned by the adapter, not the state machine.

## Phase 4 -- protocol adapters (one runtime is enough)

Per ADR 0002, the state machines are useless without a runner.
Land one runtime adapter; add others only when forced.

A note on the adapter-crate cadence (codified by ADR 0016).
Adapter crates do not follow the format-crate "scope doc ->
skeleton -> body -> ADR 0008 oracle -> close" rhythm: there is
no wire format to pin against OTP at this layer (the state
machine already does that). The discipline is scope-doc ->
skeleton -> implementation -> integration test against a real
OTP node. The phase-2 reflex of "where is the oracle?" does
not apply here; the oracle lives one layer down, and the
adapter's job is only to drive bytes through it. ADR 0016 is
the durable rule; this paragraph is the process aid.

### `rizer-epmd-blocking`

Synchronous TCP I/O adapter for `rizer-epmd`. Thread-per-connection
or single-threaded poll, caller's choice via a small API.

### `rizer-erldist-blocking`

Synchronous TCP (and optionally TLS via `rustls`) adapter for
`rizer-erldist`. Owns the socket lifecycle, timer wheel for
keepalives, framing buffer, write coalescing.

We use the blocking adapter for both epmd and erldist together
in the validation app below, so the two are useful as a pair.

**Async adapters deferred** until a consumer (say, an LSP-like
server that wants many connections) demands them.

### `rizer-erldist-tls-blocking`

TLS-dist sibling of `rizer-erldist-blocking`, layered on
`rustls`. Same adapter shape as the plaintext blocking
adapter; differs only in the transport layer. Lands as part
of the foundation-buildout effort (cross-phase section at
the top of this doc); separate from the plaintext adapter so
consumers that do not need TLS do not pay the `rustls`
dependency.

**Depends on:** `rizer-erldist`, `rustls`.

**Consumer profile:** tool builders connecting to TLS-dist-
configured clusters; deployment tooling against environments
where plaintext dist is not permitted.

## Phase 5 -- first validation app

A real cluster-introspection tool that proves the foundation
holds up under non-trivial use. This is where we discover what's
ergonomic and what isn't.

### `rizer-cluster`

Toolkit for introspecting a running BEAM cluster via
`rizer-rpc`. Single crate with submodules so the surface
discovers itself; if growth justifies it later, modules split out
into their own crates.

- `process` -- `process_info/1`, mailbox shape, links, monitors.
- `app` -- application controller info, supervision tree.
- `ets` -- list ETS tables, dump structure (not contents
  necessarily), table info.
- `system` -- `erlang:statistics/1`, scheduler load, memory
  breakdown.
- `trace` -- subscribe to `erlang:trace/3` events; stream events
  back to the caller.

**Out of scope:** anything that requires loading code on the
remote node. Cluster work is read-only at this stage. Code-load
concerns live in HCR safety phases.

### `rizer-explorer`

CLI/TUI app that wires the cluster crate to a terminal interface.
Lists nodes via EPMD, connects, shows the supervision tree, top
processes by memory, ETS tables. Modeled on the OTP `observer`
GUI but as a CLI.

This is the validation app. It is not the cool app -- it is the
proving ground for the foundation. If `rizer-cluster` is awkward
to use here, fix `rizer-cluster`, not the explorer.

### Foundation-buildout additions (phase 5 surface)

The foundation-buildout effort (see the cross-phase section at
the top of this doc) lands several phase-5-tier crates that
extend the cluster surface beyond what `rizer-explorer`
exercises:

- **`rizer-anchor`** (layer 6). Peer-side cleanup-on-disconnect
  primitive: spawns and links a tiny supervised loop on a
  remote BEAM (backed by `rizer_companion`) so remote state
  is reclaimed when the local handle drops or the dist channel
  dies. Closes the kill-9 cleanup gap that phase-9.5 live
  crates would otherwise document as deferred.
- **`rizer_companion`** (Erlang library, no rizer layer).
  Peer-side library hosting anchor processes plus ETS-key
  helpers (the primitive that lets `rizer-cluster` lift its
  `ets::first_keys` deferral). Lands alongside
  `rizer-anchor`; deployed to the peer node out-of-band of
  the rizer crate graph.
- **`rizer-dist-pool`** (layer 6). Connection pool keyed by
  `NodeName`: reconnect policy, lifecycle event stream,
  sequential fan-out over pooled connections. The piece tool
  builders reach for when they need "one logical connection
  per node" without rewriting reconnect logic per consumer.
- **`rizer-cluster-strategy`** (layer 6). Discovery adapter
  trait with `Static`, `EpmdLocal`, and `Dns` reference
  implementations. Lets pool / fan-out consumers plug in
  arbitrary node-set discovery without coupling to a
  specific transport.
- **`rizer-cluster-fanout`** (layer 7). Multi-node fan-out
  composing `rizer-dist-pool` + `rizer-cluster-strategy` +
  `rizer-cluster`, with per-target failure isolation so one
  unreachable node does not poison the whole batch.
- **`rizer-node`** (layer 7). Node-participation surface:
  Mode B (peer-only) and Mode C (full listener + peer
  registry + mailbox + process registry). The first crate
  in the workspace that makes a rizer process *act* as a
  BEAM node rather than only talking to one.
- **`rizer-cover-live`** (layer 7). Live runtime control plane
  for BEAM coverage and the Wave-5 capstone of the buildout.
  Two paths sit under one `CoverSession` handle: a **native
  path** wrapping OTP 27+'s JIT-level coverage BIFs
  (`code:set_coverage_mode/1`, `code:get_coverage/2`,
  `code:reset_coverage/1`, `code:coverage_support/0`) via
  `rizer-rpc`; and a **form-patch path** that reads `Dbgi`
  forms via `rizer-beam-format` + `rizer-erl-ast`, runs them
  through `rizer-erl-rewrite`'s `Instrument` pass, recompiles
  via `compile:forms/2`, and hot-loads the instrumented
  module. The native path is required for zero-recompile
  surveys on OTP 27+; the form-patch path is required for
  branch coverage, selective per-line instrumentation, and
  Elixir line-level coverage. Cluster-wide surveys go
  through `rizer-cluster-fanout`; cleanup-on-disconnect is
  anchored via `rizer-anchor`. Single-crate lifecycle-
  oriented (same shape as `rizer-trace-live`,
  `rizer-msacc-live`, `rizer-anchor`); ADR 0017's sans-io /
  `-live` split does not apply since the codec already lives
  in `rizer-cover`. See `docs/crates/rizer-cover.md` for the
  sans-io codec and `docs/crates/rizer-cover-live.md` for
  the live control plane.

The widened `rizer-cluster` scope (lifted `ets::first_keys`,
`Session` delegation to net-kernel and global codecs) is part
of Wave 2 in the buildout sequence.

## Phase 6 -- HCR safety primitives

Build the building blocks for hot code reload safety analysis.
Each crate is small and well-bounded.

### `rizer-spec`

Erlang -spec / -type / -callback parser and pretty-printer,
operating on `rizer-erl-ast` forms. The output is a structured
spec value (function name, arity, parameter types, return type)
keyed on `rizer-symbols` identities.

### `rizer-beam-diff`

Binary-level diff of two compiled BEAM modules. Surfaces:
exports added / removed / arity-changed, attributes added /
removed / changed, callbacks added / removed / changed,
behaviour mismatches, OTP-version compile mismatches.

### `rizer-spec-diff`

Signature-level diff. Given specs from two versions, classifies
each public function as: unchanged, parameter-narrowed,
parameter-widened, return-narrowed, return-widened, removed,
added. Subtyping check uses a simple predicate now; later
benefits from `rizer-types` if and when that crate exists in
rizer.

### `rizer-appup`

Parser and validator for `.appup` files. Reference:
`lib/sasl/doc/references/appup.md`. Operations: `update`,
`load_module`, `add_module`, `delete_module`, `apply`,
`restart_application`.

### `rizer-relup`

Parser and validator for `.relup` files. Reference:
`lib/sasl/doc/references/relup.md`. Cross-application upgrade
orchestration shape.

### `rizer-release`

Release tarball introspection: read a `.tar.gz` produced by
rebar3 / mix release / systools, walk applications, BEAMs, and
release resource files. Builds on `rizer-beam-format` for
per-module info.

### `rizer-erl-rewrite`

AST-rewriter framework over `rizer-erl-ast` forms. Ships a
pass-pipeline shape with desugar, renumber, instrument, and
uninstrument passes as the v0.1 surface. The crate other
crates reach for when they need to *transform* abstract
Erlang rather than just read it: source-level instrumentation
tooling, syntax-tree refactoring, codegen layered on existing
modules. Lands as part of the foundation-buildout effort
(cross-phase section at the top of this doc).

**Depends on:** `rizer-erl-ast`, `rizer-symbols`.

**Consumer profile:** instrumentation tool builders,
refactoring engines, code-generation tooling that consumes
existing abstract-form modules, anyone who wants a typed
rewriter rather than a textual `sed` pipeline.

## Phase 7 -- HCR safety analyzer

The first non-trivial application built on rizer foundations
plus the HCR primitives.

### `rizer-code-server-model`

Static model of how the BEAM code server loads, purges, and
ages code. Pure logic, no I/O. Used by the analyzer to reason
about "if we load this new module while these processes hold
references to the old one, what happens?".

Reference: `lib/kernel/src/code_server.erl`,
`erts/doc/guides/code.md`.

### `rizer-hcr-safety`

Compatibility analyzer. Inputs: old `.beam`, new `.beam`,
optionally a `.appup` describing intended upgrade instructions,
optionally a snapshot of the running cluster (via
`rizer-cluster`).

Outputs: a verdict (safe / unsafe / risky-with-conditions) plus
diagnostics. Classes of issue:

- Spec narrowing breaks current callers.
- Dropped exports while callers exist.
- `gen_server` state shape changes without a `code_change/3`.
- Behaviour callback surface changes.
- Attribute changes that affect supervisor children.

This is the application that pulls on `rizer-spec`,
`rizer-beam-diff`, `rizer-spec-diff`, `rizer-code-server-model`,
optionally `rizer-cluster`. If the analysis ends up wanting
proper subtyping over set-theoretic types, that is the forcing
function for `rizer-types`.

## Phase 7.5 -- focused-toolbox follow-on

Crates that earned their place through immediate consumer demand
during phase 7, shipped as a focused-toolbox follow-on before
phase 8 scoping begins.

### `rizer-app-resource` (v0.1 ready)

`.app` and `.app.src` parser. `ApplicationResource` struct with
five field extractors (`application`, `description`, `vsn`,
`modules`, `applications`). Real-fixture oracle against the
pinned OTP toolchain. See `docs/crates/rizer-app-resource.md`.

### `rizer-crashdump` (v0.1 ready)

Parser for `erl_crash.dump` files. Full section index, typed
projections for header, atoms, processes, ports, ETS tables,
distribution, memory, schedulers (regular + dirty), allocators,
timers, proc-stacks, funs, and the term-decoded sections
(proc-heaps, proc-messages, proc-dictionaries, persistent-terms,
literals, binary). The term-decoded fields stay lazy by default
on `from_bytes`; consumers materialise on demand via
`parse_proc_heap` / `iter_proc_heaps` / friends, or all at once
with `load_all_terms`. Differential oracle
(`gen-crashdump-oracle`) against `crashdump_viewer` running the
pinned OTP plus per-section counts for the term sections.
Optional `serde` feature per ADR 0014. See
`docs/crates/rizer-crashdump.md`.

### `rizer-crashdump-resolver` (v0.1 ready)

Cross-process heap resolver. Builds a global
`addr -> HeapEntry` map across every process heap and the
literal area, then resolves `TermValue::HeapPointer(addr)`
recursively into concrete `ResolvedTerm`. Typed markers for
cycles, dangling addresses, and depth cuts. View-crate per
ADR 0010 (structural computation over already-validated heap
data); inherits the crashdump oracle. Layer 4 (consumes
`rizer-crashdump`'s `ProcessHeap` / `LiteralArea` /
`BinaryData`). Scope doc and implementation at
`docs/crates/rizer-crashdump-resolver.md`.

### `rizer-crashdump-diff` (v0.1 ready)

Compare two `CrashDump` values and emit a `CrashDumpDiff`:
header deltas, per-bucket memory deltas, process-count delta,
per-process heap-word deltas, loaded-module deltas (added /
removed / version-changed / hot-code-load), spawned-as MFA
distribution deltas, and ETS-table deltas (added / removed /
grew / shrunk). Mirrors `rizer-beam-diff`'s shape and pairs
with `rizer-crashdump-resolver` as the second member of the
Phase 7.5 view-crate cluster. View-crate per ADR 0010
(structural computation over already-validated upstream data);
inherits the crashdump oracle. Layer 4. Scope doc and
implementation at `docs/crates/rizer-crashdump-diff.md`.

## Phase 8 -- source analysis foundations

Source-level and project-level primitives: tree-sitter wrappers,
project layout discovery, documentation extraction, behaviour
analysis. The tool-builder test applies as everywhere else.

### `rizer-source` (v0.1 ready)

Tree-sitter wrappers + rowan green / red trees per language
(Erlang, Elixir, Gleam). Source is the substrate for spans,
suppression comments, and LSP responsiveness; it is not the
substrate for analysis (BEAM bytes are).

Modeled on `diarizer-syntax`. Ships `Language` enum with detection
helpers, `ParsedSource`, `ParseError`, `ParseOptions`, `ByteRange`,
`LineColumn`, `LineMap`, and the `parse` / `parse_with_options`
entry points. Lossless round-trip (`SyntaxNode::text() == source`)
guaranteed via gap-token fill for whitespace between tree-sitter
nodes. Nine committed fixtures (3 per language); real-fixture smoke,
round-trip, determinism, line-map, and language-detection tests.
See `docs/crates/rizer-source.md`.

### `rizer-project` (v0.1 ready)

Mix / rebar3 / Gleam project layout discovery via filesystem +
heuristic scan of build config files (`mix.exs`, `rebar.config`,
`gleam.toml`). No subprocess invocation. Unified `detect` entry
point (gleam.toml -> mix.exs -> rebar.config precedence) plus
per-tool detectors. Five committed fixture trees; per-fixture
and negative tests; per-error-variant and edge-case unit tests.
Probe-tool adapter deferred to `rizer-project-probe`. See
`docs/crates/rizer-project.md`.

### `rizer-app-resource`

Shipped in phase 7.5. See that section above.

### `rizer-gleam-cache` (v0.1 ready)

Parser for Gleam per-module type cache files (`.cache`, Cap'n Proto
packed framing). Surfaces `ModuleInterface` with types, values,
accessors, and cross-module references. Vendored schema from Gleam
1.15.0; five committed fixtures; determinism property tests.
See `docs/crates/rizer-gleam-cache.md`.

### `rizer-core-erlang` (v0.1 ready)

Core Erlang AST. Reference: `lib/compiler/src/core_parse.hrl`,
`cerl.erl`. Distinct from the abstract format; closer to lambda
calculus, easier to analyze. Some analyzers want this
representation; others are happy with abstract format. Both
representations coexist.

v0.1 ships ETF-only ingestion (`from_term`) and a best-effort
text renderer (`render`) for human inspection. The text parser
(`from_source_bytes`) is deferred: porting `core_parse.yrl` /
`core_scan.erl` is a multi-day effort that warrants its own
focused commit; ETF-only already covers the primary use case
(`compile:forms(_, [to_core, binary])`). Eight curated oracle
inputs with per-fixture structural assertions. See
`docs/crates/rizer-core-erlang.md`.

### `rizer-behaviours` (v0.1 ready)

OTP behaviour analysis. Given a module's abstract forms (from
`rizer-erl-ast`), identifies which behaviours it declares;
extracts the callback surface from a behaviour module's own
`-callback` and `-optional_callbacks` attributes; validates an
implementation against the surface (all required callbacks
present with correct arities; optional-callback presence
classified). Generic over any behaviour, not just the OTP
standard set -- the canonical surface comes from the behaviour
module's forms, no hardcoded OTP-version table. Reference: the
`-callback` attributes in each behaviour module in OTP stdlib;
see `docs/crates/rizer-behaviours.md` for full scope.

**Depends on:** `rizer-erl-ast`, `rizer-spec`.

**Consumer profile:** linters, documentation generators that
want to show callback coverage, HCR safety tools that need to
know whether a code_change callback is present.

### `rizer-edoc` (v0.1 ready)

Legacy EDoc tag scanner for Erlang. Walks `%%` comment
blocks, recognises `@<tag>` markers (also bare `TODO:`
shorthand per OTP), and produces a typed `DocSections`
value with each tag's name + raw body + source line. Closed
`TagName` enum covers the 22 known tags + `Unknown(String)`
catch-all; aliases (`return` -> `Returns`, `TODO` -> `Todo`)
normalised. v0.1 is a scanner, not a renderer: no XHTML /
Markdown rendering, no macro expansion, no EDoc-spec-grammar
parsing, no form correlation (consumers do it via line
proximity). The OTP 27+ `-doc` attribute system is a
sibling-crate concern (future `rizer-doc-attribute`).
Reference: `lib/edoc/src/edoc_tags.erl` in OTP. See
`docs/crates/rizer-edoc.md` for full scope.

**Depends on:** none -- std-only at the public surface.

**Consumer profile:** documentation generators, code quality
tools, LSP hover text, doc-completeness linters.

### `rizer-exdoc`

ExDoc comment parser for Elixir. Extracts `@doc`, `@moduledoc`,
`@typedoc`, and `@spec` module attributes from Elixir source and
produces a structured documentation value analogous to
rizer-edoc's output shape.

**Depends on:** `rizer-source`.

**Consumer profile:** documentation generators for Elixir
codebases, LSP hover text, doc-completeness linters.

### `rizer-project-lock` (v0.1 ready)

mix.lock and rebar.lock file parsers. Produces a typed
dependency graph with pinned versions and checksums without
invoking a subprocess -- purely static file parsing. mix.lock
is Elixir source-text (tree-sitter-elixir keyword-list map);
rebar.lock is Erlang terms (versioned `{Vsn, [Deps]}` and
beta `[{...}]` bare-list forms both supported). Source
variants: `Hex`, `Git` (rebar3 `{git, Url, {ref, Sha}}` and
`git_subdir`; mix `{:git, Url, Ref, Opts}`), and a
forward-compat `Unrecognised` catch-all.

**Depends on:** `rizer-source` (mix.lock), `rizer-erl-term`
(rebar.lock).

**Consumer profile:** security auditors, reproducibility
checkers, dependency-graph tools that need pinned versions
without a running build tool. See
`docs/crates/rizer-project-lock.md` for full scope.

### Elixir AST -- two crates split by consumer profile

The earlier roadmap entry `rizer-elixir-ast` bundled two
distinct concerns: source-text quoted AST and compiled Dbgi
AST. The two have different inputs, different dependency
graphs, different fidelity, and different consumer profiles.
Splitting along consumer profile -- not along AST source --
gives a cleaner toolbox shape.

#### `rizer-elixir-quoted`

Source-text structural scanner. Parses Elixir source via
`rizer-source` (tree-sitter-elixir) and surfaces module
definitions, function / macro / guard definitions, and
use/import/alias/require calls inside each module. Pre-macro-
expansion: comments, sigils, syntactic sugar all preserved.

**Depends on:** `rizer-source`. Layer 3.

**Consumer profile:** formatters, refactoring tools, macro
inspectors, LSP-style analyses, doc-completeness linters --
anything that runs pre-compile or wants source-text fidelity.

See `docs/crates/rizer-elixir-quoted.md`.

#### `rizer-elixir-dbgi`

Compiled-AST reader. Takes the `Term` carrying the Elixir-Dbgi
payload (the `metadata` field of `rizer-beam-format::
DebugInfo::Elixir`) and lifts it into a typed `ElixirDbgi`
covering module structure, function definitions, attributes,
struct definitions, and type/spec/callback declarations. Post-
macro-expansion: resolved module names, compiler-canonical
line metadata. The Elixir counterpart of `rizer-erl-ast`.

**Depends on:** `rizer-symbols`, `rizer-etf`. Layer 2
(siblings rizer-erl-ast at the same layer per ADR 0009).

**Consumer profile:** callgraph, type-flow analyses, HCR-
safety, anything that wants the compiler's post-macro view of
a module.

See `docs/crates/rizer-elixir-dbgi.md`. Differential oracle
required per ADR 0008 (format-crate tier).

Pickup order: `rizer-elixir-quoted` first, then `rizer-elixir-
dbgi`. Reasoning in the dbgi scope doc's Open Q2.

#### `rizer-elixir-spec` (candidate)

Typed parser for the Elixir typespec mini-grammar (`@spec`,
`@type`, `@opaque`, `@callback` argument shapes), consuming
the raw `Term` bodies surfaced by `rizer-elixir-dbgi`. Sibling
of `rizer-spec` (the Erlang counterpart). Earned-when: a
consumer asks for typed-spec analysis on the Elixir side, or
the `rizer-elixir-dbgi` v0.1 ships and a follow-up consumer
forces the issue.

**Depends on:** `rizer-symbols`, `rizer-etf`,
`rizer-elixir-dbgi`. Layer 3.

**Consumer profile:** type-flow analyses, spec-completeness
linters, dialyzer-style consumers.

## Phase 9 -- format coverage, forensics, and observability

The formats the OTP ecosystem produces and consumes that are not
yet covered by phases 1-8. The gate is the tool-builder test,
not a named internal consumer: these are formats a deployment
tool, forensic inspector, observability agent, or performance
analyst would reach for in their first hours of work. Sequencing
within the phase follows dependencies (rizer-dets and
rizer-disk-log before rizer-mnesia; rizer-trace-events before
rizer-ttb and rizer-tracer-client).

### `rizer-crashdump`

Shipped in phase 7.5. See that section above.

### `rizer-trace-events` (v0.1 ready)

Binary trace event file reader. `frames` / `parse_event` /
`events` entry points; all `erl_tracer:trace_tag()` variants
covered. Reference: `dbg.erl read_term/2` for frame framing;
`erl_tracer.erl` and `erl_trace.c` for per-tag payload shapes.

### `rizer-config`

sys.config / app.config / vm.args parser and structural
validator. The format is Erlang terms in text (rizer-erl-term
is the substrate); this crate adds the layer that understands
what a valid `{AppName, [{Key, Val}]}` list looks like and
validates it against OTP's config semantics. Reference:
`lib/kernel/src/config.erl`, `erts/doc/guides/config.md`.

**Depends on:** `rizer-erl-term`.

**Consumer profile:** deployment tools, config validators,
release inspectors -- anyone who reads or validates a sys.config
offline.

### `rizer-dets`

DETS (Disk Erlang Term Storage) v9 read-only reader. Used by
Mnesia for `.DCD` data files (mnesia's `.DCL` is disk_log
format and lives in `rizer-disk-log`); also used directly by
OTP applications for persistent key/value storage. Forensic
tools need to read these files without a running node.
Differential oracle against `dets:traverse/2` over committed
set / bag / duplicate_bag fixtures. Reference:
`lib/stdlib/src/dets_v9.erl`, `dets.hrl`.

**Depends on:** `rizer-etf` (transitively brings
`rizer-symbols`).

**Consumer profile:** forensic and data migration tools, mnesia
introspection tooling.

### `rizer-ets-snapshot`

ETS table snapshot reader. `ets:tab2file/2` produces a binary
file distinct from the DETS format; `ets:file2tab/1` reads it
back. Forensic tools need to read these snapshots offline.
Differential oracle against `ets:file2tab/1`. Reference:
`erts/emulator/beam/erl_db.c` and `lib/stdlib/src/ets.erl`.

**Depends on:** `rizer-etf`, `rizer-symbols`.

**Consumer profile:** forensic tools, data migration and
inspection tooling, anyone who needs to read an ETS snapshot
without a running node.

### `rizer-disk-log`

disk_log internal-format reader (halt-logs, wrap-log segments,
plus the `.idx` and `.siz` sidecars). Mnesia transaction-log
files (`.DCL`) are halt-logs in this format and parse
identically. Used by mnesia's write-ahead log, SASL event
logs, and applications that log terms directly to disk.
Differential oracle against `disk_log:chunk/2` over committed
halt / wrap / DCL fixtures. Reference:
`lib/kernel/src/disk_log_1.erl`, `disk_log.hrl`.

**Depends on:** `rizer-etf` (transitively brings
`rizer-symbols`).

**Consumer profile:** forensic and debugging tools that need to
inspect disk_log files without a running node.

### `rizer-mnesia`

Mnesia backup and checkpoint reader. Understands Mnesia's schema
(the `.schema` table in DETS), per-table data and log files, and
the backup format produced by `mnesia:backup/1`. Reference:
`lib/mnesia/src/mnesia_bup.erl`, `mnesia_lib.erl`.

**Depends on:** `rizer-dets`, `rizer-disk-log`.

**Consumer profile:** forensic and data-migration tools that
need to read Mnesia data offline; point-in-time recovery tooling.

### `rizer-ttb`

Trace Tool Builder format reader. TTB wraps the binary trace
frames (which rizer-trace-events already reads) in a
higher-level envelope: a metadata file, per-node trace files,
and a merge/filter step. Anyone building production trace
analysis tooling works with TTB sessions, not raw dbg bytes.
Reuses `TraceEvent` types from rizer-trace-events directly.
Reference: `lib/observer/src/ttb.erl`.

**Depends on:** `rizer-trace-events`.

**Consumer profile:** trace analysis tools, post-mortem
inspectors, profiling tooling built on `ttb:tracer/2`.

### `rizer-tracer-client` (v0.1 ready)

Live streaming trace consumer. Reads the IP port exposed by
`dbg:trace_port(ip, Port)` on a remote BEAM node, frames the
streaming `dbg` Op/Size binary format, and yields the same
typed `TraceEvent` stream as `rizer-trace-events` does for
captured files. Generic over any `Read` source so tests use
in-memory cursors and consumers can wrap `BufReader`/`TcpStream`
or alternative transports. The transport is plain
`gen_tcp:connect` (verified against
`~/github/erlang/otp/lib/runtime_tools/src/dbg.erl:2592`) -- no
distribution handshake, no cookie auth, so the dep chain is
just rizer-trace-events without rizer-erldist-blocking. See
`docs/crates/rizer-tracer-client.md`.

**Depends on:** `rizer-trace-events` (shared event types and
parser), `rizer-etf` (mid-level body decode -- see scope doc
notes on the design choice).

**Consumer profile:** live monitoring tools, CI test-failure
trace inspectors, interactive post-mortem tools.

### `rizer-fprof`

Read-only reader for fprof binary trace files
(`fprof.trace` and peers). Composes
`rizer-trace-events::frames` for the `dbg` binary framing
and decodes the fprof-dialect terms (the 6-tuple call record
carrying `{cp, CP}` is fprof-specific) locally.

**Depends on:** `rizer-trace-events`, `rizer-etf`,
`rizer-symbols`.

**Consumer profile:** flamegraph exporters, custom timing
dashboards, post-mortem profilers, per-MFA aggregations
that want the parsed event stream rather than driving fprof
through a subprocess.

The aggregator (replicating `fprof:analyse/1`'s `(cnt, acc,
own)` callgraph computation) and the analysis-text reader
are deferred to a follow-on release with engineering
reasons; see `docs/crates/rizer-fprof.md` Out-of-scope.

### `rizer-eprof`

Reader for `eprof:log/1` + `eprof:analyze/1,2` text output.
`eprof` writes per-process, per-function timing data to a text
file; this crate parses that output into typed `EprofAnalysis`
values surfacing per-process and total-aggregate rows.
Reference: `lib/tools/src/eprof.erl`. Sibling of `rizer-fprof`:
same role (third-party tool consumes profiler output),
different format (eprof writes pre-aggregated text; fprof
writes a binary trace stream consumers aggregate themselves).

**Depends on:** `rizer-symbols`.

**Consumer profile:** performance analysis tooling, regression
detectors, profiling result aggregators that want eprof data
alongside fprof recordings.

### `rizer-cprof`

Reader for `cprof:analyse/0` term-list output. `cprof:analyse/0`
returns a structured term list (not a file); this crate decodes
that shape into typed per-module, per-function call-count values.
Reference: `lib/tools/src/cprof.erl`.

**Depends on:** `rizer-erl-term`.

**Consumer profile:** performance analysis tooling, call-count
auditors, profiling result aggregators that want cprof data
alongside fprof and eprof recordings.

### `rizer-project-probe`

Subprocess adapter for rizer-project. rizer-project discovers
layout via filesystem heuristics with no subprocess;
rizer-project-probe invokes `mix deps.tree`, `rebar3 tree`, and
`gleam deps list` to get authoritative dependency resolution and
exact versions. Separate crate keeps rizer-project clean and
sans-subprocess.

**Depends on:** `rizer-project`.

**Consumer profile:** dependency analysis tools, security
auditors, build-reproducibility checkers.

### `rizer-cover` (v0.1 ready)

Reader for `.coverdata` files written by OTP's `cover` tool.
`cover` instruments BEAM modules with line-coverage counters
and dumps state to `.coverdata` via `cover:export/1`. The
on-disk format is a custom 1-byte-prefix framing carrying
compressed `term_to_binary` blobs, with a `{'$size', N}`
overflow indirection for blobs above the 255-byte threshold
(per `cover.erl::write/2` and `get_term/1`). Two item shapes:
`{file, Module, FilePath}` and
`{#bump{module, function, arity, clause, line}, Count}`. CI
tools and coverage dashboards aggregate coverage data across
builds without re-running `cover`. Sibling of
`rizer-ets-snapshot` (different framing -- ets-snapshot is
disk_log halt-log; cover is its own format).
Reference: `lib/tools/src/cover.erl`.

**Depends on:** `rizer-etf`, `rizer-symbols`.

**Consumer profile:** CI integrations, coverage dashboards,
regression-detection harnesses, coverage-trend analysers.

### `rizer-app-src` (declined)

Originally proposed as a source-form `.app.src` reader
distinct from `rizer-app-resource`. Declined after surveying
the gap: `rizer-app-resource` already parses `.app.src`
source bytes via `from_source_bytes` and ships fixtures from
the OTP `.app.src` corpus. The genuine gap is rebar3
ecosystem `.app.src` files where the `vsn` slot carries a
directive tuple (`{cmd, _}`, `{file, _}`, `{git, short|long}`,
bare VCS atoms `git` / `hg` / `semver` per
`~/github/erlang/rebar3/apps/rebar/src/rebar_utils.erl::vcs_vsn_cmd/3`)
rather than a literal string. That is a typed-field-widening
extension to `rizer-app-resource`'s `vsn` field, not a
separate crate. Pre-1.0, the breaking-change extension is
fine per ADR 0007. Tracked as an *Up next* item in plan.md.

### `rizer-beam-disasm` (candidate)

BEAM bytecode disassembler over the `Code` chunk that
`rizer-beam-format` exposes as raw bytes. Decodes opcodes and
their argument-encoding rules into typed instruction values.
OTP's `beam_disasm` is the canonical reference. The single
biggest gap in the workspace's BEAM-format coverage today.

Sized as a multi-week chunk: hundreds of opcodes, non-trivial
argument encoding (compact terms with tag bits + variable-
length integers), and OTP version drift is real (instructions
change between major OTP versions). Differential oracle
against `beam_disasm:file/1`. Layer-2 sibling of
`rizer-beam-format`.

**Depends on:** `rizer-beam-format`, `rizer-symbols`,
`rizer-etf` (literals).

**Consumer profile:** forensic / security audit tools,
dead-code analyzers operating below the AST level,
hot-path inspection tools, anyone reverse-engineering a
.beam without source.

### `rizer-msacc` (v0.1 ready)

Reader for `msacc:stats/0,2` output (or any equivalent ETF
blob). Note: `erlang:statistics(microstate_accounting)` (the
lower-level BIF) returns threads without the `'$type'` wrapper
the canonical type spec declares; callers serializing for this
crate go through the `msacc:stats/_` public API per
`lib/runtime_tools/src/msacc.erl` lines 100-102. Decodes the
list-of-maps shape into typed `MsaccData` containing one
`MsaccThread` per thread (scheduler / async / dirty CPU /
dirty IO / aux / poll). Both raw (microsecond counters) and
stats (percentage counters with per-thread system field) forms
are accepted. Static parser; pairs with `rizer-msacc-live`
(phase 9.5) which triggers and collects.

**Depends on:** `rizer-etf`, `rizer-symbols`.

**Consumer profile:** VM-internals observability tools,
scheduler-analysis dashboards.

### `rizer-instrument` (v0.1 ready)

Reader for `instrument:allocations/0,1` and
`instrument:carriers/0,1` outputs. Two parser entry points
(`parse_allocations_*` / `parse_carriers_*`) since the BIFs
return distinct shapes; `NotEnabled` surfaced as a typed error
variant for the documented `{error, not_enabled}` path so
callers enable allocator types and retry rather than string-
matching detail fields. `AllocationOrigin` is a four-arm union
(atom / mfa / pid / port) covering every `flags` combination
documented at `instrument.erl:172`. Block-type and allocator-
type atoms are open-set `Atom` (new entries land in nearly
every OTP minor release per `erl_alloc.types`). Three real
fixtures generated under `+Muatags true` against the mise-
pinned OTP 28: `allocations-default`, `allocations-narrow`
(narrower histogram width), `carriers-default`. Differential
oracle (ADR 0008) compares structural shape -- histogram
dimensions (uniform-width-asserted), block-type / allocator-
type atom sets, lower-bounded counts, unscanned-bytes
presence flag -- since absolute counter / size values drift
run-to-run with NIF lazy-load and allocator carrier churn.
29 unit tests across happy paths, every error variant, ETF
round-trip, Pid / Port / Mfa origin variants, and proptest-
driven arbitrary-bytes-never-panic.

**Depends on:** `rizer-etf`, `rizer-symbols`.

**Consumer profile:** memory profilers, allocator-tuning
tools, forensic memory-leak investigators.

## Phase 10 -- static analysis pipeline

Foundational primitives for static program analysis on BEAM
code. The gate is the tool-builder test, as everywhere: a
linter author, type-checker builder, dead-code finder, or
migration-analysis tool author would reach for these. The
prior "2nd consumer must materialise" guard is removed -- it
was the wrong gate. The right gate is clear shape and purpose
with a notional consumer profile. Without these pieces, tool
builders write their own thing rather than wait.

Sequencing within phase 10 matters. `rizer-diagnostics` lands
first -- it is the output shape every analysis-flavoured crate
emits, and having it early lets rizer-hcr-safety be refactored
to use it before more analyzers land. `rizer-callgraph` follows
because its inputs (Core Erlang ASTs) are already in place and
it does not require the type lattice. `rizer-types` is the most
complex crate in the stack and benefits from callgraph and
diagnostics arriving first.

### `rizer-diagnostics`

Shared diagnostic data model. `Diagnostic`, `DiagnosticCode`,
`Span`, `Severity`, and renderer types used by every
analysis-shaped crate. Without this, each analyser invents its
own shape and composition between them is painful. v0.1 ready;
the LSP-overlap question resolved at scope-doc time in favour of
a rizer-native shape (byte ranges, opaque `FileId`, four-level
severity). LSP projection lives in a future bridge crate.

**Depends on:** `std` (no rizer crate deps at v0.1; the layer
rule permits adding `rizer-symbols` if a future shape needs an
identity type).

**Consumer profile:** every crate that produces findings --
rizer-hcr-safety, rizer-callgraph, future linters and checkers.
Infrastructure that pays compound interest. Already wired into
rizer-hcr-safety via `SafetyReport::to_diagnostics()`.

### `rizer-callgraph`

Call graph builder from Core Erlang ASTs. Walks the `apply` and
`call` expressions in rizer-core-erlang's `Expr` tree to build
inter- and intra-module call graphs. Useful standalone for
dead-code detection, reachability analysis, and HCR impact
assessment (which callers are affected by a module change) even
without a full type system. Reference: `cerl.erl` for the node
shapes the graph is built over.

**Depends on:** `rizer-core-erlang`, `rizer-symbols`,
`rizer-diagnostics`.

**Consumer profile:** dead-code finders, reachability checkers,
HCR impact tools, the entry point into any dataflow analysis.

### `rizer-xref` (v0.1 ready, modules-mode)

Cross-reference analysis. v0.1 ships modules-mode (the
NoDebugInfoResult path of OTP `xref:m/1`): undefined functions,
unused exports, deprecated-and-called functions, module call
graph -- all from `ExpT` / `ImpT` / `Attr` chunks alone, no
AST walking. Functions-mode (per-call-site analysis with
locals_not_used, undefined_function_calls with caller info,
etc.) is deferred to v0.2 once `rizer-erl-ast` walking is
wired in. Differential oracle drives OTP `xref:analyze/2`
against committed multi-module BEAM fixtures. See
`docs/crates/rizer-xref.md`.

**Depends on:** `rizer-beam-format`, `rizer-symbols`,
`rizer-etf` (for the deprecated attribute term). v0.2 will
add `rizer-erl-ast`.

**Consumer profile:** build tools, CI quality gates, linters,
release-readiness gates, anyone who wants to know what calls
what across a codebase without spinning up an OTP node.

### `rizer-types`

Set-theoretic type lattice. The BDD-based type engine; a clean
port from diarizer to rizer with the same divergence-honesty
that governs all diarizer borrowing. rizer-hcr-safety's
spec-narrowing analysis currently uses a simplified predicate;
this crate makes it rigorous. The most complex crate in the
foundation stack.

**Depends on:** `rizer-symbols`, `rizer-diagnostics`.

**Consumer profile:** any crate that needs to check subtyping
relations; rizer-hcr-safety for rigorous spec-narrowing; the
full static analysis pipeline.

### `rizer-typesig`, `rizer-dataflow`, `rizer-rules`, `rizer-checker`

Further pipeline stages. Not yet scoped individually; they earn
scope docs when rizer-callgraph and rizer-types are in place and
their consumer profiles sharpen. `rizer-checker` is the
application that pulls the pipeline together.

## Phase 9.5 -- live runtime adapters

The static parsers in phase 9 read what BEAM tools wrote.
Phase 9.5 covers the dual: typed wrappers around live-node
queries and triggers. Each crate composes `rizer-rpc` and
`rizer-erldist-blocking` for the wire layer and surfaces
BEAM-aware semantics on top: typed argument shapes, typed
result values, safety guardrails (match limits, time bounds,
automatic cleanup on consumer disconnect), and recipe-style
APIs where the underlying BIFs are easy to misuse.

The live family pairs naturally with the static parsers from
phase 9: each profiler-output reader gets a live counterpart
that triggers profiling on a remote node, collects the result,
and feeds it through the static parser. Plus the runtime-only
crates whose state has no on-disk shape -- process info,
system info, process groups, supervisor trees.

These earn their place under the toolbox philosophy: tool
builders writing live diagnostics, observability dashboards,
redbug-style ad-hoc tracers, automated profiling harnesses,
and cluster control planes need these primitives. Waiting for
a named consumer is the wrong gate; the toolbox grows by
shipping focused primitives with clear shape and purpose.

### Live profiler adapters

- **`rizer-cprof-live`**, **`rizer-eprof-live`**, **`rizer-fprof-live`**:
  start / stop / collect via RPC; result feeds through the
  matching static parser.
- **`rizer-msacc-live`**: `erlang:statistics(microstate_accounting)`
  trigger + collect; static parser is `rizer-msacc`.
- **`rizer-instrument-live`**: allocator profiling
  (`instrument:allocations/0`, `instrument:carriers/0`); static
  parser is `rizer-instrument`.
- **`rizer-trace-live`**: safe live tracing API. Wraps
  `dbg`/`erlang:trace/3` with automatic match-limit setting,
  tracer-process supervision, automatic disable on consumer
  disconnect, redbug-style recipe interface. Pairs with
  `rizer-tracer-client` for the wire layer.

### Runtime-only queries (no static counterpart)

Per ADR 0017, each BIF-query wrapper in this group ships as a
**sans-io codec crate + `-live` sibling**. The sans-io crate owns
the wire encoders/decoders, typed reply shapes, and typed error
enum; the `-live` crate owns the connection-driving client. This
pattern preserves the sans-io property of consumers like
`rizer-cluster` by construction at the dep-graph level.

- **`rizer-process-info`** + **`rizer-process-info-live`** --
  typed codec / live wrapper over `process_info/2` with batched
  and streaming variants ("info on every process matching X").
- **`rizer-system-info`** + **`rizer-system-info-live`** --
  typed codec / live wrapper over `erlang:system_info/1` and
  `system_flag/2`.
- **`rizer-app-runtime`** + **`rizer-app-runtime-live`** --
  `application:which_applications/0`, env, ancestry.
- **`rizer-pg`** + **`rizer-pg-live`** -- process-groups query.
- **`rizer-global`** + **`rizer-global-live`** -- global name
  registration table.
- **`rizer-net-kernel`** + **`rizer-net-kernel-live`** --
  distribution kernel state.
- **`rizer-supervisor`** + **`rizer-supervisor-live`** --
  single-level supervisor query: `which_children/1`,
  `count_children/1`, `get_childspec/2`. Recursive tree
  walk is live-tier composition, out of scope for the
  codec.
- **`rizer-persistent-term`** + **`rizer-persistent-term-live`**
  -- read-only persistent_term query.
- **`rizer-sys`** + **`rizer-sys-live`** -- introspection
  surface of the OTP `sys` module: `sys:get_status/1,2`,
  `sys:get_state/1`, `sys:log/2`, `sys:statistics/2`. The
  canonical way to probe a stuck or misbehaving OTP
  callback process (gen_server / gen_statem / gen_event):
  state, callback module, last messages, internal queue
  stats. Every gen_server-inhabiting process is reachable
  through this surface; the existing phase-9.5 pairs cover
  the registries (`supervisor`, `pg`, `global`,
  `persistent_term`) but not the gen_server inhabitants
  themselves. Mutating verbs (`sys:replace_state`,
  `sys:install`, etc.) are out-of-domain (read-only query
  crate). Likely consumers: cluster-explorer,
  HCR-safety, operational-debugging tool builders.

### Live crash-capture

- **`rizer-crashdump-trigger`** -- safe trigger + capture for
  remote crash dumps. Connects via `rizer-erldist-blocking`,
  optionally requests `erlang:halt/1` (operator-controlled
  scenario), or reads an in-progress dump file by path. Result
  feeds through `rizer-crashdump` for parsing. Pairs with
  `rizer-crashdump-resolver` (Phase 7.5) for cross-process
  resolution. Trigger: a tool that needs "snapshot a misbehaving
  node and analyse" without manual operator intervention.

### Cross-cutting helpers

- **`rizer-anchor`** -- moved to the foundation-buildout
  (phase 5, layer 6). See the phase-5
  *Foundation-buildout additions* section above for scope;
  phase-9.5 live crates remain a primary consumer. The earlier
  framing as a phase-9.5 helper still holds at the consumer
  level: any phase-9.5 crate that benefits from "cleanup on
  dist disconnect" without the OTP 27+ session-based
  machinery reaches for it.

## Phase 11 -- rollout orchestration

### `rizer-rollout`

Safe staged deployment. Inputs: cluster snapshot, candidate
release, intended HCR plan. Outputs: stage-by-stage execution
with verification gates. Pulls on `rizer-cluster`,
`rizer-hcr-safety`, `rizer-release`. The user-facing app for
production deploy management.

This is far enough out that the design should not be specified
here; we revisit when phases 5 through 7 land.

## Cross-cutting concerns

### Salsa adapters

Per ADR 0003, `rizer-<base>-salsa` adapter crates keep the
foundation clean while enabling incremental computation for
consumers that need it (LSPs, CI caches, interactive tools).
Anticipated adapters: `rizer-beam-format-salsa`,
`rizer-source-salsa`, `rizer-erl-ast-salsa`. These land when
the static analysis pipeline (phase 10) or an incremental
consumer demands them; they are the natural prerequisite for
any IDE-responsiveness work on top of rizer foundations.

### Async adapters

Per ADR 0002, async adapters are deferred until a consumer needs
them. Foundation and protocol crates stay sans-io. The blocking
adapters in phase 4 are sufficient for phase 5 and likely
through phase 7.

### Test infrastructure

A `rizer-fixtures` build-time crate (xtask-style, not in the
public layer map) that compiles real Erlang / Elixir / Gleam
sources to BEAMs and captures real ETF blobs and real distribution
sessions, then commits the bytes. Lands alongside phase 1 because
every subsequent crate depends on it.

`rizer-otp-harness` (test-only crate, not in the layer map; v0.1
shipped) spins up an ephemeral epmd + erl pair for the phase-9.5
realotp suites, polling EPMD for node registration in place of a
fixed sleep. Consumed exclusively as a `[dev-dependencies]` entry
of the realotp tests in `rizer-cluster`, `rizer-trace-live`,
`rizer-instrument-live`, `rizer-msacc-live`, and
`rizer-process-info`. See `docs/crates/rizer-otp-harness.md`.

**Multi-OTP version fixture support.** Several crates defer
fixtures against OTP versions other than the pinned `mise.toml`
version (e.g. pre-OTP-28 compressed-LitT in rizer-beam-format).
The blocker is xtask infrastructure that regenerates
version-tagged fixture sets on demand: `cargo xtask
gen-<crate>-fixtures --otp 26`. Lands as a focused xtask chunk
before the deferred multi-version fixtures can be generated.

### LSP

Not on the roadmap. If a rizer LSP server emerges, it pulls on
the static analysis pipeline (phase 10) and is itself an
application-tier crate. We will reach for `lsp-server` and
`lsp-types` directly rather than building LSP framework primitives.

### Documentation crates (edoc, exdoc)

`rizer-edoc` and `rizer-exdoc` are in phase 8 as anticipated
crates. See that section for scope and consumer profiles.

## Future foundation work (post-buildout)

Foundation-tier work deliberately out of scope for the current
buildout (waves 1 through 5 above) but anticipated as next-
wave work. Each entry names the item, the engineering blocker
or forcing function gating it, and the trigger that flips it
into active work. Listing them here keeps the queue visible
without pre-committing to sequencing.

### `rizer-cluster-mutate`

The mutating sibling of `rizer-cluster`. Same
`(PendingId, DistMessage, ReplyParser)` triple shape, same
`Session` ergonomics, covering `erlang:exit/2`,
`erlang:suspend_process/1`, `code:purge/1`,
`application:start/1`, `process_flag/2`, `register/2`, and the
rest of the mutating BIF set. Promoted from "if a consumer
surfaces" to "next-wave foundation work" given the broader
service-developer audience -- deployment controllers,
partition-aware cache eviction services, and code-load-
coordination services all need the mutation primitives. Stub
scope doc at `docs/crates/rizer-cluster-mutate.md`.
**Engineering blocker:** none beyond design (scope-doc
finalization) and implementation. **Trigger:** a real consumer
profile drives scope-doc finalization; first candidate is the
rollout-tooling track once HCR safety lands.

### `rizer-authorization`

Capability-tier gating for tier-2+ operations across the
toolbox. Capability tiers: 0 (read-only introspection), 1
(mutate-safe -- e.g. `application:start` for an already-loaded
app), 2 (mutate-with-risk -- e.g. `exit/2`, `code:purge`,
`application:stop`), 3 (arbitrary code -- module load, hot-
code-reload). Subjects include `rizer-cluster-mutate`,
`rizer-hcr-safety`, and any future crate whose verbs cross
tier boundaries. **Engineering blocker:** design needs a scope
doc; the substrate exists at `~/rizer-analysis/trust-model/`
covering the tier framework and the
crate-imports-capabilities seam. The seam between this crate
and its subjects (does the gate live on the Session method,
on the underlying verb, on a wrapping `AuthorizedSession`?)
needs to be nailed down with at least one subject crate in
hand. **Trigger:** likely after `rizer-cluster-mutate` lands
and a tool-builder profile demands "let some agents read but
not mutate."

### `rizer-hcr-safety` (completion)

Hot code reload safety primitives. Fun-pinning detection,
two-version-slot constraints, `code_change/3` safety, appup
verification. Already a crate in the workspace
(`docs/crates/rizer-hcr-safety.md`); the v0.1 surface is in
tree but the differential-analysis story against real HCR
scenarios is partial -- the OTP fixtures exercise the static-
analysis paths but not the full live "load new code while
processes are running" matrix. **Engineering blocker:** the
`OtpFixture` test scaffolding needs an extension for HCR-
scenario fixtures (run an old-version module, load a new
version, exercise the documented and undocumented edges of
the code-server's two-version slot). Cross-reference to
`~/rizer-analysis/hcr-rollouts/` substrate for the scenario
matrix. **Trigger:** deployment tooling (`rizer-rollout`)
work that needs HCR safety verification at strength-of-claim
level beyond the v0.1 surface.

### Async sibling adapters (`rizer-erldist-tokio` and friends)

Async-runtime adapter siblings for the blocking foundation
crates. The sans-io codecs (`rizer-erldist`, `rizer-rpc`,
`rizer-cluster`, the phase-9.5 codec siblings, all of
`rizer-cluster-mutate`) work uniformly with async adapters by
construction: the `Adapter` trait is `&mut self` blocking, so
an async sibling implements an async variant of the same
contract. Candidate crates include `rizer-erldist-tokio` (the
async sibling of `rizer-erldist-blocking`) and
`rizer-dist-pool-tokio` (the async sibling of
`rizer-dist-pool`). **Engineering blocker:** design needs to
settle on the Tokio integration shape -- `impl Adapter for
async-self` versus a separate async trait family. The choice
is load-bearing (a separate trait family means every codec
crate grows a second adapter conformance; a single
`AsyncAdapter` re-exported from `rizer-erldist` keeps the
seam thin but pins the design choice early). **Trigger:** a
real consumer demanding async -- most likely a high-
concurrency Rust-side service that cannot tolerate per-
connection thread overhead at hundreds-to-thousands of peers.
ADR 0002 keeps foundation and protocol crates sans-io
indefinitely; the async adapters are themselves adapter-tier
work and obey the same separation.

### `rizer-rollout`

Deployment orchestration. Already on the long-term roadmap
(phase 11 above). The crate consumes
`rizer-hcr-safety` (analyse the candidate release for HCR
safety), `rizer-cluster-mutate` (drive the staged restart),
`rizer-anchor` (cleanup-on-disconnect for partial rollouts),
and `rizer-cluster-fanout` (orchestrate across N peers with
per-target failure isolation). **Engineering blocker:** the
underlying foundation crates listed above must land first;
the rollout machinery is the apex consumer, not a foundation
piece. **Trigger:** when deployment work becomes a forcing
function for a real consumer profile -- e.g. an operator-
tooling project pulling rizer in for managed rolling restarts.

## Per-crate at-a-glance

| Crate                          | Tier | Phase | Status |
| ------------------------------ | ---- | ----- | ------ |
| `rizer-symbols`                | 1    | 1     | ready (v0.1) |
| `rizer-etf`                    | 2    | 2     | ready (v0.1) |
| `rizer-beam-format`            | 2    | 2     | ready (v0.1) |
| `rizer-erl-ast`                | 2    | 2     | ready (v0.1) |
| `rizer-cookie`                 | 2    | 2     | ready (v0.1) |
| `rizer-boot-script`            | 2    | 2     | ready (v0.1) |
| `rizer-epmd`                   | 3    | 3     | ready (v0.1) |
| `rizer-erldist`                | 4    | 3     | anticipated (widened scope) |
| `rizer-rpc`                    | 4    | 3     | anticipated (widened scope) |
| `rizer-epmd-blocking`          | 5    | 4     | ready (v0.1) |
| `rizer-erldist-blocking`       | 5    | 4     | anticipated (widened scope) |
| `rizer-erldist-tls-blocking`   | 5    | 4     | anticipated |
| `rizer-cluster`                | 6    | 5     | anticipated (widened scope) |
| `rizer-cluster-strategy`       | 6    | 5     | anticipated |
| `rizer-dist-pool`              | 6    | 5     | anticipated |
| `rizer-anchor`                 | 6    | 5     | anticipated |
| `rizer_companion` (Erlang lib) | --   | 5     | anticipated |
| `rizer-cluster-fanout`         | 7    | 5     | anticipated |
| `rizer-node`                   | 7    | 5     | anticipated |
| `rizer-cover-live`             | 7    | 5     | anticipated |
| `rizer-erl-rewrite`            | 3    | 6     | anticipated |
| `rizer-explorer`               | 9    | 5     | ready (v0.1) |
| `rizer-spec`                   | 3    | 6     | ready (v0.1) |
| `rizer-beam-diff`              | 3    | 6     | ready (v0.1) |
| `rizer-spec-diff`              | 4    | 6     | ready (v0.1) |
| `rizer-appup`                  | 3    | 6     | ready (v0.1) |
| `rizer-dialect`                | 3    | 9.5   | ready (v0.1) |
| `rizer-relup`                  | 3    | 6     | ready (v0.1) |
| `rizer-release`                | 3    | 6     | ready (v0.1) |
| `rizer-erl-term`               | 2    | 6.5   | ready (v0.1) |
| `rizer-code-server-model`      | 5    | 7     | ready (v0.1) |
| `rizer-hcr-safety`             | 7    | 7     | ready (v0.1) |
| `rizer-source`                 | 2    | 8     | ready (v0.1) |
| `rizer-project`                | 3    | 8     | ready (v0.1) |
| `rizer-app-resource`           | 3    | 7.5   | ready (v0.1)                |
| `rizer-gleam-cache`            | 2    | 8     | ready (v0.1) |
| `rizer-core-erlang`            | 3    | 8     | ready (v0.1) |
| `rizer-behaviours`             | 4    | 8     | ready (v0.1) |
| `rizer-edoc`                   | 3    | 8     | ready (v0.1) |
| `rizer-exdoc`                  | 3    | 8     | ready (v0.1) |
| `rizer-elixir-quoted`          | 3    | 8     | anticipated |
| `rizer-elixir-dbgi`            | 2    | 8     | anticipated |
| `rizer-elixir-spec`            | 3    | 8     | candidate   |
| `rizer-project-lock`           | 4    | 8     | ready (v0.1) |
| `rizer-crashdump`              | 3    | 7.5   | ready (v0.1)                |
| `rizer-crashdump-resolver`     | 4    | 7.5   | ready (v0.1)                |
| `rizer-crashdump-diff`         | 4    | 7.5   | ready (v0.1)                |
| `rizer-crashdump-trigger`      | 5    | 9.5   | candidate   |
| `rizer-trace-events`           | 3    | 9     | ready (v0.1) |
| `rizer-config`                 | 3    | 9     | ready (v0.1) |
| `rizer-dets`                   | 2    | 9     | ready (v0.1) |
| `rizer-ets-snapshot`           | 3    | 9     | ready (v0.1) |
| `rizer-disk-log`               | 2    | 9     | ready (v0.1) |
| `rizer-mnesia`                 | 3    | 9     | ready (v0.1) |
| `rizer-ttb`                    | 4    | 9     | ready (v0.1) |
| `rizer-fprof`                  | 3    | 9     | ready (v0.1) |
| `rizer-tracer-client`          | 4    | 9     | ready (v0.1) |
| `rizer-eprof`                  | 3    | 9     | ready (v0.1) |
| `rizer-cprof`                  | 3    | 9     | ready (v0.1) |
| `rizer-project-probe`          | 4    | 9     | ready (v0.1) |
| `rizer-cover`                  | 3    | 9     | ready (v0.1) |
| `rizer-app-src`                | --   | 9     | declined    |
| `rizer-beam-disasm`            | 2    | 9     | candidate   |
| `rizer-msacc`                  | 3    | 9     | ready (v0.1) |
| `rizer-instrument`             | 3    | 9     | ready (v0.1) |
| `rizer-cprof-live`             | 5    | 9.5   | ready (v0.1) |
| `rizer-eprof-live`             | 5    | 9.5   | ready (v0.1) |
| `rizer-fprof-live`             | 5    | 9.5   | ready (v0.1) |
| `rizer-msacc-live`             | 5    | 9.5   | ready (v0.1) |
| `rizer-instrument-live`        | 5    | 9.5   | ready (v0.1) |
| `rizer-trace-live`             | 5    | 9.5   | ready (v0.1) |
| `rizer-process-info` + `-live` | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair)      |
| `rizer-system-info` + `-live`  | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair)      |
| `rizer-app-runtime` + `-live`  | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair)      |
| `rizer-pg` + `-live`           | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair)      |
| `rizer-global` + `-live`       | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair)      |
| `rizer-net-kernel` + `-live`   | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair)      |
| `rizer-supervisor` + `-live`   | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair)      |
| `rizer-persistent-term` + `-live` | 4+5 | 9.5  | ready (v0.1, ADR 0017 pair)      |
| `rizer-sys` + `-live`          | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair)      |
| `rizer-diagnostics`            | 2    | 10    | ready (v0.1) |
| `rizer-callgraph`              | 5    | 10    | ready (v0.1) |
| `rizer-xref`                   | 5    | 10    | ready (v0.1) |
| `rizer-types`                  | 5    | 10    | anticipated |
| `rizer-typesig` ...            | 5+   | 10    | anticipated |
| `rizer-rollout`                | 9    | 11    | anticipated |

Tier numbers above are planning estimates. The authoritative
layer map lives in `crates/xtask/src/main.rs` and is updated when the
crate actually lands.

**Status values.** `ready (vX.Y)` -- shipped per
ADR 0005's release-readiness checklist. `anticipated` --
named on the roadmap with a clear consumer profile, deps
known, sequencing in mind; will land when its turn comes.
`candidate` -- well-shaped enough to know it earns its place
under the toolbox philosophy, deps shipped or near-shipped,
but no specific commitment to sequencing yet. Candidates can
move to anticipated when a sequencing decision is made, and
to ready when the work lands. `ready-pre-split` -- a crate
that shipped per ADR 0005 but stands in front of a structural
split (e.g. ADR 0017's sans-io / -live split for phase-9.5
BIF wrappers). The current shape is correct and released;
the split is anticipated as a structural refactor without
behavioural change. Flips back to `ready` post-split.
`declined` -- a previously listed candidate where stewardship
review concluded the shape is wrong (typically because the
work belongs in an adjacent crate, or because the gap that
motivated the candidate is illusory). Declined entries stay
in the at-a-glance table for the audit trail; the section
body describes the reasoning. The five values are meant to
make it visible what is on the table without forcing premature
sequencing.

**Pair rows.** Some rows list two crate names separated by
`+` (e.g. `rizer-app-runtime` + `-live`). These are ADR-0017
sans-io / -live pairs: the bare-named crate is the sans-io
codec, the `-live` sibling is the live client. The pair is
the planning unit; tracking them as separate rows would
double the table without adding signal.

## Open questions

These are decisions we have not made and should not pre-decide.
Each one becomes a decision (ADR or scope-doc commitment) when
the relevant phase begins.

1. **`rizer-rpc` shape.** Mirror `rpc:call` exactly, or expose
   the underlying gen-server cast pattern and let consumers
   build their own RPC shapes? Decide during phase 3.
2. **Set-theoretic lattice ownership.** When rizer-types begins,
   do we copy the BDD core out of diarizer or share a crate?
   Probably copy until the design stabilises across both; decide
   at the start of that work.
3. **Async adapter timing.** What consumer first forces tokio?
   The CLI explorer is fine sync. A long-running server might
   not be. Decide if and when that consumer appears.
4. **Cluster crate granularity.** One `rizer-cluster` with
   submodules vs N separate crates (`rizer-cluster-process`
   etc.). Start as one, split if it grows. Decide during phase 5.

### Resolved (kept here for the audit trail)

- ~~Atom interner shape.~~ Resolved phase 1: `Arc<str>` backed,
  no global interner. See `docs/crates/rizer-symbols.md`.
- ~~`Pid` ergonomics.~~ Resolved phase 1: private fields, smart
  constructors with typed `ConstructionError`. See
  `docs/crates/rizer-symbols.md`.
- ~~Differential test harness portability.~~ Resolved by
  ADR 0008: oracles are committed files; OTP is needed only for
  regeneration. Contributors without OTP run all gates against
  the committed oracles.
- ~~`rizer-diagnostics` vs LSP types.~~ Resolved at scope-doc
  time (phase 10): rizer-native shape (byte-range spans, opaque
  `FileId`, four-level severity, two-part stable code). LSP
  projection deferred to a future bridge crate. See
  `docs/crates/rizer-diagnostics.md`.

## When to revisit this doc

- After each phase ships, update the status column and tighten
  the next phase's scope based on what we learned.
- When a new application is proposed, add its dependencies as
  anticipated entries and reorder the queue if it changes
  priorities.
- When an open question gets answered, link the answering ADR
  or scope doc and remove it from the list.
