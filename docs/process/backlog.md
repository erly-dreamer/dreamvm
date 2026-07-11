# DREAM backlog

The durable v0.7-and-beyond queue. The rolling plan -- *Now* plus the
immediately-next item -- lives in `plan.md`; this doc holds everything queued
behind it. Forward-looking only: no tombstones, no "done"/"CLOSED" records --
git history + the design/ADR docs carry the past (the milestone arc lives in
`docs/design/02-roadmap.md`; current release state in `docs/perf/status.md`).

This queue holds: the v0.7 OTP-parity residuals (behavioral parity + performance
parity + NIFs -- everything that makes DREAM a full drop-in OTP replacement), the
v0.8 Rust<->BEAM interop + test-suite work, the v0.9 DREAM-only + pre-1.0-polish
work, the trigger-gated CONTINGENT items (narrowed to non-surprises -- see the
Classification), and the permanent OUT-of-scope record. The BEAM-compat parity
backlog proper is empty -- a NEW divergence surfaced by differential testing is a
bug to fix now, not a queued item.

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

- **v0.7 / OTP parity.** EVERYTHING that makes DREAM a full drop-in OTP
  replacement -- with the **no-surprises rule**: ZERO functional gap vs a
  standard / mise-pinned OTP 29 build, i.e. no `notsup`/`badarg`/stub/wrong-output
  anywhere the reference OTP 29 SUCCEEDS. Two co-equal halves: (a) BEHAVIORAL
  parity -- BIF/semantics, observability, distribution, multi-scheduler
  correctness; and (b) PERFORMANCE parity -- the dispatch cliff, the JIT, R6
  scheduler scaling, the GC perf levers, io_uring, the perf rigs, cold-start.
  PLUS NIFs (native reimpl of OTP's NIF surface, incl. the OpenSSL-backed crypto
  completeness). OTP-feature parity delivered by CONSUMING an erly crate
  (hot-upgrade/`release_handler`, the trace/`fprof`/`eprof`/crashdump tools,
  dist-pool/reconnect, `net_kernel`, code-host, `.boot` `$ROOT`, `+pc unicode`)
  is OTP parity and lands HERE -- erly-consumption is the MECHANISM, not a
  separate bucket. v0.7 is SUPPOSED to be large; do not try to shrink it. (The
  BEAM-compat parity backlog proper is empty; a NEW divergence found by
  differential testing is a bug to fix now, not a queued item.)

- **v0.8 / Rust<->BEAM interop + test-suite work.** Two homes: (a) Rust-side
  interop quality-of-life -- the ergonomics and the "runs on DREAM but not BEAM"
  novel surface (the owner's large out-of-backlog design set folds in here
  later); and (b) ALL test-suite work -- test-suite improvements, test
  performance / parallelism, fuzzing, flake-gating, the loom harnesses, proptest
  / property-oracle expansion, the high-N scheduler sweep, and the test-support
  migration. Named so a cold reader does not mistake it for near-term product
  parity.

- **v0.9+ / DREAM-only high-value + pre-1.0 polish.** DREAM doing what BEAM
  cannot while staying BEAM-compatible, plus the behavior-neutral road to 1.0:
  refactoring, crate-splitting, cleanup -- `dreamvm-sched` decomposition, the
  `dreamvm-etf`/`erly-etf` dedup, the design-debt refactoring notes
  (dependency-DAG, the `apply_fun`/`BifReturn` substrate redesign) -- and the
  beyond-BEAM deployment targets (WASM/embedded/unikernel). Speculative +
  structural; future-valuable, so NOT permanent-OUT.

- **CONTINGENT -- fix-on-trigger, NARROWED by the no-surprises rule.** Because
  v0.7 OTP parity means ZERO functional gap vs the pinned OTP 29, CONTINGENT NO
  LONGER holds "OTP does it, DREAM `notsup`/`badarg`/stubs, fix-on-trigger" items
  -- those are surprise-generators and moved to v0.7. CONTINGENT keeps ONLY: (a)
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
  gen_server hosting is NORTHSTAR, not OUT; and WASM/embedded/unikernel targets
  are v0.9 beyond-BEAM (parked, not declined).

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

## Milestone shape

The live shape is the groomed sections below (the source of truth; specific counts
rot after each sweep). The arc: v0.6 shipped the parity gate; **v0.7 is OTP
parity** under the no-surprises rule -- the full drop-in surface (behavioral
parity + performance parity + NIFs, incl. crypto completeness), large by design
and absorbing the erly-consumption OTP-feature work (hot-upgrade, the
trace/profiling tools, `net_kernel`, code-host, `.boot` `$ROOT`, `+pc unicode`);
**v0.8 is Rust<->BEAM interop + ALL test-suite work**; **v0.9 is DREAM-only
high-value + pre-1.0 polish** (crate-splitting, refactoring, beyond-BEAM targets);
CONTINGENT is now NARROWED to non-surprises (OTP-also-lacks / external-dep /
non-OTP / dormant-perf -- the crypto/`public_key` exotic-curve + PQC tail, ssh,
socket/esock, native-records, and the jiffy/re/mnesia/output residuals moved into
v0.7); NORTHSTAR is the erly-`NodeSubstrate` convergence (1.x). See
`docs/design/02-roadmap.md`.

---

# v0.7 -- OTP parity (current release line)

## v0.7 SHIP LIST (the cut gate, 2026-07-11 bucketing)

The concrete remainder to a v0.7 cut, under the ADR-0023 amendment
(ship gate = the 1.5x-class bar; the parity-or-better PROGRAM
continues via the design shelf, landing v0.8-parallel / v0.9):

PERF -- execute:
- **#73 jemalloc default flip** (DECIDED; execution = one Cargo edit
  + full acceptance on a clean box; `jemalloc-decision-2026-07-11.md`).
- **#76 overflow intrinsics** (days-scale, optional-but-cheap; pads
  the fib/mutual/tailchain margin).
- The final-cut re-baseline on the cut binary + tag mechanics.

