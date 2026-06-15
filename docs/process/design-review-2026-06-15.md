# Design review -- 2026-06-15 (end of the empirical-loop / erly-bump session)

Reflective pass over the design issues + latent bugs surfaced across the
session, with the actionable items routed to the backlog. Written so a
fresh session can pick up. Ordered by leverage.

## 1. HEADLINE: the flip-ON ownership-boundary escape class is NOT closed, and only ONE boundary has a systematic guard

**The class.** Under the shipped default flip-ON (`unsafe-arena`) copying
collector, `Term::clone` / `clone_word` is a **share** (cons word-copy +
boxed-`Arc` strong-count bump), NOT a deep copy. Any `Term` that crosses an
ownership/GC boundary -- where the term must outlive the producer's
collectable arena -- MUST `copy_into` the destination (or an off-heap
arena), never `clone`. A `clone` at such a boundary shares cells that the
producer's (or a reader's) next GC relocates/reclaims -> a **nondeterministic
use-after-free, visible only under flip-ON + a GC at the wrong moment, and
only catchable with ASan**. (flip-OFF / `--no-default-features`: `copy_into`
== `clone`, so the bug is invisible there -- which is why the differential
oracle reference build never sees it.)

**This session fixed FIVE instances of this one class**, each a different
symptom before being recognized:
- GAP-9: live `x_regs[12..16]` dropped from the GC rootset (C12 X-reg
  narrowing) -> dangling register after promotion. (dreamvm-sched rootset)
- dist-churn SIGSEGV: a remote-send payload built in the sender's young
  region, parked on a table-global queue, shared not copied -> dangled when
  the sender exited. (detach-at-park + GC rootset)
- ETS read copy-out: `select`/`tab2list`/`match`/`foldl` returned table
  objects via plain `clone`, sharing the table's off-heap cells into the
  reader -> the reader's GC reclaimed them -> `select` read empty while
  `lookup` (which copied out) found the row. (the `global:registered_names`
  symptom)
- `bs_get_tail`: the match-context clone shared + was mutated in place,
  leaking an advanced binary offset into the next function clause (the
  HPACK/HTTP-2 P0).
- spawn args (`set_args`): a `Boxed::Fun` arg shared across the spawn
  boundary under a single Arc count.

**The C4 doc over-claims.** `docs/design/c4-copying-collector.md` §3 states
"DREAM **already copies** at every one of these boundaries today" and
§9.10.1 says "the term-escape long tail are CLOSED." Both were
over-optimistic -- the five above were found AFTER those claims. The class is
a **recurring long tail**, not closed.

**The asymmetry that's the actual design fix.** Of all the boundaries, only
ONE is safe *by construction*: the **signal** boundary. `Process::push_signal`
(process.rs:1961) calls `Signal::detach_terms()` on every push at the single
enqueue choke point -- so no signal-push site can forget to detach. Every
OTHER boundary relies on scattered, per-call-site `copy_into`/detach:
- message send: `deliver_send` remote arms call `detach_remote_msg` manually;
  `push_with_token` calls `copy_into` -- multiple sites, no single guard.
- ETS: now copies in (`insert_one`) AND out (the scan family) -- but as two
  separate manual disciplines, not one enforced API boundary.
- dist payloads, exception reasons, spawn args, the apply-fun continuation:
  each a manual `copy_into`/detach at its own site.

A future change -- a new boundary path, or someone "optimizing" a `copy_into`
back to a `clone` -- silently reintroduces the bug, and it ships (flip-ON is
default) as a nondeterministic ASan-only UAF.

**Recommendation (filed in backlog as the escape-audit item):**
1. **Re-open the escape audit** -- the "CLOSED" claim is false; enumerate
   EVERY ownership boundary and confirm each copies (the choke points:
   `deliver_send`/mailbox push, cross-sched signal, ETS read+write, dist
   send, exception raise, spawn intent, the apply-fun/HO-BIF continuation,
   process-dict if it ever escapes, monitor/link reason delivery).
2. **Converge boundaries onto single choke-point guards** like `push_signal`
   -- e.g. make the mailbox/`deliver_send` push auto-`copy_into` the receiver
   (so message send is safe by construction), and treat the ETS table as the
   owner of copy-in/out at its API surface. Fewer places to forget.
