# DREAM backlog

This is the forward-looking queue for v0.8 and later work.
[plan.md](plan.md) names the current direction; the
[roadmap](../design/02-roadmap.md) describes milestone outcomes. Remove an
entry when its work is complete. Git history and the maintained design or
scope document own the result.

The queue covers Rust and BEAM interoperability, test and performance work,
pre-1.0 polish, trigger-dependent items, and permanent non-goals. A newly
confirmed difference from the pinned OTP behavior is a bug to fix immediately,
not ordinary backlog work.

Route entries as follows:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
  This doc carries a one-line pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*;
  this doc is decided-not-done only.
- **Out of scope** items are named explicitly so a cold reader sees the
  boundary.

Groom the queue at coherent work boundaries: remove completed entries,
reclassify stale ones, and promote work that has become actionable.

## Classification

Per `docs/stewardship/scope-and-completeness.md` + `docs/design/02-roadmap.md`
(the milestone arc). Every live entry is one of:

- **The standing OTP-parity bar (not a bucket).** v0.7 shipped it; it
  does not close: ZERO functional gap vs a standard / mise-pinned OTP
  29 build -- no `notsup`/`badarg`/stub/wrong-output anywhere the
  reference OTP 29 SUCCEEDS. A NEW divergence found by differential
  testing or the standing `bif-gap-sweep` (see Reference) is a bug to
  fix now, never a queued item. The PERFORMANCE half's completion
  (parity-or-better on the named residual rows) continues as the
  v0.8-PARALLEL program below per the ADR 0023 amendment.

- **v0.8 / Rust<->BEAM interop + test-suite work.** Three homes:
  (a) the interop buildout -- design references at `docs/rust-interop/`;
  (b) the v0.8-PARALLEL perf-parity completion (delegable; designs on
  the shelf); and (c) ALL test-suite work -- test-suite improvements,
  test performance / parallelism, fuzzing, flake-gating, the loom
  harnesses, proptest / property-oracle expansion, the high-N scheduler
  sweep, and the test-support migration.

- **v0.9+ / DREAM-only high-value + pre-1.0 polish.** DREAM doing what BEAM
  cannot while staying BEAM-compatible, plus the behavior-neutral road to 1.0:
  refactoring, crate-splitting, cleanup -- `dreamvm-sched` decomposition, the
  `dreamvm-etf`/`erly-etf` dedup, the design-debt refactoring notes
  (dependency-DAG) -- and the beyond-BEAM deployment targets
  (WASM/embedded/unikernel, incl. the WASM guest tier the interop
  design names as its sandboxed 4th mode). Speculative + structural;
  future-valuable, so NOT permanent-OUT.

