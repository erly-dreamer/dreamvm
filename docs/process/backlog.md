# DREAM backlog

The durable v0.8-and-beyond queue. The rolling plan -- *Now* plus the
immediately-next item -- lives in `plan.md`; this doc holds everything queued
behind it. Forward-looking only: no tombstones, no "done"/"CLOSED" records --
git history + the design/ADR docs carry the past (the milestone arc lives in
`docs/design/02-roadmap.md`; current release state in `docs/perf/status.md`).

This queue holds: the v0.8 work (the Rust<->BEAM interop buildout --
design authoritative at `docs/rust-interop/` -- plus the v0.8-parallel
perf-parity completion, the erly-consumption forward map, and ALL
test-suite work), the v0.9 DREAM-only + pre-1.0-polish work, the
trigger-gated CONTINGENT items (narrowed to non-surprises -- see the
Classification), and the permanent OUT-of-scope record. The BEAM-compat
parity backlog proper is empty -- a NEW divergence surfaced by
differential testing is a bug to fix now, not a queued item.

> **RULE -- delete-on-completion (no tombstones).** When a chunk
> LANDS, its backlog entry is **REMOVED** from this file. The durable
> record is the git commit plus the design / scope / crate doc -- never
> a "-> LANDED" / "DONE" / "CLOSED" / "RESOLVED" / "(done)" marker left
> in place here. Marking an entry done instead of deleting it is a
> process error; this file is forward-looking only and carries no
> history. A forward entry MAY name a landed prerequisite when it
> genuinely sharpens the remaining work (e.g. "build X on the now-landed
> Y seam"), but a past-tense done-record is not a forward entry.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
  This doc carries a one-line pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*;
  this doc is decided-not-done only.
- **Out of scope** items are named explicitly so a cold reader
  sees what we declined.

**Grooming** rides chunk boundaries: close done (delete the entry
per the rule above), reclassify stale, promote ripe. This doc is
forward-looking; tombstones belong in git.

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
  (a) the interop buildout -- design authoritative at
  `docs/rust-interop/`, executed per its `10-increments.md`;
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
  behaviour (multi-tenant primitives, single-tenant adversarial-bytecode
  hardening, atom-GC -- OTP does not do these either); (d) DORMANT perf levers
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
  scratch, wxErlang (headless-only), proprietary `mFn` VM hooks. NB multi-tenant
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

The standing bar carries forward from v0.7: **no
`notsup`/`badarg`/stub/wrong-output anywhere a standard / mise-pinned
OTP 29 build SUCCEEDS** (`cargo xtask bif-gap-sweep` holds at zero;
re-run on any OTP bump -- see Reference). v0.8's own bar is the
one-sentence acceptance test in `docs/rust-interop/09-acceptance.md`.

## 1. The interop buildout (the milestone spine)

**The design is COMPLETE, ratified (ADR 0029), and authoritative at
`docs/rust-interop/` (17 docs, 2026-07-11):** vision + design law
(`00`), the four process homes + the two-home rule (`01`), the codec +
borrow law (`02`/`03`), messaging + `recv_refs` selective receive +
kernel events (`04`), lifecycle + mobility + the P2 close (`05`), the
import ladder (`06`), assembly + `dreamvm build` (`07`), observability
(`08`), the Tokenboard acceptance test (`09`), the comparative
onboarding docs (`11`/`12`), the lint ladder (`13`), embedded mode
(`14`), open questions with triggers (`open-questions.md`). Execution
order, sizes, and dependencies live in **`10-increments.md`** -- the
linear list, in order:

1. **Phase A -- substrate closes:** A0 `dream:*` -> `dreamvm:*`
   namespace rename; A1 P2 exit-to-peers (CP, small,
   design verified to file:line); A2 dirty-cancel narrowing
   (poll-once-before-drop + the OTP I/O-BIF-interrupt source check);
   A3 R1 alias widening; A4 R2 bounded ingress; A5 AwaitMailbox
   implementation (CP -- the one new VM seam); A6 timer access (CP);
   A7 R3 drive instrumentation.
2. **Phase B -- codec + Env:** B1 `TermRef` + `Decode`/`DecodeRef` +
   the borrow law (CP); B2 codec coverage -- containers (demo-blocking)
   + bignum targets + `IoData` + encode-cost legibility (CP); B3
   typestate `Env` + `NativeOutcome` reclassified internal; B4 the
   perf regression net (PG-* gates); B5 the `dreamvm-test` facade
   (early, dogfooded; Peer multi-node API with its first cross-node
   consumer); B6 term services (`OwnedTerm: Ord` universal order,
   phash2, encode options, iovec output).
3. **Phase C -- messaging + service + imports:** C1 erly-core wiring
   (CP; + `handle_continue` extension + the auto_shutdown /
   dynamic-children verify-debts); C2 `Delivery`/`From`/`Request`/
   `recv_refs` (CP); C3 `eval` + `Node` handle + the eval bench (CP);
   C4 typed imports + boot/reload validation (CP); C5 R6 +
   `#[import(inline)]`; C6 coverage wraps (persistent_term, ETS, fun
   apply, register/whereis, process flags, group-leader-routed Logger
   bridge, distribution wraps incl. remote native spawn, seq_trace
   carry, `#[app_env]`, IntoDest global/via); C7 kernel events as
   Delivery (signals / node topology / pg membership in the receive
   loop).
4. **Phase D -- tiers** (every spec carries the init handshake): D1
   async (CP); D2 thread (bounded pool + ceiling); D3 fiber
   (EXPERIMENTAL stability, sequenced last, non-gating for
   acceptance).
5. **Phase E -- assembly + observability + acceptance:** E1
   `dream.build.toml` + `dreamvm build` (CP); E2 Tier-0 registry
   formalization; E3 observability surfaces (+ E3b the dreamvm:*
   surface inventory + stability-tier enforcement); E4
   `mix dream.build` sugar; E5 Tokenboard + the port guide + the
   acceptance run (CP); E6 the lint pack (DVM-L0xx, `13-lints.md`);
   E7 embedded mode (`Dream::start`, `14-embedding.md`).
6. **Phase F -- stretch (v0.8/v0.9 boundary):** F1 hibernation +
   handoff (opt-in mobility with epoch-fenced durable writes --
   `docs/rust-interop/05-lifecycle.md`; non-gating); F2 native memory
   budgets (the `max_heap_size` analog over the counting-allocator
   instrumentation).

Five ADRs cut WITH their increments (architecture, selective receive,
exit-interrupt narrowing, assembly+trust, fiber tier) -- listed in
`10-increments.md`.

**After the increment spine (owner directive, 2026-07-12):** the arc
continues through (a) Phase F, (b) working DOWN
`docs/rust-interop/known-issues.md` (the live register every lane
exit-sweep feeds), and (c) the interop quality-of-life pass. QoL
CANDIDATES (unstarted; add here as they occur -- the owner asked that
these be documented as thought of):

- A runnable `examples/` tree: the 11/12 coming-from guides' code as
  COMPILED examples (guides that drift from the compiler are worse
  than none; the 05 shutdown-example drift already bit once).
- A native-crate starter template (cargo-generate or a `dreamvm new
  --native` subcommand) built from the `dreamvm build --eject` shape:
  manifest + lib skeleton + a Request protocol + a dreamvm-test test.
- `dreamvm lint` in `just gate`/CI for the workspace's own native
  crates (the lint pack exists; the gate does not run it yet).
- An error-message quality pass over ConvError/decode failures (field
  path + expected-vs-got shape in every decode error; authors debug
  protocols through these strings).
- The 12-coming-from-erlang build_info match-shape snippet (binaries
  not atoms -- registered as a doc task in known-issues.md).
- A `docs/rust-interop/cookbook.md`: the receive idioms (stash,
  drain-at-shutdown), reply_via patterns, supervision-tree recipes
  that today live scattered in 04/05 prose.
- **The test-helper ergonomics ladder (owner discussion 2026-07-12):**
  (1) `vm.compile_erl/compile_ex(src)` in dreamvm-test -- ONE owner
  for toolchain discovery (mise-pin first, PATH fallback,
  skip-if-absent) + tempdirs + a content-hashed .beam cache under
  target/ (N tests, one erlc invocation) -- kills the ~40-line
  per-test-file ritual (source constant + hardcoded mise path +
  tempdir + parse+lower+register) our own differential tests repeat;
  (2) `erl_beam!`/`ex_beam!` proc-macros (dev-dep): compile the
  inline source with the PINNED toolchain at RUST COMPILE TIME, embed
  the .beam bytes, map erlc's line-numbered errors onto the macro
  span -- the HEEx-grade experience (sigil-style raw string, NOT
  token embedding: atoms/$char/comments fight the Rust lexer, HEEx
  itself is a sigil); makes the BEAM toolchain a build-time dev
  requirement, acceptable exactly where the differential discipline
  already requires it; elixirc needs aggressive caching (startup
  ~1s+) + multi-.beam output handling;
  (3) stub_server::<R>(vm, name, |req| ..) closure responders (named
  follow-on in 07; nearly free over the D1 async tier);
  (4) #[dreamvm_test::differential] -- one body run against BOTH VMs
  and diffed (our discipline packaged for third parties);
  (5) proptest Arbitrary strategies for Encode types (the codec
  fuzzing on-ramp, v0.8 test-suite theme);
  (6) insta-style snapshots over #[derive(Inspect)]-rendered state
  (post-E3);
  (7) `#[dreamvm_test::fixture("probe.erl")]` -- the file-based twin
  of the erl_beam! macro (compile an external .erl/.ex at build time,
  embed the bytes) for fixtures too big for inline sigils; pairs with
  07's fixture-provenance conventions;
  (8) assert_delivery!-style matchers: pattern-assert on a Delivery
  with structured failure output (got-vs-expected arms, decoded
  payloads rendered), replacing hand-rolled matches!+panic chains;
  (9) trace-sequence assertions over the E3 hooks
  (vm.trace(pid).assert_sequence([send, recv, ..]) once trace/3 on
  native pids is fully claimed);
  (10) differential-harness output quality: truncation-aware diff
  verdicts ("DREAM run truncated" + captured stderr, never a bare
  list diff) + wait-until-dead bounded sampling in driver scripts --
  the two class-audit improvements the known-issues register already
  names, restated here as the shared-harness work item;
  (11) toolchain-discovery has ONE owner: today the pinned-erlc path
  (~/.local/share/mise/...) is hardcoded per test file; rung (1)'s
  discovery helper deletes every copy;
  (12) failing-test incident bundles: 07 already pins that facade
  test failures emit the same incident bundle production crashes get
  once E3's enrichment exists -- wire it when the stitched-trace
  residual lands.
  (13) **the eval rung (owner ask 2026-07-12)**: vm.eval_erl(src) /
  vm.eval_ex(src) -- run an inline EXPRESSION (no module) against the
  live VM via the landed Node::eval composed over
  erl_scan/erl_parse/erl_eval:exprs (Erlang; the -eval path DREAM
  already runs) / Code.eval_string (Elixir). Prerequisite: a
  LiveVm::with_stdlib() boot profile over the embedded-OTP bundle
  (~0.7s cold, cache per test binary) -- the minimal headless boot
  has no stdlib to eval against;
  (14) **ex_eval!/erl_eval! macros with typed bindings** -- the
  HEEx-assigns analog and the round-trip killer feature: compile-time
  syntax check under the pinned toolchain (Code.string_to_quoted /
  erl_parse at Rust build time, span-mapped errors; Erlang bonus
  rung: embed the parsed ABSTRACT FORMS as ETF and hand them to
  erl_eval:exprs, zero runtime scan/parse), Rust values interpolated
  IN as eval bindings via Encode, the result decoded OUT via Decode:
  `let sum: i64 = ex_eval!(vm, "MyRustService.add(a, b)", a = 7,
  b = 35)?` -- inline Elixir mid-test calling the Rust under test,
  both boundaries typed. Calling-Rust-FROM-BEAM inline needs nothing
  new beyond this: the Rust service is a registered process, the
  snippet just GenServer.calls it.
  (15) **the file-free sharpening (owner, 2026-07-12): BEAM compiles
  IN MEMORY.** With the stdlib boot profile, vm.compile_erl/compile_ex
  need NO external toolchain and NO files at test time: Erlang =
  erl_scan/erl_parse -> compile:forms/2 -> code:load_binary (all
  in-memory); Elixir = Code.compile_string. DREAM's own hosted
  compiler does the work -- which doubles as differential coverage
  (every such test exercises DREAM running the OTP compiler app).
  The external PINNED toolchain remains only for the BUILD-TIME macro
  rungs (compile-time checking cannot run DREAM) and for tests that
  must match erlc-emitted bytecode byte-for-byte (fixture
  provenance). Verify the embedded bundle carries the compiler app
  (+ elixir compiler) when building the with_stdlib profile.
- **btrfs reflink-seeded worktree targets (owner reminder,
  2026-07-12):** the host FS is btrfs -- agent-pool-reset.sh (and any
  worktree creation) can seed a slot's target dir via
  `cp --reflink=always` from a warm golden target (or a btrfs
  snapshot), so lanes start with a warm cache at near-zero time AND
  near-zero space (pages shared until divergence) instead of
  cold-building 40-60G per slot. Same trick applies to rebuilding
  worktree checkouts. Pairs with a periodic golden-target refresh
  after each pushed integration batch.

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

- Unmined subsystem levers + benchmark rows (zeek distillation,
  `docs/perf/zeek-distillation-2026-07-09.md`): verified-open levers in
  subsystems the interp/scheduler program never entered (ETS
  set-storage Vec, counters SeqCst + per-call atom rebuild, socket/TLS
  receive+record paths, timer cardinality, zlib/ETF codec copies, regex
  cache, map ordering cache, literal identity) + 12 OTP-anchored
  measurement rows the status harness lacks (socket, TLS, binary parse,
  zlib, ETF, dist RTT, death-fanout, trace-active, cold file, timer
  churn, counters contention, qlc composite). Pull rows into
  `perf-throughput.sh`/`perf-macro.sh` as the seam program stabilizes;
  pull levers as measured lanes. The branch's NORTHSTAR
  profile-contract cluster stays out (trades away OTP compat).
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
  increment + acceptance perf gate (`docs/rust-interop/10-increments.md`,
  `09-acceptance.md`) adopt B1-B4 as standing gates -- build once,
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
- **[GC]** Live-tagged x_reg root subset: both flip states root the full X register file; OTP narrows to the `live` operand, so DREAM over-conserves binaries in dead registers. ~19% sieve N=5000 lever; reinstate only behind a sound, independently-verified live-X source (the C12 `resume_live_x_extent` narrowing caused the GAP-9 UAF). See `c4-copying-collector.md` 9.11.15.
- **[GC]** Dispatch lever (interpreter) structural gap: the dispatch `match` tax + genuine-move clones (`op_move`, `gc_bif2` owned args). Stable-Rust encoding/IR levers exhausted; per ADR 0018 the structural residual is the JIT (`dreamvm-jit-cranelift`). See `docs/perf/status.md`.
- **[Term]** Refc-binary B-2: offset-sharing byte-aligned sub-binaries (`binary:part`/`split_binary` still copy the slice; the match context is already `Arc<[u8]>`-ready). Perf follow-on, behind a bench. See `experiments/arc-b-refc-binaries.md`.
- **[Process]** Signal-ordering chunk 4-5 residual (optional): chunk 4 -- a criterion A/B re-confirmation of the message hot path (`dreamvm-process/benches/inbox_recv.rs`); chunk 5 -- optional `.beam`-fixture breadth for arrival-order edge cases. See `docs/design/signal-message-arrival-ordering.md`.
- **[Process]** Newly-spawned process scheduling-latency tail: load-dependent + architectural (bounded park intervals + the 3-hop async steal/migration handoff stacking under core oversubscription). Re-measure on a clean/CI host before investing; the bounded ms-scale tail may already be acceptable. See `docs/design/multi-scheduler-runtime.md` (proactive wakeup-other poking).
- **[Observability]** `system_information:load_report/0` crashes the boot-driver watchdog: `erl_parse:parse_term/1` on the ~158K-token dump ~14s vs OTP ~34ms (the Gate-2 dispatch wall on `erl_scan`/`erl_parse`). The gen_server `load_report/2` path works. Tracks the dispatch lever.
- **[File I/O]** Async file I/O off the scheduler thread (currently blocks). Trigger: profiler shows file I/O blocking a scheduler thread. (Long-running I/O inside the host task already offloads to the tokio blocking pool via the trap seam.)
- **[App/OTP]** KA-4 -- native `file_server_2` as the SOLE file front door: retire OTP's `kernel_sup` `{file_server, start_link, []}` boot child + the interp `dispatch_file_bif` whole-file intercept together (sub-flips KA-4a/KA-4b). No correctness gap today (the native host installs only when `file_server_2` is unbound); gated on the perf bar measuring the double-path cost. High risk / low value. See `ka3-ka4-native-file-front-door.md`.
- **[Compat-tree]** Dispatch-loop perf wall (whole compat-tool tier): rebar3, Elixir/iex, typer/dialyzer boot through the same interpreter dispatch path; the usability floor is met, remaining is the Gate-2 ratio (~4.4-6.4x wall, ~2.6-5x RSS). Lever: the dispatch `match` tax + move/store/construct clones (`op_move`, `put_list`, `put_tuple`); hot workload `erl_scan`/`erl_parse`. Closing it un-ignores `dream_elixir_io_puts_matches_system` and unblocks `iex -S mix` / `mix test` / `mix release`. See `rebar3-empirical-investigation.md`.
- **[Observability]** Trace-tool attach roadmap (ADR 0016 / observability design, O1-O8): `:dbg`/`:recon`/`observer_cli`/`etop` are IN, gated on match-spec evaluation + the IP-tracer port + cross-process `process_info`; the profiling collectors are ERLY-OWNED (future `dreamvm-bif-runtime-tools`); `:lcnt` is OUT (no OTP-shaped locks to count).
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
  order their consumers arrive (trace/profiling first; the
  code-host/crashdump tail may slide to v0.9): `erly-trace-events` +
  `erly-tracer-client` -> new `dreamvm-trace`;
  `erly-fprof/eprof/msacc/cprof/cover` async clients -> new
  `dreamvm-bif-runtime-tools`; `erly-dist-pool-tokio` (async multi-peer
  pool+reconnect+fan-out -> `dreamvm-node`, solves auto-reconnect +
  `DistInboxRouter`); `erly-process-info-tokio` +
  `erly-system-info-tokio` + `erly-persistent-term-tokio` +
  `erly-global-tokio` -> `dreamvm-host-runtime`; `erly-anchor-tokio`
  (peer cleanup-on-disconnect, tracing teardown);
  `erly-net-kernel-tokio` -> `dreamvm-node`; `erly-crashdump`
  (`emit_text` -> `erly-crashdump-encode` swap); `erly-code-host-core`
  -> `dreamvm-host-runtime` / new `dreamvm-bif-code-host`.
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

- **[BIF-erlang]** `kernel:erl_debugger` deep-inspection substrate: core attach + line-breakpoint auto-hit/suspend/resume + `breakpoint/3` badkey taxonomy are shipped (`erl_debugger.rs`, `op_line_marker`). Two substrate-blocked pieces remain: (a) suspended-process register / stack inspection -- `stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`, `peek_xreg/3` need an xreg-saving stack-frame substrate DREAM does not keep; (b) `breakpoints/1,3` + `breakpoint/3`'s `{unsupported, Module}`/executable-line discrimination need a `+beam_debug_info` `debugger_flags` + executable-line table (DREAM drops it). See `dreamvm-bif-erlang/src/erl_debugger.rs` module doc.

## 5. TOP: acceptance-suite parallelism / developer velocity

The workspace half of this landed: `just preflight` now runs the workspace
test stage under `cargo-nextest` (parallel across cores, bounded by the
`.config/nextest.toml` slow-timeout; doctests still go through
`cargo test --doc`). `cargo-nextest` is a build prerequisite
(`cargo install cargo-nextest` / `cargo binstall cargo-nextest`; see CLAUDE.md).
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

- **[BEAM-compat]** Differential-coverage fixtures for the perf-lane
  seams: real fixtures for ring send/receive, gen_server ping-pong,
  alias reply then demonitor, DOWN before alias reply, timeout
  zero/finite/infinity, signal-to-message conversion before AND after
  save-pointer advance, priority alias/message ordering, seq-trace
  token propagation.
- **[Observability]** Fixture-shape audit sweep for case-identity folding: OTP 29 erlc folds `case Call of V -> V end` into a tail call + known-fun invocations into direct calls; sweep other fixture-based tests using the case-identity trick to claim non-tail position (`erlang_runtime_bifs.rs` already uses arithmetic pins; the rest of the tree is unaudited).
- **[Test-infra]** Embedded-OTP subprocess diff tests flake under heavy parallel `cargo test` load (~379 MB cold-boot per subprocess exceeds the ~30s harness timeout -> empty DREAM output -> "all keys DREAM-missing"). Fix: serialize the subprocess-heavy diff tests (or raise timeout / speed embedded boot). Acceptance/liveview gate itself is green on a clean env; validate daemon/acceptance changes serialized, not under parallel load.
- **[Test-infra]** Daemon-spawn / OTP-oracle contention flakes (consolidated). ~20+ `#[ignore]`d tests that boot a real `dreamvm-cli daemon` or spawn a live OTP escript/erl oracle flake under parallel `cargo test --workspace` but pass deterministically in isolation -- INCLUDES the `ct_run_*_matches_c_beam_oracle` set (6 in `dreamvm-cli/tests/integration.rs`) and `dream_profiler_trace_diff` empty-stdout flakes (~10% even at `--test-threads=1`; a `dream escript` boot/exit flush race, NOT a profiler-correctness bug). Run via `cargo test -- --ignored` / `just acceptance`. Proper fix: serialize OTP-oracle subprocess invocations (per-binary `--test-threads=1` or a `serial_test` mutex), or adaptive daemon-boot timeout under detected load. Periodically re-verify each gated test is a true contention flake, not a masked deterministic bug (the logger episode proved a gated "flake" masked a real N>1 `is_process_alive` crash).
- **[Test-infra]** loom concurrency harnesses -- DoD on every multi-scheduler substrate chunk (ADR 0014 / `multi-scheduler-runtime.md`): cross-scheduler MPSC inbox, work-stealing deque, `DistInboxRouter` sharding, `PortTable` notify race, `AsyncBifVmState` isolation, migration-FIFO flush. `SocketDeliveryRegistry` harness is the template.
- **[Test-infra]** Property differential oracle xtask (property module vs pinned OTP + DREAM); Rust proptest expansion to `dreamvm-interp` (load+call soundness), `dreamvm-ets` (match-spec purity), `dreamvm-gc` (reachability), `dreamvm-distribution` (ETF round-trip); `proper_statem`/`proper_fsm` stateful unlock (needs `erlang:trace/3` [landed] + `apply_fun` trap+resume).
- **[Test-infra]** erlfuzz as a STANDING differential fuzzer (string,
  2026-07-11): DREAM is the ideal erlfuzz consumer -- generate random
  Erlang programs, run both VMs, byte-compare; our oracle is
  literally "OTP on the same input." Wire as a bounded background
  soak (crash + divergence triage into FIX-NOW items); complements
  the proptest program above with whole-program coverage neither
  hand-written fixtures nor unit properties reach.
- **[Test-infra]** `two_sessions_with_different_patterns_each_receive_own_events` flaky under parallel exec (trace-registry global-state contention; passes isolated). Root fix: stop sharing `VmRegistries` across tests; workaround `--test-threads=1` for trace tests.
- **[BEAM-compat]** `dreamvm-cli/tests/support` migration (item 47, started). ~114 of ~120 files hand-roll `mise_otp_root()`/`dream_bin()`/`tempdir()` instead of the shared `tests/support/mod.rs` (which adds `normalize_escript_module_names`). Mechanical, low-risk-per-file; do opportunistically when touching a test file, NOT a bulk sweep.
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
- **[Stdlib]** Collapse the duplicated dist-leg sequence: `serve_on_demand_dist_step` (`daemon_cmd.rs`) inlines the same accept/flush/poll/disconnect legs as `run_until_signal`; extract a shared `serve_dist_step(node, scheduler)` when a clean acceptance gate (liveview + multi-node Phoenix) is available to re-validate the daemon loop. See `b1-net-kernel-start-on-demand-dist.md`.
- **[Substrate]** Boot-driver "retry on Drained" special-case accretion: the synchronous boot driver (`boot_executor`/`drive_until_exit`) answers "quiescent vs waiting on external IO/timers" with an ad-hoc, growing retry-on-`Drained` list (trap futures, sockets, ports, receive-timer); a unified "any process parked on an unresolved external condition -> not done" predicate is cleaner. Cleanliness-only (not a bug). See `design-review-2026-06-15.md` #2.
- **[Crate-org]** `dreamvm-sched` god-object decomposition -> `dreamvm-sched` (run loop) + `dreamvm-env` (code/atoms/modules/ets) + `dreamvm-controllers` (AC/boot). Pre-1.0 structural cleanup.
- **[Crate-org]** `dreamvm-etf` vs `erly-etf` overlap -- walk `dreamvm-etf` exports, decide per-symbol (upstream / DREAM-side / merge into `dreamvm-distribution`). Pre-1.0 cleanup pass when other distribution work touches it.
- **[Design-debt]** Build a dependency DAG before the next big substrate chunk (multi-scheduler gates K3 reduction / GC root-narrowing / signal MPSC / per-VM isolation; term-repr blocks `bs_*`; `apply_fun` external-fun trap unblocks telemetry-intercept removal) if sequencing becomes the bottleneck.
- **[Design-debt]** `apply_fun`/outcome-surface redesign: ADJUDICATED by `docs/design/native-boundary-substrate.md` Part 2 (adopt the typestate Env; keep the fold; reclassify `NativeOutcome` interpreter-internal) and EXECUTED by the interop increments (B3, C5/R6). Remaining v0.9 slice is only the §3.4 structural cleanups the interop does not force: the `ProcessBifCtx` field-sprawl split (item 6) + declarative `try_intercept_*` (item 8).

# CONTINGENT -- fix-on-trigger (NARROWED: non-surprises only)

- **[Crypto]** SLH-DSA (FIPS 205; the 12 `slh_dsa_sha2_*`/`slh_dsa_shake_*`
  sets OTP 29 lists) -- EXTERNAL-DEP-BLOCKED, the sole open item in the
  exotic-crypto tail (everything else closed under ADR 0026/0027).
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

- **[Term]** Narrow-`Term` N4 (bignum/float boxing perf guard, ADR 0013) -- gate on the perf bar. Read ADR 0013 + `narrow-term-n3-playbook.md` before any Term-rep change (they serialize).
- **[Term]** `erts_debug:flat_size/1` large-map (>32-key): atom-keyed HAMT geometry is non-reproducible (OTP hashes the raw tagged Eterm = an atom-table index, which differs from DREAM's). Returns a faithful flatmap-shaped lower-bound; documented limitation in `erts_debug.rs`. If a consumer ever needs closer values, OTP's own `HASHMAP_ESTIMATED_HEAP_SIZE` (~3.8*N) is the approximation; value-typed-key maps ARE reproducible but only via a ~500-line `make_internal_hash` port -- disproportionate for a debug BIF.
- **[Dist]** `erts_link_dist_insert` failure window: OTP sends `link_exit_noconnection` if the dist-link insert fails on a mid-spawn disconnect; DREAM's `dist_links.insert` cannot fail. Degenerate race, note-only.
- **[GC]** Per-BIF allocation budget: OTP-faithful as-is -- a single mega-allocating BIF (`lists:seq/2`) is not interrupted, mirroring OTP where the BIF's own `HAlloc` is the only in-BIF GC point. An additive-beyond-OTP single-tenant-resilience feature; promote only with a real driver. See `reduction-cost-model.md`.
- **[BIF-erlang]** `phash2` for Resources (DREAM-additive; stable zero hash preserved) -- promote when a consumer observes a collision gap.
- **[Observability]** `system_info(info)` text dump -- OTP's ~1 MB crashdump-style `=memory` + per-allocator `alloc_util`/`alloc_util` block/carrier breakdown (`erl_bif_info.c` `am_info` -> `info` binary). BLOCKED on substrate DREAM does not have: the ERTS `alloc_util` allocator framework (`mbcs`/`sbcs` carriers, per-instance block/carrier size counters). DREAM allocates via Rust's global allocator with no per-allocator carrier accounting, so the numeric memory breakdown cannot be reproduced faithfully -- and a partial/fabricated diagnostic dump is worse than an honest `badarg` (an explicit anti-pattern). Kept honest-`badarg`, red-guard-tested (`runtime_system_info.rs::info_dump_remains_badarg`). Its sibling text dumps `system_info(loaded)` + `system_info(dist)` ARE landed (their underlying data is reachable). Trigger: DREAM grows an `alloc_util`-shaped allocator instrumentation layer. Handler: `dreamvm-interp/src/dispatch/runtime_system_info.rs`.
- **[Stdlib]** json atom-keyed map encode order follows DREAM's term order, not OTP's non-portable atom-table-index order (pinned `known_divergence`; binary- and integer-keyed maps match byte-for-byte). Promote per consumer.
- **[Stdlib]** `maps:filter/2` iterator arg -- native fast paths for `map/2`/`filter/2`/`fold/3`/`foreach/2`/`filtermap/2` were dropped (auto-load through `maps.beam` works). Promote when the perf bar measures it.
- **[Stdlib]** `OTP_VERSION` file at install root for release tooling (`mix`/`kerl`/`mise`/`asdf`) -- folded into the CB-4b install layout (`compat-binary-install-and-arity.md` section 2.2). Packaging.
- **[Stdlib]** Native coverage COLLECTION (OTP 27+ `code:get_coverage`/`set_coverage_mode` + per-line counters): the `executable_line`/`debug_line` opcodes load + run but bump no counter. The `cover` module reports correctly via the form-patch fallback (so `mix test --cover` / rebar3 cover have no app-facing gap) and the BIF surface byte-matches the oracle -- the missing piece is the native counter substrate. Becomes a fix-now parity bug if the native `code:get_coverage` path is ever observably wrong for real tooling.
- **[Stdlib-datastruct]** `rand:` handler-map closures + `max` key: the handler map omits the `next`/`uniform`/`uniform_n`/`jump` fun values (cannot mint callable funs from the BIF surface) + adds a `max` key to the 58-bit algs. Data fields match; unrepresentable until the BIF surface can mint fun values. The seeded-reproducibility spine is faithful.
- **[App/OTP]** `global:trans`-serialised concurrent multi-app takeover races: a rolling upgrade across 3 nodes + net partition + heal needs cluster-wide `global:trans` serialisation. A future `global`-host (C10) conformance item, not a NodeSubstrate seam gap. See `release-handling-and-dist-applications.md`.
- **[pg]** Formalized dist-acceptor-wire oracle for the native `PgHost` dist acceptor (Z3 scope boundary, `dreamvm-bif-pg.md:209-213`), deferred behind C5 (TLS dist) + D3 (canary/rollback). Real cross-node pg wire behaviour is already covered without it, and the native `PgHostBifDispatch` is deliberately unwired (wiring would shadow working `pg.beam`). Promote only if the native substrate path is revived; else retire with it.
- **[mnesia/test-env]** `mnesia_dist` env-specific loopback-heal TEST blocker (NOT a parity gap): `two_node_mnesia_add_table_copy_set_master_partition_matching_otp` (`mnesia_dist`, `#[ignore]`d) times out at the kill9->restart->rejoin HEAL on this box's partially-capable loopback. Scoped narrowly to the kill9/restart/rejoin path: every non-heal 2-node shape (cluster form, replicated placement, `add_table_copy`, and -- NEW -- `mnesia_frag` `node_pool` multi-node fragment distribution via `two_node_mnesia_frag_distributes_matching_otp`) forms + differentials green on this box. Fix-on-trigger: investigate loopback epmd-pinned-rejoin timing or tighten the self-skip. `docs/design/mnesia.md`.
- **[Compat-tree]** CB-4b (FHS/`$ROOT` install layout, de-emphasised -- a test PATH dir suffices; a real installer is packaging) + CB-4d (`erts-<vsn>` shim) + CB-6 (`erl_call` subcommand over `erly-rpc-tokio`, ERLY-owned; ships no io-server per the remsh forward-constraint above). Benign residual: the `+s*/+h*/+r*/+z* <val>` / `+pc`/`+pad`/`+c true` families consume a token in `erlexec` but the shim's positional scan treats them as arity-0 (shell-decision + classifier neutral; VM-flag application is delegated to `dreamvm_config::parse_vm_flags`) -- widen the `+` table only if a consumer needs it.
- **[Compat-tree]** P2 own-sub-design tail: CB-7 `heart` native helper, CB-8 `run_erl`/`to_erl`, CB-11 asdf/mise plugin (`gleam` is external -- DREAM provides the targets, smoke after the launcher seams). NB the live slices of this cluster are CB-9 DT-6 full-PLT *perf* (erts build ~525x C BEAM on the interpreter -- rides the dispatch lever in the v0.8-parallel ledger; `dialyzer-typer-compat.md`) + CB-10 ct_run's active DT-CT-2..5 differential sequence (`ct-run-compat.md`, gate B-CT-IOFMT section 10).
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
- **[Perf/TLS]** TLS session resumption -- correctness-acceptable; trigger: high-connection-rate deployment.
- **[Perf/sched]** Acceptor-pool single-mutex scale-out (Phase 6.2 fixed the deadlock). Trigger: load characterisation. Per-pool GC variation -- trigger: pool-policy diversity in scheduler design.
- **[Perf/unsafe]** `unsafe-gc` arena, `unsafe-threaded-dispatch`, `unsafe-mailbox-linked-list` -- ADR 0009: feature-gated, default off, criterion evidence >=20% on a realistic workload.
- **[Perf/load]** Streaming/mmap `.beam` load path (trigger: load time in benchmarks); `SelectVal Box<[...]>` vs Vec (trigger: criterion data).
- **[Test-infra]** Opt-in `cargo xtask verify-fixtures-deep` (byte-for-byte recompile-and-compare of every committed `.beam`, ~288 erlc, too slow for `just gate`). Revisit only if a real same-config byte drift is observed.
- **[Single-binary]** Gleam embedding declined (no system-installed runtime stdlib; a compiled Gleam program vendors `gleam_stdlib` as plain `.beam` that DREAM already runs). Revisit only if a concrete "run a Gleam build with zero on-disk deps" need appears. Tiny-exec-wrapper fallback for symlink-less filesystems (the `dream link` alternative) -- documented, not implemented; trigger: such a filesystem.
- **[Perf/dialyzer]** DT-6 full-PLT perf: erts PLT build ~525x C BEAM on the interpreter -- rides the dispatch lever, not a dialyzer-specific fix.
- **[Design-debt]** Per-surface key parity (process_info/statistics/port_info/system_info) re-verifies on every OTP bump (`bif-gap-sweep` catches new MFAs but not new keys). Checklist `docs/process/otp-bump-procedure.md`. Trigger: OTP bump.
- **[Multi-tenant]** Multi-tenant primitives (per-tenant atom partitioning, ETS quotas, reduction budgets, sandbox, audit log) -- CONTINGENT (trigger: a multi-tenant deployment target; re-pulled from external sources then). Design is single-tenant-FIRST.
- **[Network]** `gen_sctp:*` -- CONTINGENT parity-match: the mise-pinned OTP 29 itself returns `{error,eprotonosupport}` for `gen_sctp:open()` (no SCTP in the build/kernel), so DREAM matching `notsup` IS parity, not a surprise. Ensure DREAM returns the SAME error shape (`{error,eprotonosupport}`). Becomes a fix-now parity item only if the reference OTP ever ships SCTP.
- **[Atom]** Atom GC -- CONTINGENT (trigger: long-running adversarial input; default `+t 1048576` is real + breachable).
- **[Resilience]** Adversarial bytecode hardening (single-tenant resilience) -- CONTINGENT (trigger: production loading bytecode from non-trusted sources). Multi-tenant isolation is out; basic resilience against a misbehaving `.beam` is not (`resilience.md`).

# NORTHSTAR -- erly-NodeSubstrate convergence (1.x / 2.0)

- **[North-star]** Pure-Rust single-binary DREAM = erly's OTP-service hosts (on the `NodeSubstrate` seam) + DREAM's VM substrate. ADR 0011, `docs/stewardship/erly-boundary.md`, `docs/crates/dreamvm-node-substrate.md`.
- **[Cluster-2PC]** Live driver wiring for `dreamvm-code-server-cluster` (DREAM-beyond-BEAM; standard OTP has no cluster-wide atomic reload -- it does per-node `code:load_file` + the `sync_nodes` barrier, which IS OTP parity and is covered by the v0.7 `[Hot-upgrade]` entry's `release_handler` consumption). The pure `ClusterReload` 2PC state machine shipped (v0.5 D2/D3); the live 3-node driver that runs it over `DreamNode` did not. Four pieces, named in `crates/dreamvm-code-server-cluster/tests/rolling_upgrade_2pc.rs:41-48` + `docs/crates/dreamvm-code-server-cluster.md` Deferred section: (1) register a process under `CODE_SERVER_CLUSTER_NAME` on each node's `ProcessTable` at boot so `DreamNode::broadcast` has a delivery target; (2) pre-load the candidate module's v1 on every node's `CodeServer` before the 2PC submit; (3) route inbound REG_SENDs addressed to `CODE_SERVER_CLUSTER_NAME` out of the `DistInbox` drain (`apply_events_to_table`) into `ClusterReload::on_message` (the drain currently delivers to process mailboxes only, not to a Rust state-machine callback) and execute the emitted `ClusterReloadAction`s (`Broadcast` -> dist broadcast, `Commit` -> lower staged `ModuleRepr` to IR + `CodeServer::load_module`, `Rollback` -> drop staged); (4) a query RPC for "which version does node X run?" (either a `dreamvm-cli daemon` diagnostic RPC or a shared `Arc<RwLock<CodeServer>>`, the latter incompatible with the OS-process daemon shape). Pinned by `rolling_upgrade_live_cluster` (`#[ignore]`d, body is `unimplemented!()`); the two sibling tests `three_node_2pc_happy_path_all_nodes_commit_atomically` + `three_node_2pc_prepare_failure_aborts_all_nodes` prove the same protocol end-to-end with a constructed participant and a real `CodeServer` and run today.

# OUT -- permanent non-goals

- **[Stdlib]** Map iteration order in `~p`/`maps:to_list`/`maps:keys` -- no portable oracle (small flatmaps sort by `erts_cmp_flatmap_keys` = atom-table index; large maps walk HAMT hash order for every key type). DREAM's stable term-sorted order is acceptable; test oracles must normalise atom-keyed small maps + all >32 maps. Do-not-chase; detail belongs in the crate/design doc.
- **[Stdlib]** ETS `set`/`bag` iteration order -- same class; OTP documents `set` order as undefined and matching `erl_db_hash.c`'s bucket layout is a costume. Surfaces via `digraph` vertex/edge order (topsort validated as a partial order, not an exact list); `sofs` + every `digraph` algorithm result is byte-identical (`dream_digraph_sofs_diff` normalises). Do-not-chase.
- **[Dist]** DREAM-as-remsh-CLIENT (`dream erl -remsh n@host`) -- principled OUT; needs the full local `user_drv`/`prim_tty`/`group` TTY stack a headless VM lacks.
- **[Telemetry]** DREAM-specific OpenTelemetry stack -- handlers fire per BEAM contract; new DREAM-shaped surfaces are out.
- **[NIF]** C NIF ABI compatibility -- curated Rust reimplementation is the strategy (ADR 0025).
- **[Scope]** Reimplementing every OTP module from scratch -- DREAM consumes OTP `.beam` where possible; native fast paths only where measured.
- **[GUI]** wxErlang GUI bindings -- headless only.
- **[VM-ext]** `mFn:M:F/A` proprietary VM extension hooks.
- **[Crate-org]** `dreamvm-compat-bins` umbrella crate DECLINED -- single multi-call `dream` binary + basename symlinks (busybox pattern) chosen instead. `docs/design/compat-binary-tree.md`.

# Reference -- recurring research leads + standing methodology

- **[Standing-sweep]** Keep the DREAM-notsup-but-standard-OTP-succeeds
  count at ZERO (the no-surprises bar is RUNTIME success, not just BIF
  surface presence). `cargo xtask bif-gap-sweep` (interp-aware via
  `INTERP_DISPATCH_BIFS`; the sole surface residual
  `wxe_util:queue_cmd/16` is out-of-domain wx-GUI). Re-run on every
  OTP bump (update `INTERP_DISPATCH_BIFS` if an intercept changes) +
  per-surface key parity (`process_info`/`statistics`/`port_info`/
  `system_info`) per `docs/process/otp-bump-procedure.md`.
- **[Research-lead]** Standing research threads (dispatch when `plan.md` Now/Up-next + backlog thin): (1) stdlib coverage sweep vs OTP 29.0.1 `erts/preloaded`+`lib/stdlib`+`lib/kernel` (cumulative); (2) tooling-persona first-day flow `mix new`/`deps.get`/`iex`/`test`/`release`; (3) observability smoke `observer_cli`/`:dbg`/`:recon`/`:fprof`; (4) Phoenix-feature loop channels/sessions/ecto/presence-churn (`docs/process/phoenix-feature-investigation.md`); (5) OTP-version-bump dry run; (6 = perf-workload measurement sweep, now the `docs/perf/` program); (7) cluster-ops smoke -- rolling upgrade / partition-heal / drain / add-remove (`docs/process/cluster-ops-smoke-plan.md`, gated on Chain A); (8) rebar3/hex loop -- `shell`/`eunit`/`ct`/`release` not yet exercised (`docs/process/rebar3-empirical-investigation.md`, `REBAR_OFFLINE=1`); (9) dialyzer/typer (`docs/design/dialyzer-typer-compat.md`); (10) Common Test via `ct_run` (`docs/design/ct-run-compat.md`); (11) stress/soak S1 1h/S2 8h/S3 24h (`docs/process/stress-soak-plan.md`) + fast VM-core companion `scripts/soak.sh` (`SCALE=quick|full`) + `scripts/soak-dist.sh` (2-daemon cluster churn, `ROUNDS=N`) + `scripts/soak-gc-dialyzer.sh` (GAP-9/11/14 rootset ladder); (12) migration-doc smoke (pre-1.0).
- **[Methodology]** Standing design lessons (bias future decisions): smoke-test-discipline pulls UX concerns earlier than the empirical loop; multi-scheduler-readiness audit on each substrate change; minimal-daemon rigs catch substrate bugs in minutes; intercept fewer things (each ssl/gen_tcp/logger/io intercept is a future divergence + can mask a missing fixture -- try removal against a VM with the OTP modules preloaded; each intercept declares its trigger-to-remove); "no internal consumer yet" is not a valid deferral for BEAM-compat behaviour (audience is real `.erl`/`.ex`/Gleam `.beam`); sync `Handle::block_on` in a BIF body freezes every process (std::net for sync, trap_io for async); wholesale rewrites must grep-forward existing fixes + the fix should pin a unit test; a bad BIF in a supervised process cascades as "WS silent 60s" (match-spec gap -> badarg -> rate-limited restart loop, looks like a flake); test-fixture identity must be cluster-unique (`node()`/`system_time`, not per-VM `unique_integer`); LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses the channel auto-forward (assert on rendered diff, not the broadcast shape); any "X diverges from OTP" observation must cite the OTP source line before opening a fix chunk (several prior ones were misdiagnosed).
- **[Standing]** Erly drift watch: `../erly` changes under us; accommodate minimally DREAM-side, route genuine erly concerns to the erly workspace.