3. **Add a debug-build invariant checker** -- analogous to the existing
   `check_wedge_invariant` (sched) and the `DREAMVM_GC_VERIFY` /
   `debug_dangle_tripwire` (gc) -- that detects a cross-boundary shared-arena
   pointer (a term in a destination structure whose cells live in a *different*
   process's collectable arena). Turns the next regression from a
   nondeterministic production UAF into a deterministic test failure.

This is the single highest-leverage design item: it converts a recurring,
ships-by-default, ASan-only bug class into a structurally-prevented one.

## 2. Boot-driver "retry on Drained" special-case accretion (+ B-CT-TSSPIN)

The synchronous boot driver (`-s`/`-run`/`-eval`/escript path,
`dreamvm-sched` boot_executor / `drive_until_exit`) has grown an ad-hoc list
of "the run queue drained but a process is merely parked on an external
condition, not actually done" special cases -- retry-on-`Drained` for: trap
futures, sockets, ports (added this session for `os:cmd`/rebar3), and the
receive-timer wake. Each was a separate point-fix. **Design smell:** the
"is the system genuinely quiescent vs just waiting on external IO/timers?"
question is answered by an enumerated retry list that grows with each new
parked-on-external shape. A unified predicate ("any process is parked on an
unresolved external condition -> not done") would close the class.

Related OPEN bug **B-CT-TSSPIN** (filed): `test_server`'s timetrap watchdog
**busy-spins** (Runnable with an empty mailbox, burning the slot budget)
instead of parking on its `receive...after` -- a true infinite spin, the sole
remaining Common Test MVP gate. This is the inverse failure (a process that
should park but doesn't) and likely shares root cause with the receive-timer
handling. interp/sched.

## 3. Test-fixture boundary-coverage discipline

Multiple "passes while broken" blind spots this session, all the same shape:
a fixture too small/simple to exercise the boundary the bug lives at.
- zlib inflate: the 19-byte test passed while >4096-byte output truncated
  (GAP-R1) and reused-stream multi-chunk panicked (GAP-R3).
- `bs_get_tail`: the same-module match test passed while cross-module leaked.
- `ets:foldl`: the same-module/inline fold passed while the tail-call /
  cross-module / deep-accumulator path corrupted (GAP-11/14).
**Discipline note (for test-discipline.md / the stewardship test doc):**
real-fixture tests must exercise the BOUNDARY -- size > one buffer,
cross-module, multi-iteration / multi-chunk, non-owner reader, deep
accumulator -- not just the happy single-unit case. A fixture that fits in
one buffer / one module / one iteration is a "passes while broken" trap.

## 4. Already-escalated / known design items (status, not new)
- **Gate-2 dispatch cliff** -- the v0.6 perf bar on throughput-bound app load
  (~26x single-thread) is blocked on a Daniel-level bar-reframe-vs-rearchitect
  decision; every v0.6-scoped dispatch lever is exhausted + proven
  insufficient (threaded-dispatch NO-GO). See
  `project_v0_6_gate2_recalibration_adr_0017_0018` (memory) +
  `docs/design/threaded-dispatch-feasibility.md`.
- **Multi-scheduler scales negatively with cores for serving** -- static
  placement; spawn-placement + IO-process migration both re-break serving
  (socket reactor binding). R6 design; gate-orthogonal (the dispatch cliff is
  the ceiling anyway). `docs/crates/dreamvm-sched.md` R6 plan.
- **Exact X-register rootset vs perf** -- C12 (narrow X rootset) was reverted
  for correctness (GAP-9), costing the ~19% sieve lever; a *sound* exact-live-X
  source (interp lowering) would reclaim it. Backlog perf item.

## 5. Concrete OPEN bugs already filed in the backlog (for the next session)
- **B-CT-TSSPIN** -- test_server timetrap busy-spin (CT MVP gate). interp/sched.
- **rebar3 compile closure-env GC defect** -- an lc-fun reads the captured env
  *string* instead of the closure under rebar3's deep-boot heap state;
  not reproducible in isolation; GC/term-tier closure-rootset suspicion
  (the apply/2-via-call_fun half is fixed). This may itself be another
  instance of finding #1.
- **GAP-R4** -- `{spawn,Cmd}` port data is always a binary even in list mode
  (OTP gives a charlist); rebar3 LICENSE-author comes back empty. Non-blocking.
- **`erlang:system_info(creation)`** -- flips `global_converge.rs`
  `EXPECT_CONVERGENCE` to true (global cross-node already resolves
  `whereis_name`; this is the last probe assertion). BIF surface gap-fill.
- **CLI `--epmd-address` parity** -- `cluster ping`/`nodes`/`status` lack the
  flag `cluster global-converge` has; can't probe an embedded-EPMD cluster.

## Routing
The actionable design items (#1 escape-audit + choke-point convergence +
debug checker; #2 boot-driver-drain unification) are added to
`docs/process/backlog.md` as forward-looking open entries. The C4 doc's
over-optimistic "long tail CLOSED" claim is corrected to point here. Items in
#5 were already filed during the session.