- **CONTINGENT -- fix-on-trigger, NARROWED by the no-surprises rule.** Because
  the standing parity bar means ZERO functional gap vs the pinned OTP 29,
  CONTINGENT NEVER holds "OTP does it, DREAM `notsup`/`badarg`/stubs,
  fix-on-trigger" items -- those are surprise-generators and are fix-now
  bugs under the standing bar. CONTINGENT keeps ONLY: (a)
  capabilities the pinned OTP 29 ALSO lacks (DREAM matching `notsup` = parity,
  e.g. a NIF-absent optional build mode); (b) external-dependency-blocked work
  (Rust `alloc_error_hook` #51245 stabilization); (c) genuinely non-OTP-parity
  behaviour (multi-tenant primitives and single-tenant adversarial-bytecode
  hardening -- OTP does not provide these either); (d) DORMANT perf levers
  that are "could-be-faster," not "broken" (JIT y_stack, IR instruction-count,
  X-register scale, CATree ETS, lock-free atom read-path, TLS session resumption,
  acceptor-pool single-mutex, `unsafe-*` gates, streaming/mmap `.beam` load, DT-6
  dialyzer-perf). Plus the acceptable NON-functional divergences that are not
  gaps at all: where OTP is itself non-portable or the value is VM-internal
  (map / atom-index iteration order, `erts_debug` heap estimates), degenerate
  failure-mode races, and ops/packaging tooling on a separate axis (install
  layout, `erl_call`/`heart`/`run_erl`). Read CONTINGENT as "not a surprise for
  standard OTP code," not "owed."

- **NORTHSTAR (1.x / 2.0).** ONLY the pure-Rust / erly-`NodeSubstrate`
  convergence (ADR 0011) -- DREAM's VM substrate meeting erly's OTP-service hosts
  on the `NodeSubstrate` seam. A separate post-1.0 program. (The crate-splitting
  / structural cleanups that used to sit here moved to v0.9.)

- **OUT.** Principled PERMANENT non-goals -- antithetical to DREAM's
  design/strategy, so no milestone brings them IN absent a fresh ADR with a real
  trigger (contrast CONTINGENT, which already has a path in): DREAM-specific
  OpenTelemetry surfaces, the C NIF ABI, reimplementing every OTP module from
  scratch, proprietary `mFn` VM hooks. NB multi-tenant
  primitives + `gen_sctp` are CONTINGENT (named triggers), NOT OUT; Rust-native
  gen_server hosting for NATIVE processes is v0.8 (`docs/rust-interop/`
  Home 1) while the pure-Rust node convergence stays NORTHSTAR; and
  WASM/embedded/unikernel targets are v0.9 beyond-BEAM (parked, not
  declined).

## Grooming disciplines

Rules that govern classification + grooming; apply when promoting or demoting any
entry.

1. **Perf root-cause rule.** A perf deferral must NAME its cause. "Slow, we never
   pinned why" is not a deferral -- it is investigation work until the cause is
   known (typically the interpreter dispatch cliff -> the JIT, or multi-scheduler
   migration). Any easy + SAFE win, take it; only systematically-hard /
   larger-design / JIT-dependent residuals defer, each with an explicit root-cause
   attribution. An entry that cannot name its cause is mis-filed.

2. **"Can't byte-match" is not a deferral.** For a FUNCTIONAL surface, "we can't
   reproduce C BEAM's exact bytes" is never a reason to leave it unimplemented. A
   dead-or-wrong-output feature is a worse divergence than a faithful
   implementation whose absolute VM-internal values (heap words, `code_size`,
   table bytes, GC/io counts) differ. Implement the behaviour + shape; document the
   VM-internal values as such -- the posture taken for `statistics(io)` /
   `statistics(garbage_collection)`.

3. **100% BIF coverage bar.** Target 100% of the BIF surface a STANDARD OTP 29
   build exposes. Where OTP only provides a BIF through an OPTIONAL NIF that can be
   absent (socket_nif, exotic-curve crypto), DREAM matching the NIF-absent OTP
   behaviour -- honest `notsup` with the exact error shape -- COUNTS as covered (a
   real OTP build mode). The number driven to ZERO: any BIF where DREAM
   `notsup`/`badarg`s but a standard build SUCCEEDS. Tooling: `cargo xtask
   bif-gap-sweep` + the stdlib-coverage sweep. (Coverage != byte-match on
   VM-internal values.)

4. **The 3-question idea filter** (lifted from the differentiator
   thesis; proven in the 2026-07 prototype-archive triage). Any
   new-idea intake scores three axes before earning a bucket: does it
   serve CERTAINTY (things behave as specified), CONTINUITY (systems
   survive change), or REACHABILITY (the capability is reachable from
   where users already are)? Zero on all three -> park it regardless
   of shine; for accepted ideas the axes name WHICH story they
   strengthen.

## Milestone shape

The live shape is the groomed sections below (the source of truth; specific counts
rot after each sweep). The arc: v0.6 shipped the parity gate; v0.7 shipped OTP
parity (tag `v0.7.0`, 2026-07-11) under the no-surprises rule, with the
parity-or-better perf completion continuing past the tag per the ADR 0023
amendment; **v0.8 is the CURRENT target: Rust<->BEAM interop (design complete
at `docs/rust-interop/`) + ALL test-suite work + the v0.8-parallel perf
program**; **v0.9 is DREAM-only high-value + pre-1.0 polish** (crate-splitting,
refactoring, beyond-BEAM targets); CONTINGENT is NARROWED to non-surprises
(OTP-also-lacks / external-dep / non-OTP / dormant-perf); NORTHSTAR is the
erly-`NodeSubstrate` convergence (1.x). See `docs/design/02-roadmap.md`.

---

# v0.8 -- Rust<->BEAM interop + test-suite work (CURRENT)

The standing bar carries forward from v0.7: no
`notsup`/`badarg`/stub/wrong-output anywhere a standard, mise-pinned OTP 29
build succeeds. `cargo xtask bif-gap-sweep` must remain at zero and be rerun
after an OTP bump. v0.8's release bar is the user-facing
[Rust interop release proposition](../rust-interop/09-acceptance.md#release-proposition).

## 1. The interop buildout

ADR 0029 owns the durable architecture. The task guides and current design
references live in `docs/rust-interop/`; executable behavior lives in the SDK,
examples, and tests. Unfinished correctness and ergonomics work belongs in this
backlog or `docs/rust-interop/known-issues.md`, not in a second chronological
implementation plan.

Current quality-of-life candidates:

- **Resource-owner capability reachability.** `ResourceOwner::current` captures
  the active BEAM scheduler context and is therefore the right path for a
  synchronous BIF, but native async, thread, and fiber process homes also need
  a non-ambient way to obtain the capability for their own pid. After the
  current host-runtime API work settles, carry the VM resource-owner registry
  in the process execution context and expose the self-owner there. If
  `ProcessHandle` later exposes an owner for another process, minting must
  validate that the handle has the same VM scope and that the target is still
  live; `Node` must not accept a raw pid and choose a registry implicitly.
- **Language-launcher parity.** The namespaced and multi-call help surfaces
  track the pinned OTP and Elixir option inventories without requiring host
  language binaries. Known high-level launcher gaps fail explicitly instead
  of being ignored. They include `erl`'s `-emu_type`, `-emu_flavor`, `-epmd`,
  `-start_epmd`, `-make`, `-compile`,
  `-man`, and `-master`, plus Elixir and IEx's detached `--pipe-to` mode.
  Close these as launcher-compatibility work; do not paper over them with host
  `erl`, `elixir`, or `run_erl` dependencies in assembled applications.
- **Network compatibility gaps.** The current `dreamvm-bif-inet` scope records
  standard OTP successes that the native hosts still stub or handle
  differently. Highest-signal gaps include classic socket metadata,
  `prim_inet:open`, modern `socket` registry and global-control
  behavior, open-option behavior, and options that report success without being
  applied.
  Close these under the standing parity bar and keep the scope's verified gap
  list current as each differential lands.
- **Native semantic-intercept reduction audit.** Registry-backed BIF bodies now
  enter one accounted dispatch operation in the interpreter, JIT, and
  spawn-target bootstrap. Intercepts that implement the BEAM operation directly
  instead of delegating to a registry body still have heterogeneous accounting:
  process-dictionary, runtime-state, code, persistent-term, port, send, and
  apply families rely on an opcode baseline or bespoke work charges. Audit each
  family against pinned OTP and give it an explicit cost contract. Do not infer
  a cost from a registry stub: some intercepted MFAs have no registration, and
  others deliberately replace a stub whose descriptor does not describe the
  scheduler-owned work. Persistent-term enumeration is complete: `get/0` and
  `info/0` charge their operation-observed entry count; point operations keep
  the baseline. Process-dictionary source review found no proportional OTP
  charge, so its current baseline-only contract is intentional. The send family
  is complete: the operator, `send/2`, `send/3`, and the port intercept pay the
  one-reduction instruction/call cost plus OTP's four-reduction success charge,
  while errors and no-connect returns keep only the baseline. `apply/2,3` are
  also complete: they keep the one-reduction call transition used by OTP's
  specialised apply instructions, then charge a resolved BIF's own cost when
  applicable. The old-code live-frame scan is complete: self queries charge the
  caller, while cross-process and purge requests charge the target that performs
  the scan; both charge OTP's probes as they are reached, plus one reduction per
  32 logical stack words before the continuation scan. The remaining audit is
  two runtime-state continuation gaps, the code metadata/loading and high-level
  `code:*` adapters outside the live-frame scan, and the port
  open/command/control/info family. The completed runtime-state source audit
  keeps C-backed atom conversion, direct `system_info`, match-spec test, and
  synchronous `statistics` arms at the OTP call baseline: their OTP 29 bodies
  neither bump reductions nor yield. The Erlang
  `binary_to_{,existing_}atom/1` wrappers restore the two fixed reductions that
  direct interception skips. DREAM's additive `native_info` surface charges the
  process-table, dangling-import, and NIF-interception entries it actually
  visits; point lookup with empty node-wide metadata remains baseline-only.
  The residuals are `memory/*`, whose OTP implementation gathers allocator
  replies and processes them in Erlang, and the asynchronous
  `statistics(scheduler_wall_time | microstate_accounting |
  garbage_collection | io)` gatherers. Those need explicit continuations or an
  oracle-backed equivalent, not a guessed flat/proportional cost. DREAM's
  current `memory/0` projection also recomputes process memory once per category,
  repeating the same process-table scan; the continuation work should snapshot
  the aggregates once and account that one walk. For each remaining family,
  distinguish a baseline-only OTP operation from one that reports work or
  yields; do not substitute the cost of a registered fallback stub.
- **Monitored off-VM calls.** `Node::call` currently registers a reply alias and
  sends the request without monitoring the resolved process. A missing server
  or one that exits during the call therefore waits for the deadline and
  returns `CallError::Timeout`; process-home calls and OTP `gen:call` receive a
  monitor `DOWN` with the BEAM reason. Extend the host-call operation so the
  scheduler applies the monitor before delivery, completes the alias with a
  typed exit error, and removes both monitor and alias on reply, timeout,
  cancellation, or shutdown. Cover local absence, mid-call exit, a reply/exit
  race, remote `noconnection`, and late replies after cancellation.
- **Native effect/read ordering fence.** `HostOp` effects and
  `SubstrateQuery` reads deliberately use separate scheduler lanes. The
  existing `QuiescenceFence` only proves that its receiving scheduler consumed
  the preceding ingress pass. At multiple schedulers, an earlier send,
  monitor, exit, or timer operation may have been routed into a destination
  inbox while a pid query reaches that destination's query lane first. Do not
  expose the current marker as read-after-effect synchronization. The smallest
  viable general shape is an applied-effect fence: assign monotonic sequence
  numbers per ingress source, track completion of each accepted effect, and
  carry that completion through host-op and cross-scheduler routing. A local
  effect completes when its query-visible state changes; a routed effect
  completes only when the destination applies it, not when the source enqueues
  it. A fence registers at the source's current sequence and acknowledges from
  the shared completion tracker after every earlier effect completes. The host
  thread may then issue an ordinary query; no scheduler waits synchronously.
  Migration must carry or resolve completions already in flight, and scheduler
  shutdown must fail pending fences instead of stranding waiters. Keep the
  trusted effect lane and bounded application ingress at their current bounds.
  Race coverage must force (a) an effect arriving just after the local host-op
  pass, (b) a sibling-routed effect overtaken by the direct query lane, (c)
  migration between routing and application, and (d) a node-wide aggregate
  with one delayed sibling.
- **Trap continuations for bulk BIFs.** Several OTP-trapping operations now
  charge proportional reductions in DREAM, but the Rust body still completes
  in one scheduler turn before that reduction debt takes effect. This keeps
  cumulative accounting and later sibling progress useful while leaving a
  larger single-turn latency bound than OTP for very large inputs. Introduce
  resumable slices for the operations whose pinned OTP implementation traps,
  starting with a differential latency/interleaving case that distinguishes a
  continuation from post-return charging. Keep each continuation's owned state
  explicit and charge only the work completed in that slice.
- **GC collector-contract gaps.** Close three correctness boundaries before
  treating every feature configuration and size report as interchangeable:

  - The safe snapshot fallback retains candidates by structural `=:=` equality.
    Separate equal allocations therefore survive together when only one is
    rooted, delaying resource cleanup and inflating heap/accounting state. Give
    the fallback allocation identity or narrow it to an explicitly non-runtime
    test model.
  - Arena limits use OTP's BEAM-word values, while young/old fullness and
    allocation pressure compare them with cons-cell counts. Boxes live outside
    those region limits. Move triggers, growth policy, and process-info sizes to
    one physical-word unit and cover mixed cons/boxed graphs against OTP.
  - The thread-local arena installation seam is callable from safe Rust even
    though dropping its `ProcessHeap` before context-out leaves a dangling
    pointer used by later `Term::cons`. Replace the raw
    install/clear protocol with a lifetime guard or make the full cross-crate
    unsafe contract explicit without weakening the workspace unsafe policy.
- **GC boxed-word accounting residual.** `GcStats`, reduction charging, and
  `statistics(garbage_collection)` now use machine words in both collectors;
  arena cons cells count as two words and major forwarding marks retain exact
  young/old provenance. Arena boxes have no generation-region identity and are
  reported separately. A directly held box is counted when its final outer
  reference is reclaimed, but nested boxes released only by a parent box's
  destructor are not visible to the pass. Close that residual only with an
  allocation/ownership design that can count the physical box once without
  guessing through shared references.
- **Runtime boundary follow-ups.** Keep the maintainer detail in
  `docs/rust-interop/known-issues.md`. Process-home lifecycle, node monitoring,
  timers, calls, replies, and fiber eval now stay behind scheduler-owned
  effects. Continue auditing new surface area for scheduler state leaking into
  host tasks. The daemon boots on the scheduler's final thread, and internal
  `AwaitMailbox` specialists can resume one short continuation before bytecode
  continues.
- **Per-process resource policy.** The VM-wide message- and signal-queue caps
  are useful node backstops, but the Rust SDK cannot assign different limits to
  individual BEAM or native processes. Design one host-side spawn policy for
  mailbox length, signal-queue length, memory, and scheduling budget, with
  introspection and typed termination reasons. Keep the default OTP-compatible
  and do not present in-process limits as a hostile-tenant sandbox. Avoid
  inventing an OTP `process_flag` name that stock BEAM rejects; the Rust-owned
  configuration boundary can be additive without changing pure-BEAM behavior.
- **Distribution topology policy.** Named `Vm` instances and fixed local
  clusters already compose through the public SDK with explicit Tokio, EPMD,
  scheduler, listener, peer, and shutdown ownership. The next layer is dynamic
  membership and reconnect policy: seeds, backoff, membership changes, rolling
  replacement, and application-aware migration. Keep those choices above the
  reusable VM-local distribution runtime instead of baking one deployment
  topology into it.
- **Mixed-language assembly follow-ups.** The v0.8 bar is a usable checked path
  for representative Rust, Mix, rebar3, and Gleam projects. Fix defects that
  block those projects from being built, run, and iterated on; defer broader
  packaging coverage until the VM, Rust SDK, and performance work is settled.
  An explicit package-cache root now isolates and reuses Hex, rebar3, and Gleam
  package objects without claiming to disable network access. Generated crates
  already carry the distribution's exact OTP and
  Elixir archives, and the default Mix producer runs through that distribution.
  The checked Mix, rebar3, and Gleam loops recompile loose source and `priv`
  content over the bundled baseline. Phoenix's request-driven Mix recompilation
  is checked through an assembled development executable after source and
  resource changes.
  Production packaging still needs acquisition and offline policy for the Rust
  toolchain, Hex and package caches, and explicit producer overrides. Omitted
  rebar3 and Gleam tools import a matching
  pinned host executable or download a checked official release, verify its
  digest, and reuse it offline. Creating or customizing a DREAM distribution
  also needs pinned OTP and Elixir source or archive acquisition plus a
  deliberate runtime-content manifest. These are follow-up work unless a
  missing piece blocks the representative v0.8 examples. A compiled
  Gleam application and `gleam_stdlib` remain ordinary application bundles of
  BEAM modules; they do not need a separate runtime archive. The remaining
  virtual-resource work should be driven by real application behavior rather
  than an attempt to make an immutable archive indistinguishable from a host
  filesystem.
- **Application-scale source compilation.** `Node::compile_and_load` is an
  ergonomic in-VM helper for small generated Erlang modules, with structured
  diagnostics, cancellation, and one pipeline timeout. It deliberately has no
  epp context, include resolution, source chunks, dependency graph, or file
  abstraction. Do not grow those concerns one option at a time. A real
  application compiler should consume bundle or development-overlay files,
  preserve source identity, resolve includes through the VM's resource view,
  and load a coherent module set. Elixir and Gleam compilation should meet the
  same abstraction at their language front ends.
- **Runtime child-command policy.** `VmConfig::child_commands` now gives a
  custom embedder the same VM-private PATH re-entry used by generated binaries.
  The remaining work is to move command resolution beyond temporary links into
  a per-VM resolver at the port-spawn boundary. Preserve ordinary OS
  child-process behavior by default, while
  letting embedders allow, deny, or redirect named commands. DREAM's own
  `erl`, `elixir`, `mix`, and related entry points should resolve to the
  application-provided runtime; external tools such as `git`, `make`, rebar3,
  native compilers, and custom ports must be declared, packaged, delegated to
  the host, or rejected clearly. A no-process platform needs an explicit
  in-process provider rather than an accidental claim that PATH shims supply
  process semantics on a unikernel.
- **Test helper ergonomics.** Add the remaining helpers only where a checked
  external workflow demonstrates their value:

  - a `#[dreamvm_test::differential]` attribute that runs one body against
    DREAM and the pinned reference VM;
  - property strategies for values implementing the codec traits;
  - readable state snapshots and delivery-pattern assertions with structured
    expected-versus-actual output;
  - trace-sequence assertions once native-pid tracing has a stable contract;
  - truncation-aware differential errors that retain stderr, plus bounded
    wait-until-dead sampling in driver scripts;
  - incident bundles for facade test failures once stitched trace enrichment
    is available.

  Consider a file-based fixture helper only if `Vm::load_erl` and `load_ex`
  prove awkward for a real large fixture; avoid adding a build-time compiler
  dependency by default. Keep new tool-backed tests on the shared toolchain
  support, and use committed fixtures or in-VM compilation when exact `erlc`
  output is not the subject of the test.

## 2. v0.8-PARALLEL -- the perf-parity completion program

Continues past the v0.7 tag per the ADR 0023 amendment (delegable;
designs precise; does NOT need the design window). The measured state
of record is `docs/perf/status.md`; the named residual rows (ring,
gen_server, sieve, mix-compile, binparse, counters, etf, socket-list,
timer) are each owned by a design on the shelf below. The v0.9
completion sweep finishes whatever this program leaves.

**Measurement rules (standing):** raw-expression `-eval` micro-probes
measure the erl_eval double-interpretation tax (~33x DREAM vs ~2x OTP),
not the target subsystem -- size probes from COMPILED fixtures only.
Negative/regression verdicts need hardware counters (instructions:u),
never wall.

### The hard-problem design shelf (the design capital)

Every remaining HARD perf problem has a fully-worked design doc so its
implementation tail is executable without re-derivation (the 2026-07-10
steward directive; executions land v0.8-parallel / v0.9). The shelf:

- **Gate-2 JIT program** (`docs/design/beamasm-architecture-study.md`
  + `gate2-capability-map.md` + `gate2-jit-program.md`). A COVERAGE
  problem (cross-module = 71.6% of rejections), solved by module-level
  coverage over a code-index-versioned per-MFA dispatch slot table;
  the continuation stack stays; BeamAsm has NO stack maps
  (grep-verified) so any "GC safepoints" framing is SUPERSEDED. First
  increment A0 (dispatch slot behind a measurement gate) = task #75;
  Track B head = #69; Track C co-owned with the process-row design.
  Owns: mix compile, dialyzer, serving saturation, gen_server's
  dispatch share, the binparse residual.
- **Process-row end-state** (`docs/design/process-row-endstate.md`).
  The mailbox VecDeque already IS the end-state (O(1)-unlink premise
  REJECTED on cache grounds; monitor pooling REJECTED, OTP mints fresh
  per call). The join = Box the Process (increment A, #77, mechanical)
  then the resident checkout/check-in context (increment B, the hard
  chunk). Honest budget: the join alone 90K -> ~83K ins/hop -- the row
  reaches OTP only with machinery + term-model + dispatch together.
  Interop reservations (AwaitMailbox wake bit, AliasTarget::Channel)
  incorporated; the interop's Phase A consumes them.
- **Term-build arena (option B)** -- designed + deferred with measured
  triggers: `docs/design/term-build-arena.md` + ADR 0028 (jemalloc
  default shipped as increment 1 at the v0.7 cut; the arena itself
  waits on its triggers).
- **Native-boundary substrate**
  (`docs/design/native-boundary-substrate.md`) -- the as-shipped
  boundary model + the R1-R6/AwaitMailbox delta map. Now CONSUMED by
  `docs/rust-interop/` (the interop design is its executor); it stays
  authoritative for the substrate seams themselves.

### Open perf lanes (ranked; task list is a subset -- this is the source)

- Subsystem measurement coverage
  (`docs/perf/subsystem-measurements.md`): the maintained rig covers sockets,
  TLS, binary parsing, zlib, ETF, timers, and counters. Add rows for
  distribution round trips, process-exit fanout, active tracing, cold
  file/code paths, and QLC before selecting optimizations in those areas.
  Re-check implementation leads in `docs/perf/investigate-later.md` against
  current code and a measured row before scheduling them.
- HTTP active-mode charlists ({packet,http}, not http_bin): the SOLE
  open spine-class row (deferred from the trap-seam lane -- needs a
  stateful reader-task deferral in the delicate active-framing path,
  for a bounded leak only {packet,http} charlist mode hits; real
  consumers use binary/http_bin). Fresh follow-up lane.
- JIT bit-syntax + admission residuals (one compiler.rs lane, task
  #61): inline the bs_match field decode (binparse landed 35.6x ->
  ~18x with the walk native + native band/bor/bxor; single digits
  needs the per-field shim call inlined) + standalone
  bs_get_tail/bs_get_binary2 admission + W3b never-returning
  call-out (~170 helpers; recipe in admission-w3-2026-07-11.md) +
  is_tuple/test_arity Y-src (the last ~9 of the corpus-predicted
  Y-reg unlock).
- socket list residual (post-de-quadratic, row now 2.68x): the
  single-build refinement -- elide the redundant copy_into second
  charlist build at trap resume (~2.7x -> ~1.7x; conditional
  provably-safe skip on the cross-process copy seam; task #66,
  route with #59).
- jiffy residual (2.09x ins / 2.81x cyc after the borrow-encode +
  Term-native decode landed): the structural remainder is (a) the
  term-build ARENA seam below, (b) a hand-written Term-native JSON
  parser retiring serde_json's arbitrary_precision token dispatch
  (~10-12%; risk to the {Pos,Atom} error taxonomy -- design-first),
  (c) a fast decode path for the return_maps option shape.
- **Term-build arena (the converged structural seam; task #59).**
  Three lanes now point at per-node boxed_alloc where OTP bump-heap
  builds: jiffy profile (21.6% boxed_alloc), msgcopy decomposition
  (recycle the boxed alloc), the AEAD/#58 copy tax. A bump/arena
  term-BUILD path moves ETF, jiffy, msgcopy, binary_to_term, and
  every term-building BIF at once. TERM-MODEL program: design-first,
  sequence #58 copy tax + this as ONE program, not parallel lanes
  (the arena's triggers + adjudication: `term-build-arena.md` +
  ADR 0028; the interop's OwnedTerm/detached-and-Send shape is a
  standing constraint on any arena ownership model).
- Native-boundary payload copy tax (post-AEAD residual, 2.10x -> 1.5x
  path): Cow/zero-copy flatten_iodata for contiguous binaries +
  adopt-not-copy Term::binary(Vec) (term-model adjacent, sequence with
  immediate-atoms; task #58).
- **gen_server per-hop machinery**: the ~55K-instruction `$gen_call`
  round trip; the monitor/ref-lifecycle sub-lever is the first bite;
  OTP's gen.erl optimizations are the reference. (The process-row
  design owns the structural end-state; this is the incremental lane.)
- **pending_wakeups preflip extension** (wake-hints follow-up): gen_server's
  request send routes through erlang:send/3 -> pending_wakeups (shared
  with timers/signals/monitors), which the W preflip does not touch;
  retype it to carry the hint + classify only plain user sends.
  Higher-risk, small payoff -- only with a fresh profile.
- **sieve alloc residual**: `tagged::view` tag-decode share. Formerly
  routed to the Type-chunk consumers, which measured NULL -- re-profile
  before spending a lane. NOT a standalone arena lever (Region::bump
  inline adjudicated below the small+safe bar; per-process resource
  flags rejected -- ~34 entry sites, missing one leaks an fd).

### Dependency + typing tracks

- **NIF-surface perf floor (B7/B2/B3).** The
  re-authored NIF surfaces (crypto, jiffy, zstd) have exhaustive
  differential CORRECTNESS oracles but NO throughput floor vs the C
  NIFs they replace. Adjudication: nif-abi.md's "capability lever, not
  a ratio lever" framing governed the TRACK's purpose and stands; it is
  NOT an exemption from ADR 0023 -- a ported surface grossly slower
  than its C NIF is a no-surprises violation on any workload using it.
  Adopt as REPORT-FIRST: (a) B7 throughput benches per surface (crypto
  hash/AEAD vs the OTP C NIF, jiffy encode/decode vs OTP jiffy, zstd
  round-trip vs reference C -- budget guidance from the design phase:
  crypto within 1.5x, jiffy within 2x), measured then adjudicated --
  gates only if a surface is grossly off; (b) B2/B3 conversion
  decode/encode benches WITH allocation-count asserts (borrows == 0
  allocs) as the standing regression net; (c) B8 boot-scan (trivial).
  Size S-M; a single lane. CROSS-REF: the interop buildout's B4
  acceptance perf gate (`docs/rust-interop/09-acceptance.md`) adopts B1-B4 as standing gates -- build once,
  serve both.

- **Type-chunk plumbing residual** (design:
  `docs/perf/ideal/type-chunk-plumbing.md`). Steps 0/1 + the version
  gate + consumer 2a are on main; guard-elision measured a NULL (the
  lattice + erlc already own the win -- CLIF identical facts on/off),
  so consumers 2b/2c are DEFERRED pending fresh evidence and the
  program may be redundant -- do NOT re-attempt without re-reading its
  run doc. The interp-side load-time specialization idea lives in
  CONTINGENT with its own null-risk note.

### The perf-parity ledger (residual levers; RE-ADJUDICATE before pickup)

The measured state of record is `docs/perf/status.md` (re-baselined at
the v0.7 cut: `docs/perf/runs/v0.7-cut-2026-07-11.md`). Bullets below
that cite older ratios inherit one standing caveat: RE-ADJUDICATE
against `status.md` + a fresh profile before picking any of them up --
several may already be closed or reshaped by later structural work
(e.g. the tailchain row now runs FASTER than OTP; any bullet citing it
as a wall is stale on that row).

- **[App-latency]** Meter-fix residuals: (a) switch attribution sampling from the standalone-aligned-node form to in-daemon `-eval`/cluster-rpc sampling into the live node; (b) an acceptance-tier N>1 WS-serving test so "0 errors at +S32" is CI-asserted, not just documented. See `docs/perf/experiments/meter-fix.md`.
- **[Substrate]** H6 general port-migration: migrating a process that
  OWNS a non-serving port (the serving socket-follow covers the serving
  case). Re-file as a lane only if a non-serving-port migration workload
  triggers it. See `docs/design/multi-scheduler-runtime.md`.
- **[Substrate]** ring / gen_server Gate-2 residual = the dispatch loop (`dreamvm-interp`, ADR-0018 dispatch-encoding/IR-count) + per-message `Term::copy_into` (`dreamvm-gc`/`-term`). Two follow-ups: per-slot `RwLock` reads are a real N>1 contention point (revisit with a multi-scheduler contention measurement); `Mailbox` remove-on-match is `VecDeque::remove(i)` = O(n) for a mid-queue match vs OTP's O(1) `erts_msgq_unlink_msg_set_save_first` (bites deep-prefix selective receive).
- **[GC]** Narrow the conservatively rooted X-register set only after an exact,
  independently verified liveness source exists. DREAM currently retains the
  full allocated X register file at ordinary slot-boundary collections, while
  OTP uses the instruction's live extent. An earlier resume-instruction
  approximation omitted roots and caused a use-after-free. See the root contract
  in `docs/crates/dreamvm-gc.md`.
- **[GC]** Dispatch lever (interpreter) structural gap: the dispatch `match` tax + genuine-move clones (`op_move`, `gc_bif2` owned args). Stable-Rust encoding/IR levers exhausted; per ADR 0018 the structural residual is the JIT (`dreamvm-jit-cranelift`). See `docs/perf/status.md`.
- **[Term]** Refc-binary B-2: offset-sharing byte-aligned sub-binaries (`binary:part`/`split_binary` still copy the slice; the match context is already `Arc<[u8]>`-ready). Perf follow-on, behind a bench. See `experiments/arc-b-refc-binaries.md`.
- **[Process]** Signal-ordering chunk 4-5 residual (optional): chunk 4 -- a criterion A/B re-confirmation of the message hot path (`dreamvm-process/benches/inbox_recv.rs`); chunk 5 -- optional `.beam`-fixture breadth for arrival-order edge cases. See `docs/design/signal-message-arrival-ordering.md`.
- **[Process]** Newly-spawned process scheduling-latency tail: load-dependent + architectural (bounded park intervals + the 3-hop async steal/migration handoff stacking under core oversubscription). Re-measure on a clean/CI host before investing; the bounded ms-scale tail may already be acceptable. See `docs/design/multi-scheduler-runtime.md` (proactive wakeup-other poking).
- **[Observability]** `system_information:load_report/0` crashes the boot-driver watchdog: `erl_parse:parse_term/1` on the ~158K-token dump ~14s vs OTP ~34ms (the Gate-2 dispatch wall on `erl_scan`/`erl_parse`). The gen_server `load_report/2` path works. Tracks the dispatch lever.
- **[File I/O]** Async file I/O off the scheduler thread (currently blocks). Trigger: profiler shows file I/O blocking a scheduler thread. (Long-running I/O inside the host task already offloads to the tokio blocking pool via the trap seam.)
- **[App/OTP]** KA-4 -- native `file_server_2` as the SOLE file front door: retire OTP's `kernel_sup` `{file_server, start_link, []}` boot child + the interp `dispatch_file_bif` whole-file intercept together (sub-flips KA-4a/KA-4b). No correctness gap today (the native host installs only when `file_server_2` is unbound); gated on the perf bar measuring the double-path cost. High risk / low value. See `ka3-ka4-native-file-front-door.md`.
- **[Compat-tree]** Dispatch-loop perf wall (whole compat-tool tier): rebar3, Elixir/iex, typer/dialyzer boot through the same interpreter dispatch path; the usability floor is met, remaining is the Gate-2 ratio (~4.4-6.4x wall, ~2.6-5x RSS). Lever: the dispatch `match` tax + move/store/construct clones (`op_move`, `put_list`, `put_tuple`); hot workload `erl_scan`/`erl_parse`. Re-adjudicate against `docs/perf/status.md` before pickup; implementation evidence lives in `docs/crates/dreamvm-interp.md`.
- **[Observability]** Finish trace-tool compatibility. Process-tracer delivery,
  trace sessions, `:dbg`, `:eprof`, and `fprof`'s tracer-process pipeline work
  and have OTP differential coverage. `recon_trace` is clean in the manual
  package probe, while `observer_cli` and `etop` still need maintained smoke
  coverage. Add the `trace_file_drv` linked-in driver used by
  `dbg:trace_port(file, ...)`, `fprof:apply/3`, and `mix profile.fprof`; the
  in-memory `fprof` path does not replace that OTP surface. `:lcnt` remains out
  because DREAM has no OTP-shaped locks to count.
- **[Cold-start]** Gleam DIV-2: `erl -noshell -eval` short-lived evals ~1.2s DREAM vs ~0.1s OTP (Gleam CLI spawns 20+/build for toolchain discovery). Root: DREAM's boot-script executor runs the full `no_dot_erlang.boot` (21 instrs) where OTP's ERTS runs it natively ~100ms. Not correctness; folds into the cold-start / dispatch-ratio arc. Owner: `docs/perf/`.
- **[Perf/JIT]** Custom near-host `JITMemoryProvider` to eliminate the cranelift relocation-overflow flake at the root. cranelift-jit 0.131's x86_64 backend panics via `unwrap()` in `compiled_blob::perform_relocations` when a PC-relative relocation cannot reach its target (JIT'd code and the host symbol land >2 GiB apart under ASLR). The default `SystemMemoryProvider` mmaps each function independently anywhere in user address space; under parallel load the bad-placement rate climbs enough to surface in the dialyzer PLT build. Current handling: `finalize_definitions` is wrapped in `catch_unwind` (the panic converts to `JitError::FinalizePanicked` and the affected function degrades to interpreter-only), and a `FinalizePanicked` POISONS the `JitCompiler` so every subsequent compile on that scheduler thread degrades to interpreter (cranelift is not panic-safe; the shared `JITModule` cannot be trusted after a mid-finalize panic). Sound, but a perf cliff: a single overflow permanently disables the JIT on that thread. The proper fix is a custom `JITMemoryProvider` that sites every JIT'd byte within PC-rel32 reach of the host BIF shims (single contiguous mmap region reserved near the host binary via `MAP_FIXED_NOREPLACE`). BLOCKED on cranelift 0.131: the `JITMemoryProvider` trait is public but its `allocate` method takes the private `JITMemoryKind` enum, so external implementations cannot name the parameter type (still private in 0.133.1 latest). Options: vendor a patched cranelift-jit that re-exports `JITMemoryKind`, fork + expose upstream, or wrap cranelift's own `ArenaMemoryProvider` (which lacks an address-hint API) behind a pre-probe-and-prime trick. Test signature: `dream_built_plt_matches_otp_analysis` no longer flakes under parallel load (3+ runs, no `FinalizePanicked`).
- **[Perf]** `compile_pattern/1` (Aho-Corasick, implemented) -- measure against the bar when the perf sweep runs.
- **[Perf-rig]** Dist-throughput large leg vs live C BEAM: run `scripts/perf-dist-throughput.sh` with `PAYLOAD_LARGE >= 65536` against a live peer to confirm the rig completes across the fragmentation boundary (wire-format already proven by `dist_fragmentation_wire_format.rs`).
- **[Perf-rig]** Phoenix-under-load rig (Class-1, `scripts/perf-phoenix-liveview-load.sh`, 4 modes) -- saturation +S curve RE-MEASURED 2026-07-05 (`runs/serving-scaleout-2026-07-05.md`); still owed on a quiet host: the pingpong/fanout/presence modes + the HAMT large-map + X-register-scale triggers. Design `docs/design/remaining-perf-rigs.md` §2 (MANDATORY `systemd-run MemoryMax` + bounded counts, dispatch cliff makes heavy runs a box-killer).
- **[Perf-rig]** Class-1 saturation is the dominant application-throughput gap. POST-FLIP (2026-07-05): serving now core-scales (1584 -> 7562 rt/s at +S4), but at MATCHED `+S` DREAM is still 15-29x slower than C BEAM (e.g. +S4 7562 vs 139961 rt/s) -- the dispatch cliff carries into throughput-bound app paths (synchronous `pingpong` passes ~1.0x, RTT-bound). Lever = the channel `handle_in` dispatch path (interpreter vs BeamAsm) = dispatch-encoding/IR-count + the JIT + mailbox/copy (the Gate-2 program). See `docs/perf/status.md`. (The old ~52-70x figure was the pre-flip steal-off floor and is superseded.)
- **[Perf-rig]** Class-1 fan-out residual is DISPATCH-bound not copy-bound (re-measured: fan-out+saturation moved ZERO after the large-binary copy fast path; payload is sub-64-B on-heap). Closing it needs the dispatch-encoding/IR-count + scheduler/mailbox lever. Follow-up: add a `--payload-size` knob to `ws-load-client` to exercise the share-eligible LARGE-payload fan-out shape (crate-source). Remaining measurement gaps (rig-extensions, not levers): headless-browser render, cross-node fan-out/presence measured single-node only.
- **[Multi-sched/R6]** io-strand / reader-starvation under heavy N>1: the io-reply migration-strand leg can lose a trailing `io:format` line. RE-ASSESS: the serving steal-on orphan (same cross-sched-under-migration family) was root-caused to a spurious `noproc` DOWN for a live migrated monitor target and fixed by the directory-authoritative monitor route; verify with a focused N>1 io-strand test whether that fix also closes this trailing-line drop, or whether it is a distinct io-reply-strand routing issue. `docs/perf/experiments/serving-multisched-stall.md`.

## 3. v0.8: erly-consumption (the forward map)

**CRITICAL discipline: all erly-side work happens in an isolated erly
git WORKTREE** (`git worktree add` off erly main), built + tested green
there, and merged to erly main ONLY when verified non-breaking --
dreamvm consumes erly, so a half-broken erly main breaks dreamvm
builds. After an erly merge, update + rebuild dreamvm against it. Push
erly FIRST when authorized.

- **[Erly-consume]** Net-new erly crates to consume, roughly in the
  order their consumers arrive (the code-host/crashdump tail may slide to
  v0.9): `erly-trace-events` + `erly-tracer-client` -> `dreamvm-trace`;
  `erly-dist-pool-tokio` (async multi-peer
  pool+reconnect+fan-out -> `dreamvm-node`, solves auto-reconnect +
  `DistInboxRouter`); `erly-process-info-tokio` +
  `erly-system-info-tokio` + `erly-persistent-term-tokio` +
  `erly-global-tokio` -> `dreamvm-host-runtime`; `erly-anchor-tokio`
  (peer cleanup-on-disconnect, tracing teardown);
  `erly-net-kernel-tokio` -> `dreamvm-node`; `erly-crashdump`
  (`emit_text` -> `erly-crashdump-encode` swap); `erly-code-host-core`
  -> `dreamvm-host-runtime` / new `dreamvm-bif-code-host`.
  The erly profiler crates are offline format analyzers, not live collector
  clients; DREAM's OTP profiler modules run directly on its trace and
  statistics surfaces.
- **[Erly-consume]** Erly-side roadmap to track: `erly-io-lib` broken intra-doc links fail erly's `doc` preflight (`write.rs:36`, pre-existing) -- fix next erly session; `erly-etf` is erly's leading 1.0 candidate (`dreamvm-etf`+`-distribution`+`-bif-erlang`+`-loader` depend -- clean the thin wrappers before Hyrum's Law); `erly-sys` is the last unfinished ADR-0008 oracle (`sys:get_state`/`replace_state`/`get_status` depend); pick up `erly-code-blocking`/`erly-port-info-blocking` triplets when erly ships them rather than reinventing the codec.
- **[Erly-consume]** NOT-to-consume guard (AMENDED 2026-07-11 for the
  interop): `erly-*-blocking` variants (DREAM is tokio);
  `erly-genserver-*`/`erly-supervisor-host-*` **for BEAM-process
  behavior** (would bypass the interp + break BEAM-compat -- OTP
  gen_server bytecode stays the implementation for BEAM processes) --
  BUT the cores ARE the v0.8 service tier for NATIVE Rust processes
  (`docs/rust-interop/01-tiers.md` Home 1, increment C1; wired onto
  `DreamSubstrateTx`, never intercepting BEAM code); `erly-erl-ast`/
  `-rewrite`/`-core-erlang`/`-spec*`/`-types*` (static-analysis; only
  if a JIT consumer triggers); `erly-cluster*` full surface
  (control-plane, DREAM is a participant); `erly-mnesia`/`-dets`/
  `-disk-log`/`-ets-snapshot` (offline file readers).
- **[Erly-frontier]** OTP-feature -> erly-crate routing map (route newly-surfaced OTP gaps here as worktree chunks): `:erpc`/`rpc:call/4` -> `erly-rpc-tokio`; dist small-msg RTT lever -> `erly-rpc-tokio`/`erly-erldist-tokio` (bound by async round-trip machinery not encode); `:fprof`/`:eprof`/`:msacc` -> respective erly crates; `erl_crash.dump` gen -> `erly-crashdump`; cluster ops -> `erly-cluster*`; `system_info`/`process_info`/`port_info`/`sys`/`net_kernel`/`global`/`persistent_term` cross-node -> respective `erly-*` crates; NodeSubstrate convergence -> `erly-node-substrate*`/`erly-supervisor*`/`erly-genserver*`/`erly-app-runtime*`; `erly_symbols::Pid` atomicity -> `erly-symbols`.
- **[Stdlib-coverage]** `net_kernel:dflag_unicode_io/1` -- ERLY-OWNED (route to `erly-net-kernel-tokio`) if a distribution consumer surfaces it.
- **[Perf-rig]** Dist small-msg throughput lever is ERLY-OWNED: small leg on the bar boundary (median ~1.45-1.47x, host-noise-dominated). DREAM-side per-message encode/copy measured + REJECTED (no movement); the 8-byte RTT is dominated by the async round-trip (oneshot channel-hop + `select!` loop + syscalls, p50 ~16us). Lever lives on the erly async RTT path; the wire-identical zero-copy `send_into`+reused-read-buffer cleanup is on erly branch `perf-dist-small-msg-zerocopy` (merge on efficiency merits, not as the small-msg fix). `docs/perf/status.md` §4.

## 4. v0.8: parity residual

- **[GC/IR]** Preserve and enforce BEAM heap-need checks. `allocate_heap`
  currently lowers to `Allocate` and drops its heap-need operand;
  `TestHeap` retains `heap_need`, but the interpreter records only the live
  X-register extent. Carry the requested words through the IR and make the
  collector ensure that capacity at the instruction boundary, with real
  allocation-pressure fixtures and OTP differential coverage. The current
  slot-boundary collector is not a substitute for this bytecode contract.
  See `docs/crates/dreamvm-ir.md` and `docs/crates/dreamvm-gc.md`.
- **[Crypto]** Finish the intentional `notsup` audit against the pinned OTP
  build. The optional OpenSSL backend now covers SRP-3/6/6a, X448, RSA X9.31
  signatures, DSS, Ed448, and the brainpool/binary-curve families. SRP has an
  OTP known-answer vector, public error-shape tests, and feature-specific
  `supports(public_keys)` coverage. It remains absent from the default build:
  OTP requires constant-time modular exponentiation over caller-supplied prime
  sizes, which the current Rust big-integer stack cannot provide. Revisit that
  boundary if a mature runtime-sized constant-time Rust backend appears. Audit
  each remaining intentional `notsup` before deciding it is parity-by-absence;
  SLH-DSA remains separately contingent on a stable safe backend.
- **[Crypto/CA-scheduling]** Move CA filesystem reads and certificate decoding
  out of the scheduler-thread path. The current dirty-BIF boundary cannot carry
  the selected VM's `CaCertsCache` into its worker: calling
  `with_current_cacerts` there would select the standalone thread-local cache.
  It also builds returned `Term` values in the worker instead of splitting the
  plain-data load from cache mutation and process-heap term construction. Add a
  boundary that can capture the VM-owned cache and decode owned
  `filename_all()` input, or implement a purpose-built trap with that split.
- **[Password/fairness]** Move bcrypt, Argon2, and scrypt-compatible hashing
  and verification off normal scheduler threads. Their upstream NIFs use dirty
  CPU scheduling, but DREAM's NIF-stub intercept currently invokes synchronous
  BIF wrappers. Route the intercept through the dirty-worker or trap boundary,
  then add a ticker-progress regression and output differential. While doing
  so, verify `Argon2.Base:hash_nif/10`: it currently calls both
  `hash_password_into` and `hash_password` for the same input and may perform
  the expensive hash twice. Reuse the raw output to build the PHC string only
  if the library permits byte-identical formatting.
- **[Port]** Complete non-Unix child-spawn option parity. Unix now matches the
  pinned OTP and Elixir for `{arg0, ...}`, `nouse_stdio` / `use_stdio: false`,
  and fd-level `stderr_to_stdout` merging. Other targets still need native
  argument-vector and child-handle wiring plus target-local differential tests.
  See `docs/crates/dreamvm-port.md`.
- **[Port/lifecycle]** Make explicit spawn-port close use one consistent
  descriptor lifecycle. OTP's Unix spawn driver closes the command and data
  descriptors; it does not promise to kill the child. DREAM currently kills a
  non-reading child during cleanup, while a reading port has moved the child
  and data pipe into its reader task, so `port_close/1` closes only the command
  pipe and a child that neither exits nor closes stdout can keep that task
  alive. Refactor ownership so close drops both port-side descriptors, then
  differential-test a child that survives command EOF.
- **[BIF-erlang]** `kernel:erl_debugger` deep-inspection substrate: core attach + line-breakpoint auto-hit/suspend/resume + `breakpoint/3` badkey taxonomy are shipped (`erl_debugger.rs`, `op_line_marker`). Two substrate-blocked pieces remain: (a) suspended-process register / stack inspection -- `stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`, `peek_xreg/3` need an xreg-saving stack-frame substrate DREAM does not keep; (b) `breakpoints/1,3` + `breakpoint/3`'s `{unsupported, Module}`/executable-line discrimination need a `+beam_debug_info` `debugger_flags` + executable-line table (DREAM drops it). See `dreamvm-bif-erlang/src/erl_debugger.rs` module doc.

## 5. TOP: acceptance-suite parallelism / developer velocity

The workspace half of this landed: `just preflight` now runs the workspace
test stage under `cargo-nextest` (parallel across cores, bounded by the
`.config/nextest.toml` slow-timeout; doctests still go through
`cargo test --doc`). `cargo-nextest` is a build prerequisite
(`cargo install cargo-nextest` / `cargo binstall cargo-nextest`; see
[AGENTS.md](../../AGENTS.md)).
The open half is the ACCEPTANCE suite, which still runs via the serial
`just acceptance` justfile recipe.

**Problem.** The acceptance suite is largely SEQUENTIAL and latency-bound
(daemon boots, OTP-oracle `erl` subprocesses, epmd/TLS handshakes, fixed
retry/backoff sleeps), and several diffs (the DETS oracle tests) are pinned
`--test-threads=1`. Observed 2026-07-03: a single core at ~20% through the
whole acceptance phase on a many-core box. Every integration validation pays
this wall-clock, so it compounds. This is a developer-velocity lever (not a
product gate), but it taxes every merge.

**Levers, cheapest first:**

1. **Parallelize the acceptance suite itself.** Most acceptance tests are
   independent daemon scenarios serialized only by RESOURCE COLLISION (fixed
   epmd ports, node names, TCP ports, tmp dirs, a shared OTP-oracle), NOT by
   inherent dependency. Give each test isolated ports + node-names + epmd
   instance + tmp dir so `cargo test` can fan them across cores. The
   `--test-threads=1` pin on the DETS/OTP-oracle diffs exists because they
   "flake under parallel cargo load"; that is a resource-isolation bug to
   fix, not an inherent serialization.
2. **Audit the `#[ignore]`d OTP-oracle-subprocess tests** (`just acceptance`
   runs them serially) for which can parallelize once (1) lands.

Owner: test-infra. Gate for any change: the differential/oracle tests must stay
deterministic under the new parallelism (isolation is the whole point; a flake
means isolation is incomplete).

## 6. Test-suite work

- **[BEAM-compat]** Add the `dreamvm-loader` differential oracle required by
  ADR 0008: generate a stable, reviewable projection of
  `beam_disasm:file/1` for curated real fixtures with the pinned OTP, then
  compare DREAM's `ModuleRepr` projection entry by entry. The loader currently
  has real-fixture, malformed-input, and fuzz coverage, but no dedicated OTP
  oracle or generator.
- **[BEAM-compat]** Differential-coverage fixtures for the perf-lane
  seams: real fixtures for ring send/receive, gen_server ping-pong,
  alias reply then demonitor, DOWN before alias reply, timeout
  zero/finite/infinity, signal-to-message conversion before AND after
  save-pointer advance, priority alias/message ordering, seq-trace
  token propagation.
- **[Observability]** Fixture-shape audit sweep for case-identity folding: OTP 29 erlc folds `case Call of V -> V end` into a tail call + known-fun invocations into direct calls; sweep other fixture-based tests using the case-identity trick to claim non-tail position (`erlang_runtime_bifs.rs` already uses arithmetic pins; the rest of the tree is unaudited).
- **[Test-infra]** Embedded-OTP subprocess diff tests flake under heavy parallel `cargo test` load (~379 MB cold-boot per subprocess exceeds the ~30s harness timeout -> empty DREAM output -> "all keys DREAM-missing"). Fix: serialize the subprocess-heavy diff tests (or raise timeout / speed embedded boot). Acceptance/liveview gate itself is green on a clean env; validate daemon/acceptance changes serialized, not under parallel load.
- **[Test-infra]** Daemon-spawn / OTP-oracle contention flakes (consolidated). ~20+ `#[ignore]`d tests that boot a real `dreamvm-cli daemon` or spawn a live OTP escript/erl oracle flake under parallel `cargo test --workspace` but pass deterministically in isolation -- INCLUDES the `ct_run_*_matches_c_beam_oracle` set (6 in `dreamvm-cli/tests/integration.rs`) and `dream_profiler_trace_diff` empty-stdout flakes (~10% even at `--test-threads=1`; a `dreamvm escript` boot/exit flush race, NOT a profiler-correctness bug). Run via `cargo test -- --ignored` / `just acceptance`. Proper fix: serialize OTP-oracle subprocess invocations (per-binary `--test-threads=1` or a `serial_test` mutex), or adaptive daemon-boot timeout under detected load. Periodically re-verify each gated test is a true contention flake, not a masked deterministic bug (the logger episode proved a gated "flake" masked a real N>1 `is_process_alive` crash).
- **[Test-infra]** loom concurrency harnesses -- DoD on every multi-scheduler substrate chunk (ADR 0014 / `multi-scheduler-runtime.md`): cross-scheduler MPSC inbox, work-stealing deque, `DistInboxRouter` sharding, `PortTable` notify race, `AsyncBifVmState` isolation, migration-FIFO flush. `SocketDeliveryRegistry` harness is the template.
- **[Test-infra]** Property differential oracle xtask (property module vs pinned OTP + DREAM); Rust proptest expansion to `dreamvm-interp` (load+call soundness), `dreamvm-ets` (match-spec purity), `dreamvm-gc` (reachability), `dreamvm-distribution` (ETF round-trip); add maintained `proper_statem`/`proper_fsm` package-level stateful coverage now that `erlang:trace/3` and higher-order `apply_fun` trap/resume are available.
- **[Test-infra]** erlfuzz as a STANDING differential fuzzer (string,
  2026-07-11): DREAM is the ideal erlfuzz consumer -- generate random
  Erlang programs, run both VMs, byte-compare; our oracle is
  literally "OTP on the same input." Wire as a bounded background
  soak (crash + divergence triage into FIX-NOW items); complements
  the proptest program above with whole-program coverage neither
  hand-written fixtures nor unit properties reach.
- **[Test-infra]** `two_sessions_with_different_patterns_each_receive_own_events` flaky under parallel exec (trace-registry global-state contention; passes isolated). Root fix: stop sharing `VmRegistries` across tests; workaround `--test-threads=1` for trace tests.
- **[BEAM-compat]** `dreamvm-cli/tests/support` migration (item 47, started). ~114 of ~120 files hand-roll `mise_otp_root()`/`dream_bin()`/`tempdir()` instead of the shared `tests/support/mod.rs` (which adds `normalize_escript_module_names`). Mechanical, low-risk-per-file; do opportunistically when touching a test file, NOT a bulk sweep.
- **[Test-infra]** Replace `dreamvm-cli/tests/support::tempdir`'s raw `PathBuf`
  return with a self-cleaning temporary-directory guard and migrate its callers.
  The current helper leaves every fixture tree behind unless each test removes
  it manually; subprocess-heavy runs accumulate copied executables quickly.
- **[Tooling/rebar3]** Turn the remaining manual rebar3 coverage into strict,
  maintained differentials. Compile plus green/failing eunit is already pinned
  by `dream_rebar3_compile_and_eunit_matches_otp`; archive startup, Common Test,
  release construction, cover, and xref also have lower-level regression
  coverage. The discovery sweep exercised `rebar3 new`, `ct`, `release`, cover,
  and xref successfully, but did not leave direct rebar3-level tests for those
  commands. Add bounded ignored tests for: exact `new` artifacts (including the
  git-author LICENSE field), `ct` pass/fail output and status, release artifacts
  plus boot, a PTY-driven interactive `shell`, and one locked online dependency
  fetch. Reuse the existing CT, systools, xref, and producer fixtures rather than
  create parallel miniature frameworks.
- **[Multi-sched]** Test suite runs at N=2 (`DEBUG_TEST_PIN=2`), never high-N; a bug that only manifests at 16/32 schedulers wouldn't be caught. Worth a periodic `+S {8,16,32}` sweep of the key suites.
- **[Multi-sched]** Flake-gate accumulation audit: periodically re-verify each `#[ignore]`d daemon-spawn/cluster test is a true contention flake, not a masked deterministic bug. Root fix = acceptance inter-test resource cleanup (under Test-infra).

- **Subprocess-differential wall-cap class audit (test suite).** Two
  differentials (code_reload, time_calendar_os) tripped their internal
  30-40s subprocess caps under full-workspace parallel sweeps
  (3-4x contention slowdown; both green isolated) and were
  right-sized individually with 10x-isolation headroom + scoped
  nextest overrides. The CLASS: audit every dreamvm-cli differential's
  internal `Duration::from_secs` caps against the contention factor,
  right-size wholesale (or extract the duplicated per-file
  run/run_bounded helpers into a shared contention-aware helper), so
  the sweep stops tripping them one at a time. Fourth family member
  found 2026-07-11: dream_net_kernel_start_diff (SLEEP-based races,
  300ms/1500ms, not caps -- the audit should cover sleep-race
  differentials too).

# v0.9 -- DREAM-only high-value + pre-1.0 polish

- **[Deployment/AOT]** BUILD-TIME AOT of the embedded stdlib + app
  `.beam` (steward-adjudicated direction, 2026-07-11): once Gate-2 A1
  (load-time module coverage over the code-index dispatch table)
  lands, add a `dreamvm build`-time producer that compiles the embedded
  corpus via `cranelift-object` into ordinary `.o` linked into the
  single binary, registering entries in the same dispatch slots at
  boot. Three-tier end state: build-time AOT (embedded+app) ->
  load-time compile (dynamic code) -> interpreter (cold/trace/deopt).
  Prerequisites all on the Gate-2 board: the slot table (A0),
  deterministic output keyed by (beam-hash, compiler-version,
  target). BONUS: object emission + system linking SIDESTEPS the
  cranelift-jit relocation-distance flake (the blocked
  JITMemoryProvider backlog item) for the AOT'd corpus. M-to-L after
  A1. Source->native-without-a-VM (the Lumen road) stays OUT:
  breaks hot-reload; BEAM-compat is non-negotiable.
  BOOT-COST ANATOMY (steward adjudication 2026-07-11): the payoff
  targets SHORT-LIVED invocations, not servers -- daemon boot is
  already ~7x FASTER than OTP, but the tooling/CLI persona (Gleam
  DIV-2: ~1.2s vs OTP ~0.1s per `erl -eval` spawn) is dominated by
  interpreted boot-script execution + per-module disasm/lower, which
  build-time AOT eliminates. AOT also MITIGATES A1's new
  load-time-compile cost (Cranelift is slower than BeamAsm's
  single-pass assembler). Binary size GROWS (native is 3-10x
  bytecode, and bytecode/IR stays for the deopt/trace tier):
  scope = AOT the BOOT SET first (~the modules the boot path
  touches), mmap the native section so unused code costs file size
  not RSS. SIDECAR-ARCHIVE SHAPE (steward exploration 2026-07-11):
  the AOT output need not link into the binary -- a loadable
  archive per (stdlib-version, target), dlopen'd at start into the
  same dispatch slots, makes version selection a RUNTIME flag. The
  high-value form is APP-CODE sidecars (`dreamvm build` emits a
  native archive next to the release; pairs with release-handling +
  the v0.8 [native] assembly), plus cheaper OTP-bump differentials
  (two archives, one VM). HONEST GATE: multi-OTP-version support is
  blocked by DREAM's BIF-semantics/opcode coupling to the pinned
  version (a per-version compat layer = a real program, currently a
  deliberate non-goal per no-silent-drift) -- AOT makes swapping
  FAST, not CORRECT; bytecode swapping via DREAM_OTP_ROOT already
  exists and is gated by the same validation coupling.
- **[Deployment]** WASM / embedded / unikernel deployment targets -- a Rust BEAM VM could target these in the beyond-BEAM era; parked, not declined.
- **[Stdlib]** Collapse the duplicated distribution serve step.
  `serve_on_demand_dist_step` in `dreamvm-cli/src/daemon_cmd.rs` repeats the
  accept, ordered outbound flush, peer poll, disconnect, node-pool update, and
  accept-join work in `run_until_signal`. Extract a shared
  `serve_dist_step(node, scheduler)` only with LiveView and multi-node Phoenix
  acceptance coverage that can detect ordering or lifecycle regressions in the
  daemon path.
- **[Substrate]** Boot-driver "retry on Drained" special-case accretion: the synchronous boot driver (`boot_executor`/`drive_until_exit`) answers "quiescent vs waiting on external IO/timers" with an ad-hoc, growing retry-on-`Drained` list (trap futures, sockets, ports, receive-timer); a unified "any process parked on an unresolved external condition -> not done" predicate is cleaner. Cleanliness-only (not a bug).
- **[Crate-org]** Finish the physical `dreamvm-sched` crate split after the
  native-process compile boundary establishes the right process-kernel and
  BEAM-engine ownership. The in-crate `Environment`, `SchedulerIo`, and
  run-loop decomposition has landed; do not repeat that
  work as a speculative `dreamvm-env` extraction before the dependency seam is
  known.
- **[Crate-org]** `dreamvm-etf` vs `erly-etf` overlap -- walk `dreamvm-etf` exports, decide per-symbol (upstream / DREAM-side / merge into `dreamvm-distribution`). Pre-1.0 cleanup pass when other distribution work touches it.
- **[Design-debt]** Build a dependency DAG before the next big substrate chunk (multi-scheduler gates K3 reduction / GC root-narrowing / signal MPSC / per-VM isolation; term-repr blocks `bs_*`; `apply_fun` external-fun trap unblocks telemetry-intercept removal) if sequencing becomes the bottleneck.
- **[Design-debt]** The outcome surface now keeps `Env` non-suspending,
  presents `Fiber` as the resumable Rust API, and treats `NativeOutcome` as an
  internal dispatch protocol. Remaining structural cleanup: split the
  `ProcessBifCtx` field sprawl and make the `try_intercept_*` dispatch tables
  declarative.
- **[Interp]** Replace the synchronous nested `apply_fun` recursion with an
  explicit continuation trampoline. The current path consumes the native Rust
  stack and caps nesting at 256 with a catchable `system_limit`; OTP-scale
  recursive closure chains should yield and resume like ordinary BEAM calls.
- **[Interp/design-debt]** Reassess the scheduling-policy generic surface before
  extending it. `LatencyPolicy` is the only production specialization and
  `GcStrategy` remains a marker, so either a second real scheduler policy must
  justify the abstraction or the interpreter should collapse it to the shape
  it actually uses.
- **[Interp/design-debt]** Continue splitting the 45k-line interpreter only at
  real ownership seams. Guards, maps, data, binary work, and runtime helpers
  have owners; call, receive, exception, trace, debugger, and scheduler-handoff
  logic still share live process state. Extracting a coherent process-execution
  kernel is useful; moving match arms between files is not.

# CONTINGENT -- fix-on-trigger (NARROWED: non-surprises only)

- **[Crypto]** SLH-DSA (FIPS 205; the 12 `slh_dsa_sha2_*`/`slh_dsa_shake_*`
  sets OTP 29 lists) -- EXTERNAL-DEP-BLOCKED. The optional OpenSSL lane closes
  the other exotic public-key families under ADR 0026/0027; the separate
  non-exotic `notsup` audit is tracked in the v0.8 parity residual above.
  NOT routed to C: `openssl` 0.10 exposes no safe SLH-DSA binding
  (raw unsafe `openssl-sys` EVP FFI refused for an alg nothing uses).
  Trigger: the pure-Rust `slh-dsa` crate's stable release (currently
  `0.2.0-rc.5` -- exactly where `ml-dsa` sat before its stable `0.1.1`),
  same rule that shipped ML-DSA; pure-Rust, default build. Ed25519ph =
  parity-by-absence (OTP exposes no prehashed-EdDSA path); scrypt +
  PKCS#12 = parity-by-absence (OTP 29 exports neither).

- **[Perf/JIT]** Dispatch-slot table as a UNIVERSAL INSTRUMENTATION
  POINT (string from the Gate-2 design, 2026-07-11): once A0's
  per-MFA slots exist, slot-swapping gives call-count profiling,
  hot-code detection for tiering, and match-spec TRACING via a
  tracing trampoline -- zero cost when off, potentially deleting the
  trace-gate checks from the hot dispatch path. BEAM-precedented
  (OTP export-entry trace stubs). Trigger: A0 lands; then measure
  the trace-gate share before building.
- **[Term/GC]** Region TYPE-SUMMARIES generalizing `saw_boxed`
  (string from the GC micro-leads): a few summary bits per region
  (has_pids/has_refs/pure-data) could turn message-copy of
  pure-immediate+cons structures into an arena blit (skip
  classify-per-word; the COPY is irreducible per arc-A, its per-word
  cost is not). Trigger: the term-model program's msgcopy increment;
  measure the pure-data share of real gen_server traffic first.
- **[Concurrency]** Audit remaining hot-path RwLock READS against
  the proven house patterns (the Miri-clean append-only segment
  store from the atom registry; the export-cache seqlock; arc_swap
  module snapshots). One sweep, promote per profile evidence.
- **[Perf/interp]** Load-time IR specialization from Type-chunk
  facts (interpreter-side): HONEST-NULL-RISK -- the JIT consumers
  measured null because erlc+lattice already own the win, and that
  may transfer; the unmeasured case is INTERP-dominated macro code
  (erl_scan/erl_parse). Cheap probe first: count interp type-test
  executions provable by facts on a mix-compile run; build nothing
  without a >=2% ceiling.
- **[Cold-start]** BOOT SNAPSHOT / image restore (lateral string,
  2026-07-11; steward-upgraded same day): serialize the post-boot VM
  state at build time and mmap-restore at start (JVM-CRaC / unexec
  class). DREAM is unusually well-placed: single binary,
  deterministic boot, CONTIGUOUS arena heaps. TWO personas: (a)
  tooling spawns to single-digit ms (beyond the AOT boot-set win) --
  the "builds are faster on DREAM" wedge; (b) SERVERLESS/UNIKERNEL
  -- ms-class cold start is THE FaaS metric and why BEAM is absent
  there; a Firecracker-shaped snapshot (or the snapshot AS the
  unikernel appliance image -- no fs dependency exists) is a
  differentiated entry, interlocking with the v0.9 WASM/embedded/
  unikernel deployment entry. KEY STRUCTURAL ADVANTAGE: BEAM apps
  are idiomatically snapshot-TOLERANT -- supervision trees +
  reconnect-on-crash ARE the external-state fixup mechanism (kill
  the port/socket holders at restore, let supervision reconnect);
  time needs one rebase via the time-warp machinery. The fixup
  problem CRaC bolts on per-framework falls out of BEAM semantics.
  Sequence AFTER the AOT boot-set increment. Trigger: AOT lands +
  either persona demands more.
- **[Cold-start]** Compiled-eval cache: `erl -eval "EXPR"` tooling
  spawns evaluate the SAME expression per invocation and pay the
  erl_eval ~33x double-interp tax each time; an on-disk
  compile-once cache keyed by (expr hash, DREAM version) makes it
  compile-once-run-many ACROSS process spawns. Small, self-
  contained, tooling-persona. Trigger: the tooling persona work
  (Gleam DIV-2) resumes.
- **[Interop/WASM]** The v0.9 WASM deployment tier doubles as the
  SANDBOXED NIF tier the v0.8 interop trust model names (full-trust
  native + WASM for untrusted) -- one design, two consumers;
  cross-ref when either side activates.
- **[Multi-OTP]** BACKWARD multi-version support (steward direction,
  2026-07-11): post-1.0, DREAM may support running the stdlib of the
  PREVIOUS major(s) it was pre-validated against, selected at start
  (sidecar archives) -- mirroring OTP's own two-majors-back loader
  policy. NOT promised pre-1.0 (the validation matrix cost is real;
  the single-pin discipline serves us). POSTURE ADOPTED NOW so it is
  never foreclosed, at ~zero cost: (1) ADDITIVE LOADER -- never
  delete opcode support at an OTP bump; (2) the version-trust-gate
  pattern (the landed Type-chunk gate is the template): version-
  sensitive surfaces declare known versions and degrade safely;
  (3) sidecar archives carry (otp_version, elixir_version,
  validation stamp) metadata from day one; (4) the pin stays
  injectable (mise + DREAM_OTP_ROOT, already true). LIABILITY LIST:
  every native intercept mirroring a specific OTP module's INTERNALS
  (file front door, boot-script executor, pg host shapes) is a
  per-version compat cost -- one more reason for the standing
  "intercept fewer things" rule. BIF discipline at bump time:
  mirror OTP's own backward-compat window (old-code-on-new-emulator
  is what hot-upgrade IS). Trigger to build: a real operator need
  for N-1 stdlib selection.

Only the four keep-categories (see Classification): (a) OTP-29-also-lacks =
parity-match `notsup`; (b) external-dep-blocked; (c) genuinely non-OTP-parity;
(d) dormant "could-be-faster" perf levers. Plus acceptable NON-functional
divergences (OTP itself non-portable / VM-internal values, degenerate races,
ops/packaging tooling). Anything "OTP succeeds, DREAM notsup/badarg/stub"
is a fix-now bug under the standing parity bar, never a CONTINGENT entry.

- **[Term]** Narrow-`Term` N4 (bignum/float boxing perf guard, ADR 0013) -- gate on the perf bar and re-read ADR 0013 before changing the representation.
- **[Term]** `erts_debug:flat_size/1` large-map (>32-key): atom-keyed HAMT geometry is non-reproducible (OTP hashes the raw tagged Eterm = an atom-table index, which differs from DREAM's). Returns a faithful flatmap-shaped lower-bound; documented limitation in `erts_debug.rs`. If a consumer ever needs closer values, OTP's own `HASHMAP_ESTIMATED_HEAP_SIZE` (~3.8*N) is the approximation; value-typed-key maps ARE reproducible but only via a ~500-line `make_internal_hash` port -- disproportionate for a debug BIF.
- **[Dist]** `erts_link_dist_insert` failure window: OTP sends `link_exit_noconnection` if the dist-link insert fails on a mid-spawn disconnect; DREAM's `dist_links.insert` cannot fail. Degenerate race, note-only.
- **[GC]** Per-BIF allocation budget: OTP-faithful as-is -- a single mega-allocating BIF (`lists:seq/2`) is not interrupted, mirroring OTP where the BIF's own `HAlloc` is the only in-BIF GC point. An additive-beyond-OTP single-tenant-resilience feature; promote only with a real driver. See `reduction-cost-model.md`.
- **[BIF-erlang]** `phash2` for Resources (DREAM-additive; stable zero hash preserved) -- promote when a consumer observes a collision gap.
- **[Observability]** `system_info(info)` text dump -- OTP's ~1 MB crashdump-style `=memory` + per-allocator `alloc_util`/`alloc_util` block/carrier breakdown (`erl_bif_info.c` `am_info` -> `info` binary). BLOCKED on substrate DREAM does not have: the ERTS `alloc_util` allocator framework (`mbcs`/`sbcs` carriers, per-instance block/carrier size counters). DREAM allocates via Rust's global allocator with no per-allocator carrier accounting, so the numeric memory breakdown cannot be reproduced faithfully -- and a partial/fabricated diagnostic dump is worse than an honest `badarg` (an explicit anti-pattern). Kept honest-`badarg`, red-guard-tested (`runtime_system_info.rs::info_dump_remains_badarg`). Its sibling text dumps `system_info(loaded)` + `system_info(dist)` ARE landed (their underlying data is reachable). Trigger: DREAM grows an `alloc_util`-shaped allocator instrumentation layer. Handler: `dreamvm-interp/src/dispatch/runtime_system_info.rs`.
- **[Stdlib]** json atom-keyed map encode order follows DREAM's term order, not OTP's non-portable atom-table-index order (pinned `known_divergence`; binary- and integer-keyed maps match byte-for-byte). Promote per consumer.
- **[Stdlib]** `maps:filter/2` iterator arg -- native fast paths for `map/2`/`filter/2`/`fold/3`/`foreach/2`/`filtermap/2` were dropped (auto-load through `maps.beam` works). Promote when the perf bar measures it.
- **[Packaging]** Write `OTP_VERSION` and the standard OTP root layout for
  release tooling such as Mix, kerl, mise, and asdf.
- **[Stdlib]** Native coverage COLLECTION (OTP 27+ `code:get_coverage`/`set_coverage_mode` + per-line counters): the `executable_line`/`debug_line` opcodes load + run but bump no counter. The `cover` module reports correctly via the form-patch fallback (so `mix test --cover` / rebar3 cover have no app-facing gap) and the BIF surface byte-matches the oracle -- the missing piece is the native counter substrate. Becomes a fix-now parity bug if the native `code:get_coverage` path is ever observably wrong for real tooling.
- **[Stdlib-datastruct]** `rand:` handler-map closures + `max` key: the handler map omits the `next`/`uniform`/`uniform_n`/`jump` fun values (cannot mint callable funs from the BIF surface) + adds a `max` key to the 58-bit algs. Data fields match; unrepresentable until the BIF surface can mint fun values. The seeded-reproducibility spine is faithful.
- **[App/OTP]** `global:trans`-serialised concurrent multi-app takeover races: a rolling upgrade across 3 nodes + net partition + heal needs cluster-wide `global:trans` serialisation. A future `global`-host (C10) conformance item, not a NodeSubstrate seam gap. See `release-handling-and-dist-applications.md`.
- **[pg]** Formalized dist-acceptor-wire oracle for the native `PgHost` dist acceptor (Z3 scope boundary, `dreamvm-bif-pg.md:209-213`), deferred behind C5 (TLS dist) + D3 (canary/rollback). Real cross-node pg wire behaviour is already covered without it, and the native `PgHostBifDispatch` is deliberately unwired (wiring would shadow working `pg.beam`). Promote only if the native substrate path is revived; else retire with it.
- **[mnesia/test-env]** `mnesia_dist` env-specific loopback-heal TEST blocker (NOT a parity gap): `two_node_mnesia_add_table_copy_set_master_partition_matching_otp` (`mnesia_dist`, `#[ignore]`d) times out at the kill9->restart->rejoin HEAL on this box's partially-capable loopback. Scoped narrowly to the kill9/restart/rejoin path: every non-heal 2-node shape (cluster form, replicated placement, `add_table_copy`, and -- NEW -- `mnesia_frag` `node_pool` multi-node fragment distribution via `two_node_mnesia_frag_distributes_matching_otp`) forms + differentials green on this box. Fix-on-trigger: investigate loopback epmd-pinned-rejoin timing or tighten the self-skip. `docs/design/mnesia.md`.
- **[Compat tools]** Complete the standard install layout, including the
  `erts-<version>` shim directory, `erl_call`, `heart`, `run_erl`, and
  `to_erl`. Add mise/asdf integration after the installed layout is stable.
  The remaining erlexec `+`-flag arity differences do not affect shell
  selection or VM flag parsing; extend the table when a real launcher needs
  one of those forms.
- **[Common Test]** Add differentials for distributed `ct_peer`/`ct_master`
  suites, hooks, cover, event handlers, the non-standard shell/vts modes, and
  large-suite soak. The ordinary single-node runner, runtime suite compilation,
  callbacks, configuration, skips, logs, and exit status are already covered.
- **[Compat-tree]** VM flag wiring from `vm.args`: `+Bd`/`+Bi`/`+Bc` (break mode), `+K`, `+M*` -- accepted + logged, explicitly not wired (break mode needs a SIGINT handler install at daemon startup, observable only via a live pty; do not destabilise the v0.5 handler).
- **[Observability]** `prim_tty:wcswidth/1` arg-shape (NIF-surface sweep residual): OTP's C NIF takes a binary of 4-byte-LE wchar_t; DREAM takes a codepoint-integer list. Off all boot paths (internal uses go through wcwidth); fixing it would break DREAM's own callers -- coordinate if ever wired.
- **[OOM]** `std::alloc::set_alloc_error_hook` (`oom-hook` infra in place) -- stabilise when Rust `alloc_error_hook` (#51245) ships stable.
- **[Crate-org]** `dreamvm-oracle-format` leaf split -- split the `dreamvm-test` committed-TOML oracle parser/assert core (`load_oracle`/`parse_term_notation`/`assert_matches_oracle`/`CallResult`) into a tiny leaf crate so out-of-tree consumers don't drag the full fixture set. Promote when the first out-of-tree consumer exists. `docs/crates/dreamvm-test.md`.
- **[Crate-org]** `dreamvm-types` (84-line scope doc) -> `tier2-prep` branch, remove from `main`, re-pull when the perf bar triggers JIT Tier 2. Needs an ADR.
- **[Perf/JIT]** JIT y_stack model port -- only if the JIT grows cross-catch unwinding.
- **[Perf]** IR instruction-count lever (Move elim / operand pre-resolution) -- ASSESSED, NO SAFE WORK (ADR 0018): erlc's SSA pipeline pre-coalesces (full-corpus scan found 0 safe moves; locked as regression test `safe_move_elimination_opportunities_are_zero_on_the_real_corpus`); operand pre-resolution already exploited. Reactivates only if a loader/erlc change makes the regression test go non-zero. `docs/crates/dreamvm-ir.md`.
- **[Perf]** Interpreter dispatch encoding axis -- CLOSED, do NOT re-attempt: superinstruction fusion cut fib dispatch-count 9.1% but REGRESSED wall-clock +8..19.5% (codegen fragility); switch->threaded dispatch NO-GO (nightly-only, compiler-crash, ~1.4-1.8x slower). Guard only. `docs/crates/dreamvm-interp.md` + `docs/design/threaded-dispatch-feasibility.md`.
- **[Perf]** X-register file scale -- DE-TRIGGERED on memory (per-proc RSS ~4.0 kB, ~1.7x C BEAM, below the 32 kB floor; `docs/perf/status.md`). Heavier levers stay AVAILABLE (scheduler-shared X-reg array save/restored at park/resume, OTP's `x_reg_array`; narrow-`Term` NaN-boxing) but the trigger is now the spawn-TIME axis (ring), not memory.
- **[Perf/ETS]** CATree ETS backend (trigger: concurrent ETS contention under multi-scheduler); `decentralized_counters` for ETS (trigger: counter contention).
- **[Perf/atom]** Lock-free atom-table read path (hazard-pointer). Trigger: atom-intern throughput in profiles.
- **[Atom/accounting]** Route VM-created fixed atoms through VM admission. `Term::atom` and fixed-name helpers can intern directly into the process registry, bypassing the VM-local `AtomTable`; those names are absent from `system_info(atom_count)` and do not consume its configured `+t` limit even though they occupy immediate atom indices. The fix needs an explicit VM atom handle at higher-layer construction sites without adding a process-global current-VM fallback to `dreamvm-term`.
- **[Atom/multi-VM]** Bound process-registry growth for hosts that repeatedly create short-lived VMs with disjoint atom sets. Canonical immediate indices are intentionally process-wide and append-only, so dropping a VM releases its admission table but not its names. Before advertising indefinite ephemeral-VM churn, define a host admission/envelope policy and observable aggregate usage; index recycling would invalidate immediate terms and is not the answer.
- **[Perf/TLS]** TLS session resumption -- correctness-acceptable; trigger: high-connection-rate deployment.
- **[Perf/sched]** Acceptor-pool single-mutex scale-out (Phase 6.2 fixed the deadlock). Trigger: load characterisation. Per-pool GC variation -- trigger: pool-policy diversity in scheduler design.
- **[Perf/unsafe]** `unsafe-gc` arena, `unsafe-threaded-dispatch`, `unsafe-mailbox-linked-list` -- ADR 0009: feature-gated, default off, criterion evidence >=20% on a realistic workload.
- **[Perf/load]** Streaming/mmap `.beam` load path (trigger: load time in benchmarks); `SelectVal Box<[...]>` vs Vec (trigger: criterion data).
- **[Single-binary]** Tiny executable-wrapper fallback for filesystems without
  symlink support (the `dreamvm link` alternative). Implement when a target
  filesystem requires it.
- **[Perf/dialyzer]** DT-6 full-PLT perf: erts PLT build ~525x C BEAM on the interpreter -- rides the dispatch lever, not a dialyzer-specific fix.
- **[Design-debt]** Per-surface key parity (process_info/statistics/port_info/system_info) re-verifies on every OTP bump (`bif-gap-sweep` catches new MFAs but not new keys). Checklist `docs/process/otp-bump-procedure.md`. Trigger: OTP bump.
- **[Multi-tenant]** Multi-tenant primitives (per-tenant atom partitioning, ETS quotas, reduction budgets, sandbox, audit log) -- CONTINGENT (trigger: a multi-tenant deployment target; re-pulled from external sources then). Design is single-tenant-FIRST.
- **[Network]** `gen_sctp:*` -- CONTINGENT parity-match: the mise-pinned OTP 29 itself returns `{error,eprotonosupport}` for `gen_sctp:open()` (no SCTP in the build/kernel), so DREAM matching `notsup` IS parity, not a surprise. Ensure DREAM returns the SAME error shape (`{error,eprotonosupport}`). Becomes a fix-now parity item only if the reference OTP ever ships SCTP.
- **[Resilience]** Adversarial bytecode hardening (single-tenant resilience) -- CONTINGENT (trigger: production loading bytecode from non-trusted sources). Multi-tenant isolation is out; basic resilience against a misbehaving `.beam` is not (`resilience.md`).
- **[GUI]** wxErlang GUI bindings -- CONTINGENT on a product consumer and a deliberate wx binding/runtime integration design. They are not implemented today. This is a missing frontend capability, not a VM constraint; Rust applications may compose a separate GUI without wxErlang.

# NORTHSTAR -- erly-NodeSubstrate convergence (1.x / 2.0)

- **[North-star]** Pure-Rust single-binary DREAM = erly's OTP-service hosts (on the `NodeSubstrate` seam) + DREAM's VM substrate. ADR 0011, `docs/stewardship/erly-boundary.md`, `docs/crates/dreamvm-node-substrate.md`.
- **[Cluster-2PC]** Live driver wiring for `dreamvm-code-server-cluster` (DREAM-beyond-BEAM; standard OTP has no cluster-wide atomic reload -- it does per-node `code:load_file` + the `sync_nodes` barrier, which IS OTP parity and is covered by the v0.7 `[Hot-upgrade]` entry's `release_handler` consumption). The pure `ClusterReload` 2PC state machine shipped (v0.5 D2/D3); the live 3-node driver that runs it over `DreamNode` did not. Four pieces, named in `crates/dreamvm-code-server-cluster/tests/rolling_upgrade_2pc.rs:41-48` + `docs/crates/dreamvm-code-server-cluster.md` Deferred section: (1) register a process under `CODE_SERVER_CLUSTER_NAME` on each node's `ProcessTable` at boot so `DreamNode::broadcast` has a delivery target; (2) pre-load the candidate module's v1 on every node's `CodeServer` before the 2PC submit; (3) route inbound REG_SENDs addressed to `CODE_SERVER_CLUSTER_NAME` out of the `DistInbox` drain (`apply_events_to_table`) into `ClusterReload::on_message` (the drain currently delivers to process mailboxes only, not to a Rust state-machine callback) and execute the emitted `ClusterReloadAction`s (`Broadcast` -> dist broadcast, `Commit` -> lower staged `ModuleRepr` to IR + `CodeServer::load_module`, `Rollback` -> drop staged); (4) a query RPC for "which version does node X run?" (either a `dreamvm-cli daemon` diagnostic RPC or a shared `Arc<RwLock<CodeServer>>`, the latter incompatible with the OS-process daemon shape). Pinned by `rolling_upgrade_live_cluster` (`#[ignore]`d, body is `unimplemented!()`); the two sibling tests `three_node_2pc_happy_path_all_nodes_commit_atomically` + `three_node_2pc_prepare_failure_aborts_all_nodes` prove the same protocol end-to-end with a constructed participant and a real `CodeServer` and run today.

# OUT -- permanent non-goals

- **[Stdlib]** Map iteration order in `~p`/`maps:to_list`/`maps:keys` -- no portable oracle (small flatmaps sort by `erts_cmp_flatmap_keys` = atom-table index; large maps walk HAMT hash order for every key type). DREAM's stable term-sorted order is acceptable; test oracles must normalise atom-keyed small maps + all >32 maps. Do-not-chase; detail belongs in the crate/design doc.
- **[Stdlib]** ETS `set`/`bag` iteration order -- same class; OTP documents `set` order as undefined and matching `erl_db_hash.c`'s bucket layout is a costume. Surfaces via `digraph` vertex/edge order (topsort validated as a partial order, not an exact list); `sofs` + every `digraph` algorithm result is byte-identical (`dream_digraph_sofs_diff` normalises). Do-not-chase.
- **[Telemetry]** DREAM-specific OpenTelemetry stack -- handlers fire per BEAM contract; new DREAM-shaped surfaces are out.
- **[NIF]** C NIF ABI compatibility -- curated Rust reimplementation is the strategy (ADR 0025).
- **[Scope]** Reimplementing every OTP module from scratch -- DREAM consumes OTP `.beam` where possible; native fast paths only where measured.
- **[VM-ext]** `mFn:M:F/A` proprietary VM extension hooks.

# Reference -- recurring research leads + standing methodology

- **[Standing-sweep]** Keep the DREAM-notsup-but-standard-OTP-succeeds
  count at ZERO (the no-surprises bar is RUNTIME success, not just BIF
  surface presence). `cargo xtask bif-gap-sweep` (interp-aware via
  `INTERP_DISPATCH_BIFS`; the sole surface residual
  `wxe_util:queue_cmd/16` is out-of-domain wx-GUI). Re-run on every
  OTP bump (update `INTERP_DISPATCH_BIFS` if an intercept changes) +
  per-surface key parity (`process_info`/`statistics`/`port_info`/
  `system_info`) per `docs/process/otp-bump-procedure.md`.
- **[Research-lead]** Standing research threads. Pick one when `plan.md`, its
  up-next work, and the concrete backlog are thin:
  - stdlib coverage against the pinned OTP `erts/preloaded`, `stdlib`, and
    `kernel` modules;
  - the tooling first-day flow: `mix new`, `deps.get`, `iex`, `test`, and
    `release`;
  - observability smoke with `observer_cli`, `dbg`, `recon`, and `fprof`;
  - Phoenix acceptance for raw Channels, Postgres/Ecto, Presence churn, and
    file-backed reload;
  - an OTP-version-bump dry run;
  - performance workload measurement under `docs/perf/`;
  - cluster operations: rolling release, partition and heal, application drain,
    and dynamic membership (`docs/process/cluster-ops-smoke-plan.md`);
  - direct rebar3 regressions for `new`, Common Test, release construction,
    interactive `shell`, and online dependencies;
  - Dialyzer and Typer on representative project PLTs;
  - distributed and hooked Common Test suites through `ct_run`;
  - sustained Phoenix soak and structured reporting. The current VM-core,
    distribution, and callback-heavy GC rigs are documented in
    `docs/process/stress-soak-plan.md`;
  - a pre-1.0 migration-documentation smoke test.
- **[Standing]** Erly drift watch: `../erly` changes under us; accommodate minimally DREAM-side, route genuine erly concerns to the erly workspace.