PERF -- documented residuals AT the cut (the named-exception list to
the 1.5x gate; each owned by a LANDED design on the shelf):
- sieve 3.65 / ring 2.18 / gen_server 6.23 (wall) + mix compile
  ~7.35x, binparse ~17.7, counters ~15.3, etf ~3.6, socket-list
  ~2.7, timer ~3.0 (ins rows). Owners: the Gate-2 coverage program
  (tasks #75/#69/#76 first), the process-row join (#77 then
  increment B), the term-model tail (#66/#58b). These land
  v0.8-PARALLEL (delegable, designs precise) and v0.9 (the
  parity-or-better completion sweep).

PARITY/BEHAVIORAL -- remaining before cut:
- `cargo xtask bif-gap-sweep` ZERO holds (2026-07-11 re-run: 1
  missing MFA = the out-of-domain `wxe_util:queue_cmd/16`); re-run
  at cut.
- **#68 ssl LISTEN-socket getopts** (small).
- **`-epmd_module` inbound advertised-creation** (the erly
  `DistListenerNoEpmd::set_creation` seam; small-medium, erly pool).
- **erl_debugger deep-inspection substrate** (xreg-saving stack
  frames + `debugger_flags`/executable-line table): RE-BUCKETED to
  v0.8 as a documented honest gap -- the attach/breakpoint/taxonomy
  surface ships correct in v0.7; suspended-frame inspection needs a
  substrate DREAM does not keep, and building it does not fit the
  v0.7 window. (Adjudication recorded here; revisit if a consumer
  screams.)
- SLH-DSA stays external-dep-blocked (pure-Rust `slh-dsa` crate
  pre-release; documented, not ship-blocking).
- The **erly-consumption cluster** -- ASSESSED 2026-07-11 (the
  Chain-A scout): **hot-upgrade parity already LANDED in v0.6**
  (R1-R7 green with non-ignored probes; R3 = the end-to-end
  `install_release` differential; `erly-release`/`-relup`/`-appup`
  complete on erly main and consumed). The "long pole" premise was
  a stale doc. Remainder = the re-groomed [Hot-upgrade] cleanup
  checklist below (S + S + trivial) + the epmd creation seam (S
  erly method + S dream call; exact recipe in the scout report,
  identity.rs:66 / listener.rs:280-424 / epmd_dispatch.rs:235) +
  the now-EXECUTABLE 3-node rolling-upgrade smoke (research thread
  #7, validation). The trace/profiling clients move to v0.8;
  dist-pool/net_kernel/code-host/crashdump-swap move to v0.8/v0.9.
  (Standing: erly is OURS, no backcompat in either repo; erly work
  = isolated worktrees off erly main, green before merge.)
- Cut validation mechanics (standing): full workspace + doctests +
  acceptance battery + differential sweeps + fixture provenance +
  a final `bif-gap-sweep`.

**OTP parity = the full drop-in surface: behavioral parity + performance parity +
NIFs. Large by design. NO-SURPRISES RULE: no `notsup`/`badarg`/stub/wrong-output
anywhere a standard / mise-pinned OTP 29 build SUCCEEDS.**

## v0.7 Perf: unmined subsystem levers + benchmark backlog (zeek distillation)

`docs/perf/zeek-distillation-2026-07-09.md` carries the adjudicated residue
of the zeek/perf-ideas branch: verified-open levers in subsystems the
interp/scheduler program never entered (ETS set-storage Vec, counters
SeqCst + per-call atom rebuild, socket/TLS receive+record paths, timer
cardinality, zlib/ETF codec copies, regex cache, map ordering cache,
literal identity) and 12 new OTP-anchored measurement rows (socket, TLS,
binary parse, zlib, ETF, dist RTT, death-fanout, trace-active, cold file,
timer churn, counters contention, qlc composite) the status harness lacks.
Pull rows into `perf-throughput.sh`/`perf-macro.sh` as the seam program
stabilizes; pull levers as measured lanes. The branch's NORTHSTAR
profile-contract cluster stays out (trades away OTP compat).

## The hard-problem design shelf (the fable-window design capital)

Every remaining HARD problem gets a fully-worked design doc so its
implementation tail is executable later without re-derivation (per the
2026-07-10 steward directive + the ADR 0023 amendment: v0.7 ships at
the 1.5x-class gate; these programs land v0.8-parallel / v0.9). The
shelf, with state:

- **Gate-2 JIT program** -- LANDED (`docs/design/
  beamasm-architecture-study.md` + `gate2-capability-map.md` +
  `gate2-jit-program.md`). THE REFRAME: a COVERAGE problem
  (cross-module = 71.6% of rejections), solved by module-level
  coverage over a code-index-versioned per-MFA dispatch slot table;
  the continuation stack stays; BeamAsm has NO stack maps
  (grep-verified) so the old "GC safepoints" step is SUPERSEDED.
  First increment A0 (dispatch slot behind a measurement gate) =
  task #75; cheap lever (overflow intrinsics) = #76; Track B head =
  #69; Track C co-owned with the process-row design. Owns: mix
  compile 7.35x, dialyzer, serving saturation, gen_server's ~18.7%
  dispatch share, binparse residual.
- **Process-row end-state** -- LANDED
  (`docs/design/process-row-endstate.md`). The mailbox VecDeque
  already IS the end-state (O(1)-unlink premise REJECTED on cache
  grounds; monitor pooling REJECTED, OTP mints fresh per call). The
  join = Box the Process (increment A, #77, mechanical) then the
  resident checkout/check-in context (increment B, the hard chunk).
  Honest budget: the join alone 90K -> ~83K ins/hop -- the row
  reaches OTP only with machinery + term-model + dispatch together.
  v0.8 interop reservations (AwaitMailbox wake bit,
  AliasTarget::Channel) incorporated.
- **Term-build arena (option B)** -- DESIGNED + DEFERRED with
  measured triggers: `docs/design/term-build-arena.md` + ADR 0028.
  The pooling allocator owns the residual (increment 1 = the
  jemalloc verification/flip).
- **Native-boundary substrate** -- LANDED
  (`docs/design/native-boundary-substrate.md`). The shipped-boundary
  mental model + the apply_fun redesign verdict (adopt the
  CanSuspend/NoSuspend typestate Env for v0.8 -- a
  backward-compatible widening) + the R1-R6/AwaitMailbox delta map
  with co-owners. KEY CORRECTION: panic isolation already SHIPPED
  (a RustProcess panic = {rust_panic,Msg} abnormal exit, VM
  survives); the sole residual is P2 exit-to-peers. The v0.8
  foundation is in better shape than the archaeology assumed.

## v0.7 Perf: the process-row program (waves 2+3 landed 2026-07-10)

Landed spine, in order: CurrentProcessSlot substrate -> the R2
fast-resume seam (R2a/R2b/R2c; `docs/perf/runs/r2-scheduler-seam-
2026-07-10.md`) -> the export-call-cache seqlock -> wave 2: the inline
CallExt epoch guard (callext -18% cyc; `runs/jit-epoch-read-inline-
2026-07-10.md`), W classified wake hints + the interpreter receive-op
pid borrow (ring -1.04% ins; `runs/wake-hints-msgcopy-2026-07-10.md`),
R1b (site metadata on the continuation), the reliable bounce-depth
native-stack guard (`runs/deep-recursion-unwind-spill-2026-07-10.md`),
and the Type-chunk Step 1 side table. The daemon rig
(`scripts/perf-daemon.sh`) baselined the production shape: pingpong
~9.8x ins INVARIANT across +S 1/2/4 -- the process-row gap is
machinery-bound (message copy + $gen_call monitor/ref lifecycle +
boxed-term alloc churn), not scheduling.

Wave 3 LANDED (2026-07-10; run docs dated 2026-07-10 in docs/perf/runs/):
sieve native recursion mode (-32%/-43% ins on the deep rows; the
admission diagnosis was corrected to true-SCC computation -- the
comprehension helper was a false SCC member whose cold erlang:error
blocked admission), the leaf-deopt module-Arc share, the send/receive
borrow discipline on both interpreter + JIT sides, and the msgcopy
DECOMPOSITION: the cross-process deep copy is IRREDUCIBLE (a migrated
receiver aliasing a non-atomic Rc is the arc-A class; OTP copies for
the same reason) -- the win is RECYCLING the boxed alloc, driving the
wave-4 allocator/slab track. Subsystem FIRST-BASELINES landed
(scripts/perf-subsystems.sh; runs/subsystem-baselines-2026-07-10.md).

Waves 4a + 4b/5 LANDED (2026-07-10; run docs in docs/perf/runs/, one
per lane). 4a: the gen_tcp deadlock (10ms wake-deaf poll + active
inheritance; ssh reader-starvation limitation DELETED), binary_parse
-> 22.3x, counters -> 11.8x, the ETF map-order NOT-A-BUG adjudication,
the allocator flags (default-OFF). 4b/5, all integrated + gated:

- **FAIR NATIVE-RESUME (the structural headline)**: callext -7.5%,
  fib -17.2%, mutual -14.0% (83-95% of the unfair ceiling; fairness
  cost ~0.6% gate consultation replacing 12.3% run_one rebuild); five
  constraint fixtures incl. a removal-proven cross-scheduler-wake
  starvation case; the unfair DREAM_JIT_FAST_RESUME env flag DELETED.
  `native-resume-fair-2026-07-10.md`.
- **Filter-shim cap -> fairness backstop**: sieve 12000 -83% / 16000
  -79% ins (the real pathology was a PERMANENT DEMOTION CASCADE, not
  rescanning); chunked-with-yield folds into native-resume by design.
  ProcessImpl pool adjudicated AWAY (no committed row reaches the
  bounce post-fix). `seam-native-resume-2026-07-10.md`.
- **Term-native ETF codec**: etf row 5.37x -> 3.60x ins (-33%); the
  intermediate erly_etf tree was 29% of the codec, now ~0.3%; dist
  conv.rs untouched (atom-cache-refs). `etf-term-native-codec-*.md`.
- **Immediate atoms STEP-A**: cached constant atoms (counters -3.5%);
  atoms are ALWAYS boxed today -- step-b (global registry + tag 0b011)
  is DESIGN-COMPLETE, staged (`immediate-atoms-2026-07-10.md`).
  Honesty gate: sieve/ring are NOT atom-bound.
- **Socket bulk truth**: binary-mode bulk 0.64x + TLS 0.49x -- DREAM
  FASTER than OTP; list-mode 4.83x is the sole networking gap, now
  UNBLOCKED (below). Accepted sockets default {active,true} like OTP
  (inet.erl-cited, failing-test-first) + the recv-on-active einval
  follow-up; passive buffered-frame fast path (per-op ~40us -> ~23us,
  min 6.6 vs OTP 4.7us). `socket-bulk-levers-2026-07-10.md`.
- **P0 list-mode trap-result LEAK fixed**: off-slot cons (no-op Drop
  under the flip) built on tokio workers + the off_heap resume copy --
  now built in-slot / homed in the process region; RSS +88MiB/round ->
  flat; class inventory table in `trap-result-leak-fix-2026-07-10.md`.
- **Eval-path stream wedge fixed**: store-before-wake result slot in
  trap_io; both-front-door matrix 38/38. Mechanism narrative CORRECTED
  by lane FP (the JoinHandle latch does not reproduce on tokio 1.52.3;
  the operative fix was the missing completion wake) -- note atop
  `eval-path-wedge-fix-2026-07-10.md`; the whole trap seam is now ONE
  slot+wake helper (`trap-slot-unification-2026-07-11.md`).
- **Per-opcode dispatch overheads**: drop-free DispatchStep +
  small-int tag probe + bs resume no-op -- binparse -11% net, pingpong
  -2.1%; ADR 0018 relationship stated (amends the factual premise, not
  the decision). `dispatch-per-opcode-overheads-2026-07-10.md`.
- **NIF perf floor**: crypto hash 0.95x PARITY, zstd 0.41x FASTER;
  crypto AEAD **28x GROSSLY-OFF** (88% inside RustCrypto aes-gcm --
  ring::aead routing is the lever, ADR 0026 does NOT cover it); jiffy
  3.0x/6.6x over budget. B2/B3 alloc-assert nets + B8 landed.
  `nif-perf-floor-2026-07-10.md`.
- **GC region retention: NEGATIVE (measure-only)** -- the lever
  evaporated post-filter-fix (page faults 92k -> ~5k, RSS 377 -> 38MiB
  already); AND the allocator adoption case is VOID (mimalloc now flat
  ~3% ins for uniform +5-14% RSS): keep the flags opt-in, do NOT flip.
  `gc-region-retention-2026-07-10.md`.
- **Admission corpus sizing (measure-only)**: recursion mode accepts
  209/5,783 body-recursive OTP fns; Y-reg TUPLE ops are the sole
  blocker for 189 more (the next increment, W3); RECURSION_SCC_MAX
  unlocks NOTHING (corpus-proven -- do not spend a lane).
  `admission-corpus-sizing-2026-07-10.md` + the rigs/ analyzer.

REMAINING QUEUE (task list is authoritative; ranked):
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
- Immediate atoms: LANDED IN FULL (registry + 0b011 flip + lock-free
  segment-store reads + view out-lining). Atoms are immediates;
  Boxed::Atom deleted; the untabled-atom UAF class gone; index
  canonical. Landed net-MIXED under the delegated flip authority
  (message-copy wins timer -5.1%/ring -1.5%/gen_server -0.9%; sub-3%
  explained 6th-tag tax on counters/sieve/etf) -- the residuals are
  owned by the term-model program below. Verdict + forensics:
  `immediate-atoms-flip-2026-07-11.md` (incl. the counters
  Ref-clone-bound disproof and the view-prologue spill find).
- socket list residual (post-de-quadratic, row now 2.68x): the
  single-build refinement -- elide the redundant copy_into second
  charlist build at trap resume (~2.7x -> ~1.7x; conditional
  provably-safe skip on the cross-process copy seam; task #66,
  route with #59). The collector cell_at-walk family is CLOSED
  (reclaim_dead + verifier via cells(), the Cheney scan via
  RegionScanCursor -- sieve another -2/-3.6/-6.6% at 16k/30k/60k,
  promoted-list trigger up to -50%; grep-verified no remaining
  runtime cell_at-in-loop; `cheney-scan-cursor-2026-07-11.md`).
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
  serialize #40 immediate atoms + #58 copy tax + this as ONE
  sequenced program, not parallel lanes.
- MEASUREMENT RULE (from the #57 re-size): raw-expression `-eval`
  micro-probes measure the erl_eval DOUBLE-INTERPRETATION tax (~33x
  on DREAM vs ~2x on OTP), not the target subsystem -- size probes
  from COMPILED fixtures only. The timer surface itself needs no
  lane (wheel 0.72% of the op; compiled marginal 2.17x = boxed-term
  churn, already owned by the term-model program below).
  `timer-insertion-blocking-2026-07-11.md`.
- Native-boundary payload copy tax (post-AEAD residual, 2.10x -> 1.5x
  path): Cow/zero-copy flatten_iodata for contiguous binaries +
  adopt-not-copy Term::binary(Vec) (term-model adjacent, sequence with
  immediate-atoms; task #58).
- Allocator flip: DECIDED NO-FLIP (final, 2026-07-10, under the
  delegated flip authority): the owed mix-compile re-check REPRODUCED
  mimalloc's -7.0% ins on that one macro row, but flat micro rows +
  uniform +5-14% RSS + a C dep lose to it; `alloc-mimalloc` stays a
  supported opt-in build flag for heavy-compile users. Evidence:
  `eod-battery-2026-07-10.md`. Re-open only if a future term-model
  change shifts the alloc profile materially.

Still queued behind wave 3:
- **gen_server per-hop machinery**: the ~55K-instruction `$gen_call`
  round trip; lane M's monitor/ref-lifecycle sub-lever is the first
  bite; OTP's gen.erl optimizations are the reference.
- **pending_wakeups preflip extension** (lane W follow-up): gen_server's
  request send routes through erlang:send/3 -> pending_wakeups (shared
  with timers/signals/monitors), which the W preflip does not touch;
  retype it to carry the hint + classify only plain user sends.
  Higher-risk, small payoff -- only with a fresh profile.
- **sieve alloc residual**: `tagged::view` tag-decode share -- routed to
  the type-specialization program (Type-chunk Step 2), NOT a standalone
  arena lever (Region::bump inline adjudicated below the small+safe
  bar; per-process resource flags rejected -- ~34 entry sites, missing
  one leaks an fd).
- Differential coverage for any lane above (from the absorbed handoff):
  real fixtures for ring send/receive, gen_server ping-pong, alias reply
  then demonitor, DOWN before alias reply, timeout zero/finite/infinity,
  signal-to-message conversion before AND after save-pointer advance,
  priority alias/message ordering, seq-trace token propagation.

## v0.7 Perf: dependency + typing tracks (specs in the repo)

- **NIF-surface perf floor (B7/B2/B3, ADOPTED 2026-07-10).** The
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
  Size S-M; a single lane. No benches exist today under any name
  (verified 2026-07-10).

- **Type-chunk plumbing** (design: `docs/perf/ideal/type-chunk-plumbing.md`).
  Step 0 (erly validation) MERGED to erly main; Step 1 (the dreamvm-ir
  side table: `operand_type_facts.get(ip, role)`, half-open bounds
  preserved, ~48B/entry sparse -- `runs/type-chunk-step1-2026-07-10.md`)
  LANDED 2026-07-10. Next: Step 2, the measured jit consumers
  (entry/first-use guard elision, range-based overflow elision; 2a-2c
  order in the design doc) + the version-trust gate (small additive erly
  change exposing the chunk version, adjudicated to land WITH the first
  consumer), then the trust-model.md amendment. A 5-10%
  instruction lever on already-admitted regions; explicitly NOT
  admission-widening in the first cut. Cranelift 0.133.1 + MSRV 1.94
  landed 2026-07-10 (run doc `docs/perf/runs/cranelift-0133-upgrade-
  2026-07-10.md`), so the JIT consumers build on the current toolchain;
  note the custom JITMemoryProvider fix stays BLOCKED (JITMemoryKind
  still private in 0.133.1 -- see the [Perf/JIT] relocation-overflow
  entry).

### v0.7 PERF-PARITY LEDGER

The measured state of record is `docs/perf/status.md` (re-baselined
2026-07-10 on the resized rows with per-VM boot subtraction). The
2026-07-05 snapshot table that used to sit here is RETIRED: it predates
the boot-subtraction discipline, the row resizing, and the 07-09/07-10
structural batches, and its ratios are not comparable to the current
baseline (e.g. it showed fib at 14x where the current baseline is
1.29x, and tailchain "interpreter-only 58x" where the current row runs
FASTER than OTP). Bullets below that cite pre-07-10 ratios inherit that
caveat: RE-ADJUDICATE against `status.md` + a fresh profile before
picking any of them up -- several may already be closed or reshaped by
the R2 seam / codegen-fat / cranelift work.

Current headline picture (see `status.md` for numbers): compute rows
are inside the old 1.5x bar and closing on ADR-0023 parity; the FAIL
set is the process rows (gen_server, ring, sieve residual) and the
mix-compile macro row; the lever map is "the scheduler-seam program"
above plus the Type-chunk / JIT dependency tracks.

- **[Perf/JIT]** General (non-self) tail-call JIT -- the `tailchain` 58.5x lever. A
  general tail-call chain (`a -> b -> c -> a`, non-self, cross-function) still runs
  entirely in the interpreter: the JIT compiles self-recursion (Shape-1) and SCC mutual
  recursion but bails the general tail-call to DEOPT, so the hottest BEAM idiom (state
  machines, `gen_*` loops) pays full dispatch. Compile the tail-call chain native
  (the S3e lever named in `quiet-host-measurement.md` Part A + `dreamvm-jit-cranelift.md`).
  Biggest single measured JIT lever after the readiness residual; benchmark-gated
  (criterion `jit_tailchain` + the `perf-throughput.sh` `tailchain` row).
- **[App-latency]** Meter-fix residuals: (a) switch attribution sampling from the standalone-aligned-node form to in-daemon `-eval`/cluster-rpc sampling into the live node; (b) an acceptance-tier N>1 WS-serving test so "0 errors at +S32" is CI-asserted, not just documented. See `docs/perf/experiments/meter-fix.md`.
- **[App-latency]** R6 serving half -- serving now CORE-SCALES (steal-on flipped 2026-07-05, `f2fa70a7`): 1584 -> 7562 rt/s at +S4 (4.77x off the +S1 floor), 0 errors +S{1,4,8}. Both halves (compute + serving) are steal-on-idle default. The remaining serving PERF gap is the dispatch cliff (channel `handle_in` interpreter vs BeamAsm, 15-29x) -- see the PERF-PARITY LEDGER above, not a scaling gap. See `docs/perf/status.md` + `runs/serving-scaleout-2026-07-05.md`.
- **[Substrate]** Cross-table process migration mid-flight -- LANDED + serving steal-on FLIPPED (2026-07-05). The decoupled per-process delivery (`decoupled_inbox.rs` + `loom_decoupled_inbox.rs`), the FIFO-safe migration + socket-follow, the `TrapWaiting`-future preservation, and the final monitor-route fix all landed; the daemon serving path now defaults `steal_on=true` (`DREAM_SERVING_STEAL=off` escape hatch). Serving core-scales (curve in the PERF-PARITY LEDGER). Only genuine residual: H6 general port-migration (migrating a process that OWNS a non-serving port) -- the serving socket-follow covers the serving case; re-file if a non-serving-port migration workload triggers it. See `docs/design/multi-scheduler-runtime.md` + `serving-multisched-stall.md`.
- **[Substrate]** ring / gen_server Gate-2 residual = the dispatch loop (`dreamvm-interp`, ADR-0018 dispatch-encoding/IR-count) + per-message `Term::copy_into` (`dreamvm-gc`/`-term`). Two follow-ups: per-slot `RwLock` reads are a real N>1 contention point (revisit with a multi-scheduler contention measurement); `Mailbox` remove-on-match is `VecDeque::remove(i)` = O(n) for a mid-queue match vs OTP's O(1) `erts_msgq_unlink_msg_set_save_first` (bites deep-prefix selective receive).
- **[GC]** Live-tagged x_reg root subset: both flip states root the full X register file; OTP narrows to the `live` operand, so DREAM over-conserves binaries in dead registers. ~19% sieve N=5000 lever; reinstate only behind a sound, independently-verified live-X source (the C12 `resume_live_x_extent` narrowing caused the GAP-9 UAF). See `c4-copying-collector.md` 9.11.15.
- **[GC]** Dispatch lever (interpreter) structural gap: the dispatch `match` tax + genuine-move clones (`op_move`, `gc_bif2` owned args). Stable-Rust encoding/IR levers exhausted; per ADR 0018 the structural residual is the JIT (`dreamvm-jit-cranelift`). See `docs/perf/status.md`.
- **[Term]** Refc-binary B-2: offset-sharing byte-aligned sub-binaries (`binary:part`/`split_binary` still copy the slice; the match context is already `Arc<[u8]>`-ready). Perf follow-on, behind a bench. See `experiments/arc-b-refc-binaries.md`.
- **[Process]** Signal-ordering chunk 4-5 residual (optional): chunk 4 -- a criterion A/B re-confirmation of the message hot path (`dreamvm-process/benches/inbox_recv.rs`); chunk 5 -- optional `.beam`-fixture breadth for arrival-order edge cases. See `docs/design/signal-message-arrival-ordering.md`.
- **[Process]** Newly-spawned process scheduling-latency tail: load-dependent + architectural (bounded park intervals + the 3-hop async steal/migration handoff stacking under core oversubscription). Re-measure on a clean/CI host before investing; the bounded ms-scale tail may already be acceptable. See `docs/design/multi-scheduler-runtime.md` (proactive wakeup-other poking).
- **[Observability]** `system_information:load_report/0` crashes the boot-driver watchdog: `erl_parse:parse_term/1` on the ~158K-token dump ~14s vs OTP ~34ms (the Gate-2 dispatch wall on `erl_scan`/`erl_parse`). The gen_server `load_report/2` path works. Tracks the dispatch lever.
- **[File I/O]** Async file I/O off the scheduler thread (currently blocks). Trigger: profiler shows file I/O blocking a scheduler thread. (Long-running I/O inside the host task already offloads to the tokio blocking pool via `BifReturn::Trap`.)
- **[App/OTP]** KA-4 -- native `file_server_2` as the SOLE file front door: retire OTP's `kernel_sup` `{file_server, start_link, []}` boot child + the interp `dispatch_file_bif` whole-file intercept together (sub-flips KA-4a/KA-4b). No correctness gap today (the native host installs only when `file_server_2` is unbound); gated on the perf bar measuring the double-path cost. High risk / low value. See `ka3-ka4-native-file-front-door.md`.
- **[Compat-tree]** Dispatch-loop perf wall (whole compat-tool tier): rebar3, Elixir/iex, typer/dialyzer boot through the same interpreter dispatch path; the usability floor is met, remaining is the Gate-2 ratio (~4.4-6.4x wall, ~2.6-5x RSS). Lever: the dispatch `match` tax + move/store/construct clones (`op_move`, `put_list`, `put_tuple`); hot workload `erl_scan`/`erl_parse`. Closing it un-ignores `dream_elixir_io_puts_matches_system` and unblocks `iex -S mix` / `mix test` / `mix release`. See `rebar3-empirical-investigation.md`.
- **[Observability]** Introspection residual -- SOLE remaining: `system_info(info)` (the ~1 MB `=memory`/`alloc_util` crashdump) stays honest-`badarg` in CONTINGENT; it needs the erts `alloc_util` allocator framework DREAM does not carry (mbcs/sbcs carriers, per-instance block/carrier counters) -- faking a diagnostic dump is the anti-pattern, red-guard-tested. Everything else the w19 census flagged is landed: `system_info/1` read-keys + `system_flag/2` setters (incl. `scheduler_bind_type` -- store/read/prior/normalise byte-faithful at N=1; only REAL OS-affinity thread placement, observable via `scheduler_bindings` at N>1, stays in the `+stbt` CONTINGENT), and the `system_info(loaded)`/`system_info(dist)` text dumps (rendered from the code-server `module_snapshot` + connected-peer mirror in OTP `break.c::loaded`/`dist.c::distribution_info` format, `%T`-quoted, `dist` nonode byte-identical). Handler: `dreamvm-interp/src/dispatch/runtime_system_info.rs`.
- **[Observability]** Trace-tool attach roadmap (ADR 0016 / observability design, O1-O8): `:dbg`/`:recon`/`observer_cli`/`etop` are IN, gated on match-spec evaluation + the IP-tracer port + cross-process `process_info`; the profiling collectors are ERLY-OWNED (future `dreamvm-bif-runtime-tools`); `:lcnt` is OUT (no OTP-shaped locks to count).
- **[Cold-start]** Gleam DIV-2: `erl -noshell -eval` short-lived evals ~1.2s DREAM vs ~0.1s OTP (Gleam CLI spawns 20+/build for toolchain discovery). Root: DREAM's boot-script executor runs the full `no_dot_erlang.boot` (21 instrs) where OTP's ERTS runs it natively ~100ms. Not correctness; folds into the cold-start / dispatch-ratio arc. Owner: `docs/perf/`.
- **[Design-debt]** Opcode coverage: the native-record opcodes (186-191) + `executable_line/2`/`debug_line/4` coverage-instrumentation now load and run; the sole remaining unsupported opcode is `set_tuple_element/3` (pre-OTP-29 `.beam` only -- zero impact on OTP-29 `erlc` output). Full audit `docs/process/coverage-status.md`.
- **[Perf/JIT]** JIT Tier 2 (type-specializing) ACTIVE: fixnum `+`/`-`/`*` + `<`/`>=` guards specialize over the tagged word (compute 1.63x on parscale). Forward remainder for the `unsafe-jit` default-on decision: a quiet-host net-win A/B (`jit-net-win.md`) + the recursion correctness cliff (`jit-recursion-deopt.md`). Live program in `docs/perf/experiments/`; scope in `dreamvm-jit-cranelift.md`.
- **[Perf/JIT]** JIT readiness residual (the leaf type-test cohorts + arity-shaped tests already lower with equivalence tests): data-access `Get*`/`Put*` need GC-touching alloc shims; steps 3-6 (GC safepoints, inter-function `CallOnly`/`CallExt` inlining, Tier-2 type specialization, scheduler hot-loop) are the large trigger-gated remainder -- the co-equal perf half of v0.7. Ordered list in `dreamvm-jit-cranelift.md` "Current state -> Gate-2".
- **[Perf/JIT]** Custom near-host `JITMemoryProvider` to eliminate the cranelift relocation-overflow flake at the root. cranelift-jit 0.131's x86_64 backend panics via `unwrap()` in `compiled_blob::perform_relocations` when a PC-relative relocation cannot reach its target (JIT'd code and the host symbol land >2 GiB apart under ASLR). The default `SystemMemoryProvider` mmaps each function independently anywhere in user address space; under parallel load the bad-placement rate climbs enough to surface in the dialyzer PLT build. Current handling: `finalize_definitions` is wrapped in `catch_unwind` (the panic converts to `JitError::FinalizePanicked` and the affected function degrades to interpreter-only), and a `FinalizePanicked` POISONS the `JitCompiler` so every subsequent compile on that scheduler thread degrades to interpreter (cranelift is not panic-safe; the shared `JITModule` cannot be trusted after a mid-finalize panic). Sound, but a perf cliff: a single overflow permanently disables the JIT on that thread. The proper fix is a custom `JITMemoryProvider` that sites every JIT'd byte within PC-rel32 reach of the host BIF shims (single contiguous mmap region reserved near the host binary via `MAP_FIXED_NOREPLACE`). BLOCKED on cranelift 0.131: the `JITMemoryProvider` trait is public but its `allocate` method takes the private `JITMemoryKind` enum, so external implementations cannot name the parameter type (still private in 0.133.1 latest). Options: vendor a patched cranelift-jit that re-exports `JITMemoryKind`, fork + expose upstream, or wrap cranelift's own `ArenaMemoryProvider` (which lacks an address-hint API) behind a pre-probe-and-prime trick. Test signature: `dream_built_plt_matches_otp_analysis` no longer flakes under parallel load (3+ runs, no `FinalizePanicked`).
- **[Perf]** `compile_pattern/1` (Aho-Corasick, implemented) -- measure against the bar when the perf sweep runs.
- **[Perf-rig]** Dist-throughput large leg vs live C BEAM: run `scripts/perf-dist-throughput.sh` with `PAYLOAD_LARGE >= 65536` against a live peer to confirm the rig completes across the fragmentation boundary (wire-format already proven by `dist_fragmentation_wire_format.rs`).
- **[Perf-rig]** Phoenix-under-load rig (Class-1, `scripts/perf-phoenix-liveview-load.sh`, 4 modes) -- saturation +S curve RE-MEASURED 2026-07-05 (`runs/serving-scaleout-2026-07-05.md`); still owed on a quiet host: the pingpong/fanout/presence modes + the HAMT large-map + X-register-scale triggers. Design `docs/design/remaining-perf-rigs.md` §2 (MANDATORY `systemd-run MemoryMax` + bounded counts, dispatch cliff makes heavy runs a box-killer).
- **[Perf-rig]** Class-1 saturation is the dominant application-throughput gap. POST-FLIP (2026-07-05): serving now core-scales (1584 -> 7562 rt/s at +S4), but at MATCHED `+S` DREAM is still 15-29x slower than C BEAM (e.g. +S4 7562 vs 139961 rt/s) -- the dispatch cliff carries into throughput-bound app paths (synchronous `pingpong` passes ~1.0x, RTT-bound). Lever = the channel `handle_in` dispatch path (interpreter vs BeamAsm) = dispatch-encoding/IR-count + the JIT + mailbox/copy. See the PERF-PARITY LEDGER above + `docs/perf/status.md`. (The old ~52-70x figure was the pre-flip steal-off floor and is superseded.)
- **[Perf-rig]** Class-1 fan-out residual is DISPATCH-bound not copy-bound (re-measured: fan-out+saturation moved ZERO after the large-binary copy fast path; payload is sub-64-B on-heap). Closing it needs the dispatch-encoding/IR-count + scheduler/mailbox lever. Follow-up: add a `--payload-size` knob to `ws-load-client` to exercise the share-eligible LARGE-payload fan-out shape (crate-source). Remaining measurement gaps (rig-extensions, not levers): headless-browser render, cross-node fan-out/presence measured single-node only.
- **[Multi-sched/R6]** io-strand / reader-starvation under heavy N>1: the io-reply migration-strand leg can lose a trailing `io:format` line. RE-ASSESS: the serving steal-on orphan (same cross-sched-under-migration family) was root-caused to a spurious `noproc` DOWN for a live migrated monitor target and fixed by the directory-authoritative monitor route; verify with a focused N>1 io-strand test whether that fix also closes this trailing-line drop, or whether it is a distinct io-reply-strand routing issue. `docs/perf/experiments/serving-multisched-stall.md`.
## v0.7 OTP-feature parity via erly-crate consumption

> **RE-BUCKETED 2026-07-11 (see the v0.7 SHIP LIST):** only
> hot-upgrade/`release_handler` consumption remains a v0.7-keep
> candidate (gated on erly Chain-A readiness -- steward check-in
> required); the trace/profiling clients move to v0.8; the
> dist-pool/net_kernel/code-host/crashdump items move to v0.8/v0.9.
> The entries below stay as the WORK RECORD with their wire-up
> pointers; the bucket tags above override their old v0.7 framing.

erly-consumption is the MECHANISM; each item lands OTP parity -> v0.7. **CRITICAL:
all erly-side work happens in an isolated erly git WORKTREE** (`git worktree add`
off erly main), built + tested green there, and merged to erly main ONLY when
verified non-breaking -- dreamvm consumes erly, so a half-broken erly main breaks
dreamvm builds. After an erly merge, update + rebuild dreamvm against it. Push erly
FIRST when authorized.

- **[Stdlib-coverage]** `net_kernel:dflag_unicode_io/1` -- ERLY-OWNED (route to `erly-net-kernel-tokio`) if a distribution consumer surfaces it.
- **[Hot-upgrade]** RE-GROOMED 2026-07-11 (Chain-A scout): hot-upgrade
  parity LANDED in v0.6 -- R1-R7 all green with committed NON-ignored
  probes (R3 = a real end-to-end `install_release` differential vs
  OTP), `erly-release`/`-relup`/`-appup` complete on erly main and
  consumed. The old "gated on erly Chain A" framing was STALE. The
  post-landing cleanup checklist (all small, DREAM-side): (1) the ONE
  code gap -- `restart_new_emulator` must fail loud with
  `{error, no_erts_upgrade_path}` and `restart_emulator` = clean halt
  (delegate to systemd/Docker; the decision is documented, the string
  exists in no code; size S, dreamvm-interp + daemon_cmd); (2) add
  `file:rename/2`+`file:make_link/2` to a release-handler smoke check
  (BIFs exist, R4 exercises the rename path; pure coverage, S);
  (3) the `code:atomic_load/1` cluster-semantics doc is ALREADY
  WRITTEN at `docs/design/cluster-atomic-load.md` (this entry's old
  filename pointer was wrong). The 3-node rolling-upgrade SMOKE is
  now executable (research thread #7, validation not build).
- **[Erly-consume]** Net-new erly crates to consume (each names its wire-up location): `erly-dist-pool-tokio` (async multi-peer pool+reconnect+fan-out -> `dreamvm-node`, solves auto-reconnect + `DistInboxRouter`); `erly-trace-events`+`erly-tracer-client` -> new `dreamvm-trace`; `erly-fprof/eprof/msacc/cprof/cover` async clients -> new `dreamvm-bif-runtime-tools`; `erly-crashdump` (already wired as `dreamvm-logging::emit_text` round-trip oracle -- forward step is the `emit_text` -> `erly-crashdump-encode` swap, see below); `erly-process-info-tokio`+`erly-system-info-tokio`+`erly-persistent-term-tokio`+`erly-global-tokio` -> `dreamvm-host-runtime`; `erly-anchor-tokio` (peer cleanup-on-disconnect, tracing teardown); `erly-net-kernel-tokio` -> `dreamvm-node`; `erly-code-host-core` -> `dreamvm-host-runtime`/new `dreamvm-bif-code-host`.
- **[Erly-consume]** Erly-side roadmap to track: `erly-io-lib` broken intra-doc links fail erly's `doc` preflight (`write.rs:36`, pre-existing) -- fix next erly session; `erly-etf` is erly's leading 1.0 candidate (`dreamvm-etf`+`-distribution`+`-bif-erlang`+`-loader` depend -- clean the thin wrappers before Hyrum's Law); `erly-sys` is the last unfinished ADR-0008 oracle (`sys:get_state`/`replace_state`/`get_status` depend); pick up `erly-code-blocking`/`erly-port-info-blocking` triplets when erly ships them rather than reinventing the codec.
- **[Erly-consume]** NOT-to-consume guard (preempt future questions): `erly-*-blocking` variants (DREAM is tokio); `erly-genserver-*`/`erly-supervisor-host-*` (would bypass interp + break BEAM-compat); `erly-erl-ast`/`-rewrite`/`-core-erlang`/`-spec*`/`-types*` (static-analysis; only if Tier 2 JIT triggers); `erly-cluster*` full surface (control-plane, DREAM is a participant); `erly-mnesia`/`-dets`/`-disk-log`/`-ets-snapshot` (offline file readers).
- **[Erly-frontier]** OTP-feature -> erly-crate routing map (route newly-surfaced OTP gaps here as worktree chunks): `:erpc`/`rpc:call/4` -> `erly-rpc-tokio`; dist small-msg RTT lever -> `erly-rpc-tokio`/`erly-erldist-tokio` (bound by async round-trip machinery not encode); `:fprof`/`:eprof`/`:msacc` -> respective erly crates; `erl_crash.dump` gen -> `erly-crashdump`; `release_handler` -> `erly-release`; cluster ops -> `erly-cluster*`; `system_info`/`process_info`/`port_info`/`sys`/`net_kernel`/`global`/`persistent_term` cross-node -> respective `erly-*` crates; NodeSubstrate convergence -> `erly-node-substrate*`/`erly-supervisor*`/`erly-genserver*`/`erly-app-runtime*`; `erly_symbols::Pid` atomicity -> `erly-symbols`.
- **[Perf-rig]** Dist small-msg throughput lever is ERLY-OWNED: small leg on the bar boundary (median ~1.45-1.47x, host-noise-dominated). DREAM-side per-message encode/copy measured + REJECTED (no movement); the 8-byte RTT is dominated by the async round-trip (oneshot channel-hop + `select!` loop + syscalls, p50 ~16us). Lever lives on the erly async RTT path; the wire-identical zero-copy `send_into`+reused-read-buffer cleanup is on erly branch `perf-dist-small-msg-zerocopy` (merge on efficiency merits, not as the small-msg fix). `docs/perf/status.md` §4.

## v0.7 Crypto / PKI completeness (reclaimed from CONTINGENT under no-surprises)

The remaining crypto/`public_key` residual (the mainline OpenSSL-backed surface is
implemented; scrypt + PKCS#12 are parity-by-absence -- OTP 29's `crypto`/`public_key`
export neither):
- **[Crypto]** BACKEND-LIMITED exotic tail -- **SOLE OPEN RESIDUAL: SLH-DSA** (FIPS 205, the 12 `slh_dsa_sha2_*`/`slh_dsa_shake_*` sets OTP 29 lists). Everything else in the exotic tail is closed (ADR 0026 `pure-Rust OR +C`: the DEFAULT-OFF `c-openssl` feature covers brainpool/binary-EC/Ed448/DSS-DSA; ML-DSA + secp256k1 are pure-Rust default -- none hit by standard OTP/Elixir/Phoenix; `git` for the disposition). SLH-DSA is DEFER-with-evidence, NOT routed to C: the pure-Rust `slh-dsa` crate is pre-release (`0.2.0-rc.5`, exactly where `ml-dsa` sat before its stable `0.1.1`) and `openssl` 0.10 exposes no safe SLH-DSA binding (would need raw unsafe `openssl-sys` EVP FFI, refused for an alg nothing uses). Closes on the `slh-dsa` stable release (pure-Rust, default build), same rule that shipped ML-DSA. Ed25519ph = parity-by-absence (OTP exposes no prehashed-EdDSA path).

## v0.7 other OTP-parity gaps reclaimed from CONTINGENT (no-surprises)

COMMITTED v0.7 work -- standard/pinned OTP 29 SUCCEEDS here, so the old
"fix-on-trigger / promote-per-consumer" framing is dropped. The `re`
exotic-PCRE2 + newline residues closed under ADR 0027 (the `c-pcre2` feature
shipped); the remaining items below carry substrate blockers (the erl_debugger
xreg-saving stack-frame substrate, the custom-epmd advertised-creation seam).

Networking / distribution (OTP 29 esock is default-on; OTP ships ssh) -- `[Network]`:

- **[Dist]** `-epmd_module Mod` residual: the custom-module dispatch (start_link/register_node/port_please/address_please via the native-callback primitive) works for the boot listen/connect path, and the post-boot OUTBOUND-dial scheduler pump is wired (`maybe_pump_dial` at the serve-loop seed dials, reconnect, `wait_sync_nodes` barrier, and post-boot connect requests). SOLE remaining: the inbound-handshake ADVERTISED creation stays at the bind-time placeholder -- adopting the `register_node` creation there needs an erly `DistListenerNoEpmd::set_creation` seam (erly pool).

Debugger / coverage completeness:

- **[BIF-erlang]** `kernel:erl_debugger` substrate residual: core attach + line-breakpoint auto-hit/suspend/resume + `breakpoint/3` badkey taxonomy landed (`erl_debugger.rs`, `op_line_marker`). Two substrate-blocked pieces remain: (a) suspended-process register / stack inspection -- `stack_frames/2`, `peek_stack_frame_slot/4`, `xregs_count/1`, `peek_xreg/3` need an xreg-saving stack-frame substrate DREAM does not keep; (b) `breakpoints/1,3` + `breakpoint/3`'s `{unsupported, Module}`/executable-line discrimination need a `+beam_debug_info` `debugger_flags` + executable-line table (DREAM drops it). See `dreamvm-bif-erlang/src/erl_debugger.rs` module doc.
- **[BIF-coverage]** Drive the DREAM-notsup-but-standard-OTP-succeeds count to (and keep at) ZERO -- and the no-surprises bar is RUNTIME success, not just BIF-surface presence, so this drives BACKEND completeness too. Surface via `cargo xtask bif-gap-sweep` (interp-aware via `INTERP_DISPATCH_BIFS`; the sole surface residual `wxe_util:queue_cmd/16` is out-of-domain wx-GUI); implement-or-classify whatever the crypto/`public_key` exotic-curve+PQC tail and stdlib per-module residuals surface (`re` PCRE2 + `{newline,cr|any}` closed under ADR 0027's `c-pcre2` feature); rerun on OTP bump (update `INTERP_DISPATCH_BIFS` if an intercept changes).

# v0.8 -- Rust<->BEAM interop + test-suite work

> **Interop QoL placeholder.** The Rust-side interop ergonomics and the "runs on
> DREAM but not BEAM" novel surface fold in here later from the owner's large
> out-of-backlog design set. No concrete bullets yet; the live v0.8 content below
> is the test-suite work moved out of v0.7.

## TOP: acceptance-suite parallelism / developer velocity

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
v0.6/v0.7 product gate), but it taxes every merge.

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

## Test-suite work (moved from v0.7)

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

# v0.9 -- DREAM-only high-value + pre-1.0 polish

- **[Deployment/AOT]** BUILD-TIME AOT of the embedded stdlib + app
  `.beam` (steward-adjudicated direction, 2026-07-11): once Gate-2 A1
  (load-time module coverage over the code-index dispatch table)
  lands, add a `dream build`-time producer that compiles the embedded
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
  high-value form is APP-CODE sidecars (`dream build` emits a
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
- **[Design-debt]** `apply_fun` trap+resume substrate: fitting BEAM process-yield into Rust async is lossy -- design review at the next substantial substrate touch. `BifReturn` (`Term`/`Trap`/`ApplyFunCall` x `Result` = 4 shapes) fragility -- reassess whether the trap + apply-fun paths should surface differently (the NativeOutcome fold is the live vehicle).

# CONTINGENT -- fix-on-trigger (NARROWED: non-surprises only)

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
ops/packaging tooling). Everything that was "OTP succeeds, DREAM notsup/badarg/
stub" moved to v0.7 under the no-surprises rule.

- **[Term]** Narrow-`Term` N4 (bignum/float boxing perf guard, ADR 0013) -- gate on the perf bar. Read ADR 0013 + `narrow-term-n3-playbook.md` before any Term-rep change (they serialize).
- **[Term]** `erts_debug:flat_size/1` large-map (>32-key): atom-keyed HAMT geometry is non-reproducible (OTP hashes the raw tagged Eterm = an atom-table index, which differs from DREAM's). Returns a faithful flatmap-shaped lower-bound; documented limitation in `erts_debug.rs`. If a consumer ever needs closer values, OTP's own `HASHMAP_ESTIMATED_HEAP_SIZE` (~3.8*N) is the approximation; value-typed-key maps ARE reproducible but only via a ~500-line `make_internal_hash` port -- disproportionate for a debug BIF.
- **[Dist]** `erts_link_dist_insert` failure window: OTP sends `link_exit_noconnection` if the dist-link insert fails on a mid-spawn disconnect; DREAM's `dist_links.insert` cannot fail. Degenerate race, note-only.
- **[GC]** Per-BIF allocation budget: OTP-faithful as-is -- a single mega-allocating BIF (`lists:seq/2`) is not interrupted, mirroring OTP where the BIF's own `HAlloc` is the only in-BIF GC point. An additive-beyond-OTP single-tenant-resilience feature; promote only with a real driver. See `reduction-cost-model.md`.
- **[BIF-erlang]** `phash2` for Resources (DREAM-additive; stable zero hash preserved) -- promote when a consumer observes a collision gap.
- **[Observability]** `system_info(info)` text dump -- OTP's ~1 MB crashdump-style `=memory` + per-allocator `alloc_util`/`alloc_util` block/carrier breakdown (`erl_bif_info.c` `am_info` -> `info` binary). BLOCKED on substrate DREAM does not have: the ERTS `alloc_util` allocator framework (`mbcs`/`sbcs` carriers, per-instance block/carrier size counters). DREAM allocates via Rust's global allocator with no per-allocator carrier accounting, so the numeric memory breakdown cannot be reproduced faithfully -- and a partial/fabricated diagnostic dump is worse than an honest `badarg` (an explicit anti-pattern). Kept honest-`badarg`, red-guard-tested (`runtime_system_info.rs::info_dump_remains_badarg`). Its sibling text dumps `system_info(loaded)` + `system_info(dist)` ARE landed (their underlying data is reachable). Trigger: DREAM grows an `alloc_util`-shaped allocator instrumentation layer. Handler: `dreamvm-interp/src/dispatch/runtime_system_info.rs`.
- **[Stdlib]** json atom-keyed map encode order follows DREAM's term order, not OTP's non-portable atom-table-index order (pinned `known_divergence`; binary- and integer-keyed maps match byte-for-byte). Promote per consumer.
- **[Stdlib]** `maps:filter/2` iterator arg -- native fast paths for `map/2`/`filter/2`/`fold/3`/`foreach/2`/`filtermap/2` were dropped (auto-load through `maps.beam` works). Promote when the perf bar measures it.
- **[Stdlib]** `OTP_VERSION` file at install root for release tooling (`mix`/`kerl`/`mise`/`asdf`) -- folded into the CB-4b install layout (`compat-binary-install-and-arity.md` section 2.2). Packaging.
- **[Stdlib]** Native coverage COLLECTION (OTP 27+ `code:get_coverage`/`set_coverage_mode` + per-line counters): the `executable_line`/`debug_line` opcodes load + run but bump no counter. The `cover` module reports correctly via the form-patch fallback (so `mix test --cover` / rebar3 cover have no app-facing gap) and the BIF surface byte-matches the oracle -- the missing piece is the native counter substrate. Becomes v0.7 if the native `code:get_coverage` path is ever observably wrong for real tooling.
- **[Stdlib-datastruct]** `rand:` handler-map closures + `max` key: the handler map omits the `next`/`uniform`/`uniform_n`/`jump` fun values (cannot mint callable funs from the BIF surface) + adds a `max` key to the 58-bit algs. Data fields match; unrepresentable until the BIF surface can mint fun values. The seeded-reproducibility spine is faithful.
- **[App/OTP]** `global:trans`-serialised concurrent multi-app takeover races: a rolling upgrade across 3 nodes + net partition + heal needs cluster-wide `global:trans` serialisation. A future `global`-host (C10) conformance item, not a NodeSubstrate seam gap. See `release-handling-and-dist-applications.md`.
- **[pg]** Formalized dist-acceptor-wire oracle for the native `PgHost` dist acceptor (Z3 scope boundary, `dreamvm-bif-pg.md:209-213`), deferred behind C5 (TLS dist) + D3 (canary/rollback). Real cross-node pg wire behaviour is already covered without it, and the native `PgHostBifDispatch` is deliberately unwired (wiring would shadow working `pg.beam`). Promote only if the native substrate path is revived; else retire with it.
- **[mnesia/test-env]** `mnesia_dist` env-specific loopback-heal TEST blocker (NOT a parity gap): `two_node_mnesia_add_table_copy_set_master_partition_matching_otp` (`mnesia_dist`, `#[ignore]`d) times out at the kill9->restart->rejoin HEAL on this box's partially-capable loopback. Scoped narrowly to the kill9/restart/rejoin path: every non-heal 2-node shape (cluster form, replicated placement, `add_table_copy`, and -- NEW -- `mnesia_frag` `node_pool` multi-node fragment distribution via `two_node_mnesia_frag_distributes_matching_otp`) forms + differentials green on this box. Fix-on-trigger: investigate loopback epmd-pinned-rejoin timing or tighten the self-skip. `docs/design/mnesia.md`.
- **[Compat-tree]** CB-4b (FHS/`$ROOT` install layout, de-emphasised -- a test PATH dir suffices; a real installer is packaging) + CB-4d (`erts-<vsn>` shim) + CB-6 (`erl_call` subcommand over `erly-rpc-tokio`, ERLY-owned; ships no io-server per the remsh forward-constraint above). Benign residual: the `+s*/+h*/+r*/+z* <val>` / `+pc`/`+pad`/`+c true` families consume a token in `erlexec` but the shim's positional scan treats them as arity-0 (shell-decision + classifier neutral; VM-flag application is delegated to `dreamvm_config::parse_vm_flags`) -- widen the `+` table only if a consumer needs it.
- **[Compat-tree]** P2 own-sub-design tail: CB-7 `heart` native helper, CB-8 `run_erl`/`to_erl`, CB-11 asdf/mise plugin (`gleam` is external -- DREAM provides the targets, smoke after the launcher seams). NB the v0.7 slices of this cluster are CB-9 DT-6 full-PLT *perf* (erts build ~525x C BEAM on the interpreter, `dialyzer-typer-compat.md`) + CB-10 ct_run's active DT-CT-2..5 differential sequence (`ct-run-compat.md`, gate B-CT-IOFMT section 10).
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
- **[Network]** `gen_sctp:*` -- CONTINGENT parity-match: the mise-pinned OTP 29 itself returns `{error,eprotonosupport}` for `gen_sctp:open()` (no SCTP in the build/kernel), so DREAM matching `notsup` IS parity, not a surprise. Ensure DREAM returns the SAME error shape (`{error,eprotonosupport}`). Move to v0.7 only if the reference OTP ever ships SCTP.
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

- **[Research-lead]** Standing research threads (dispatch when `plan.md` Now/Up-next + backlog thin): (1) stdlib coverage sweep vs OTP 29.0.1 `erts/preloaded`+`lib/stdlib`+`lib/kernel` (cumulative); (2) tooling-persona first-day flow `mix new`/`deps.get`/`iex`/`test`/`release`; (3) observability smoke `observer_cli`/`:dbg`/`:recon`/`:fprof`; (4) Phoenix-feature loop channels/sessions/ecto/presence-churn (`docs/process/phoenix-feature-investigation.md`); (5) OTP-version-bump dry run; (6 = perf-workload measurement sweep, now the `docs/perf/` program); (7) cluster-ops smoke -- rolling upgrade / partition-heal / drain / add-remove (`docs/process/cluster-ops-smoke-plan.md`, gated on Chain A); (8) rebar3/hex loop -- `shell`/`eunit`/`ct`/`release` not yet exercised (`docs/process/rebar3-empirical-investigation.md`, `REBAR_OFFLINE=1`); (9) dialyzer/typer (`docs/design/dialyzer-typer-compat.md`); (10) Common Test via `ct_run` (`docs/design/ct-run-compat.md`); (11) stress/soak S1 1h/S2 8h/S3 24h (`docs/process/stress-soak-plan.md`) + fast VM-core companion `scripts/soak.sh` (`SCALE=quick|full`) + `scripts/soak-dist.sh` (2-daemon cluster churn, `ROUNDS=N`) + `scripts/soak-gc-dialyzer.sh` (GAP-9/11/14 rootset ladder); (12) migration-doc smoke (pre-1.0).
- **[Methodology]** Standing design lessons (bias future decisions): smoke-test-discipline pulls UX concerns earlier than the empirical loop; multi-scheduler-readiness audit on each substrate change; minimal-daemon rigs catch substrate bugs in minutes; intercept fewer things (each ssl/gen_tcp/logger/io intercept is a future divergence + can mask a missing fixture -- try removal against a VM with the OTP modules preloaded; each intercept declares its trigger-to-remove); "no internal consumer yet" is not a valid deferral for BEAM-compat behaviour (audience is real `.erl`/`.ex`/Gleam `.beam`); sync `Handle::block_on` in a BIF body freezes every process (std::net for sync, trap_io for async); wholesale rewrites must grep-forward existing fixes + the fix should pin a unit test; a bad BIF in a supervised process cascades as "WS silent 60s" (match-spec gap -> badarg -> rate-limited restart loop, looks like a flake); test-fixture identity must be cluster-unique (`node()`/`system_time`, not per-VM `unique_integer`); LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses the channel auto-forward (assert on rendered diff, not the broadcast shape); any "X diverges from OTP" observation must cite the OTP source line before opening a fix chunk (several prior ones were misdiagnosed).
- **[Standing]** Erly drift watch: `../erly` changes under us; accommodate minimally DREAM-side, route genuine erly concerns to the erly workspace.
