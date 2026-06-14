# DREAM plan

The rolling plan: *Now* plus the immediately-next item. Past items
are pruned; the doc stays small because the loop reads it every
session.

The **durable queue** -- decided-but-not-yet-done work behind *Now*
-- lives in `backlog.md`, not here. **Per-crate engineering detail**
lives in each crate's `docs/crates/<name>.md`. This doc carries
neither; it names the current work-unit and points at the others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem,
not a reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the milestone.
- *Last completed* is **capped at one item** and overwritten on
  each chunk completion -- not appended to. The git log is the
  canonical history.
- A "chunk" is the DoD-reaching unit, not the commit.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty section after a commit means the loop was not
  followed.
- Queued work behind *Now* goes to `backlog.md`. *Open questions*
  is for genuinely-undecided items only.

## Where DREAM is

**v0.5 shipped.** Phoenix LiveView clustered (3 nodes, PubSub +
Presence, TLS, hot reload) passes on `main`. The headline
acceptance is green.

**v0.6 is the current target.** Production-grade BEAM replacement:
full OTP parity (no known incompatibilities), comparable-or-better
performance vs C BEAM on the named workloads, empty BEAM-shaped
backlog. 1.0 follows v0.6 per ADR 0007. See
`docs/design/02-roadmap.md` for the full v0.6 scope and
`docs/process/backlog.md` for the v0.6 work queue.

The v0.6 backlog was reshaped from the audit; ~200 cross-cutting +
per-crate items grouped into clusters (substrate / GC + reduction
model / term repr / distribution / process model / BIF surface /
stdlib BIFs / network+TLS / crypto / file I/O / code loading / ETS /
OTP application / port / compat-binary tree / observability / test
discipline / reduction-cost model). Some items are CONTINGENT on
the perf bar (JIT Tier 2, X-reg scale, CATree ETS, etc.); some are
explicitly OUT (multi-tenant, WASM, embedded, OTel stack).

## Now

**The v0.6 keystones: build the C4 copying collector (still open), and
boot `file_server_2` through the kernel supervisor (Chain-A AC boot --
NOW LANDED, item 2).** The substrate arcs (narrow `Term`, multi-scheduler
runtime, the NodeSubstrate seam, the observability surface) substantially
landed; the v0.6 readiness audit (`docs/process/v0.6-readiness-audit.md`)
is the authoritative inventory of what is done vs what remains. The C4
collector leads; the Chain-A gate is recorded as landed below for the
R-series sequencing:

1. **C4 copying collector (`docs/design/c4-copying-collector.md`, S0-S5).**
   The cons-cell slab pool (allocation half) is in. The *collection*
   half: **S0 (rootset), S1 (copy-into seam), S2 (the isolated Cheney
   kernel), S3a (the scheduler arena seam), and S3a' (the slot-stable-arena
   prerequisite) are LANDED.** S2 is the reachability-tracing copying
   kernel behind `unsafe-arena` (default OFF) -- `Region` / `evacuate` /
   the two-cursor `cheney_collect` scan / `bulk_reclaim` in
   `dreamvm-gc::collector`, over the raw-cons primitives (`ConsPtr`, the
   `TAG_MOVED` forwarding mark, the region-private `Slab`) in
   `dreamvm-term::arena_kernel`. ISOLATED (NOT wired to the live GC) +
   Miri-gated (copy-once / improper / 50k deep / multi-slab / dead-cells /
   cyclic, all GREEN). S3a installs/clears the per-process `Region`'s
   `current_arena` pointer on context-IN/OUT.

   **S3a' (the slot-stable-arena prerequisite) is now LANDED -- the
   section-8.1 blocker is CLEARED.** The young `Region` is now
   `Box<Region>` on `ProcessHeap` (section 8.1 option B): the boxed arena's
   heap allocation is move-stable, so a mid-slot `ProcessTable` rehash (or a
   migration-via-inbox `Process` move) memcpies the `Box`'s pointer and
   leaves the `Region` put. `young_region_ptr` returns the heap address
   (`&raw mut *self.young_region`); `dreamvm_gc::region_is_empty_via_ptr`
   is the typed deref side (`dreamvm-term` cannot name `Region`). A
   rehash-survival test (`dreamvm-process::boxed_young_region_survives_table_rehash`,
   behind a `dreamvm-process/unsafe-arena` passthrough) forces the exact
   `HashMap` rehash the blocker named and asserts the pointer is unchanged +
   still derefs -- Miri-green; reverting to an inline `Region` fails it (the
   address moves), so the `Box` is load-bearing. SAFE + INERT with the flip
   OFF; ADR-0014-preserving (the PCB stays by value, one field gains a heap
   box); the default build is byte-identical.

   **S3b C1 (the `Region` layer move) and S3b C1.5 (the boxed-interior
   trace) are LANDED; S3b C2 (the atomic flip) is the next build.** C1 moved
   `Region` (+
   `region_is_empty_via_ptr`, + the new `region_bump`) down into
   `dreamvm-term::arena_kernel` (layer 4), leaving the Cheney scan
   (`evacuate`/`cheney_collect`) in `dreamvm-gc::collector` importing the
   relocated type. SAFE + INERT (both behind `unsafe-arena`, default OFF;
   `cons_alloc` does not yet consult the arena), `check-layers` green (no
   upward `dreamvm-term -> dreamvm-gc` edge -- SE-1 resolved), the default
   build byte-identical. **C2 was BLOCKED on a fifth coupled component the
   four-component model omitted: boxed-interior cons scanning.** A boxed
   payload (`Tuple`/`SortedMap`/`Fun`/`HamtMap`) can hold cons Terms whose
   cells are arena-resident (the ubiquitous `{ok, [1,2,3]}` /
   map-with-list-value shape, reachable only *through* the box); the
   implemented `evacuate_word` skips boxed words (`ConsWord::Other => word`),
   so under the flip those interior cons would be bulk-reclaimed while the
   still-RAII box dangles -- a use-after-free.

   **C1.5 LANDED it (`docs/design/c4-copying-collector.md` section 9.9), as
   its own SAFE + INERT precursor, NOT inside the atomic C2.** The
   boxed-interior scan-and-rewrite pass adds an
   `arena_kernel::visit_boxed_interior_slots` mutable-interior primitive
   (hands the collector each interior `Term` slot as `&mut`; recovers
   `&mut Boxed` via the existing `boxed_mut`; visits `Tuple` elements,
   `SortedMap` keys+values via the new `pub(crate) entries_mut`, and `Fun`
   env), extends `evacuate_word`'s `TAG_BOXED` arm to recurse into the box
   (the box is NOT moved -- it stays RAII-owned; only its interior cons
   relocate; the word is returned unchanged), and adds a scan-local
   visited-set so a shared box is walked once (SE-9; the analogue of OTP's
   `IS_MOVED_BOXED` short-circuit for a box DREAM does not move). The boxed
   walk is iterative (an explicit work-stack), not recursive -- a
   pathologically deep `{{{...}}}` nesting must not overflow the Rust stack
   (the section-9.9.1 contingency, made the default; a 10k-deep test proves
   it). Termination rides the existing cons forwarding mark (every interior
   cons is forwarded-once). Miri-green (no UAF / double-evacuate / aliasing /
   provenance violation) on the boxed trace, SE-9 shared-box, nested
   recursion, deep nesting, and the HamtMap no-op; `cargo test --workspace`
   green with the feature OFF, the default build byte-identical.

   **The HamtMap showstopper is DECIDED = option (a):** HamtMap keys/values
   take the non-arena `Box`-RAII cons form (off-heap), mirroring the
   ETS/persistent_term treatment (section 3.3), so HamtMap interiors are never
   arena-resident and never need the unsound in-place rewrite of a
   structurally-shared `imbl` node. The linchpin: cons relocation is
   *value-preserving* (`Term: Hash`/`Ord` are value-based, not address-based
   -- verified in `term.rs`), so an off-heap key hashes/orders identically and
   the differential bar is structurally satisfiable. C1.5 landed the
   **kernel side** of this decision: `visit_boxed_interior_slots`'s HamtMap
   arm is a NO-OP (it never calls `visit`, so it never rewrites a shared
   node) plus a debug-assert tripwire (section 9.9.6). **The off-heap
   *promotion* (teaching the HamtMap construction sites -- `map_from_*` /
   `maps:put` -- to route keys/values through the off-heap copy) is deferred
   to C1.6**: it is a construction-path change, not a kernel-gated step, and
   the off-heap copy primitive it calls is itself part of the C2 flip's
   `copy_into` rewrite (pre-flip there is no arena, so no separable off-heap
   form exists to build in isolation -- the exact "wider repr change than the
   kernel side" the C1.5 brief named as the trigger to split it out). The
   perf economics make the deferral free: the headline levers
   (sieve/ring/fib, ADR-0009 >=20%) are list/cons-heavy, not map-heavy -- no
   hot path builds maps. `SortedMap` (the small, non-shared `Vec`-backed map)
   keeps in-place rewrite -- only the *shared* HamtMap is off-heaped, the
   minimal principled cut.

   **C2 (attempt 5) + C1.6 are BUILT + the perf lever MEASURED, behind
   `unsafe-arena` (default OFF, byte-identical default build, all default gates
   green); the rootset audit + most of the escape long-tail are CLOSED, ~7
   integration binaries remain on a deeper boxed-payload-lifetime UAF.** Attempt
   5 closed 12 of the ~20 failing integration binaries via sound, OTP-faithful
   fixes: (1) **rootset completion** -- the in-flight `interp.exception`
   (`fvalue`/`ftrace`), the parked higher-order-BIF continuations
   (`ApplyFunContinuation::term_roots_mut` on both the interp and
   process-table mirror), `pending_pdict_writes`, and `io_opts` join the
   `Rootset`; the X-register live-hint narrowing is ignored under the flip (it
   is unsound at the SLOT-boundary GC vs OTP's at-the-gc-op collection -- a stale
   hint excludes live regs -> UAF); (2) **escape detach** -- the slot's
   terminating return value + uncaught exception are detached off-heap BEFORE the
   slot-boundary GC (they are word-copied out of `x_regs[0]` and would dangle
   when the GC relocates the rooted register but not the separate copy); the
   `io_reply_waiters` reply and the typed **signal-queue** reason/request-id
   terms (`Signal::detach_terms` at `push_signal`) detach off-heap at the
   cross-process boundary; (3) **the dominant fix -- module-literal off-heap
   scope** (`OffHeapScope` wrapping `lower()`): a module's literal cons chains
   are owned by the long-lived `DreamModule` (no process GC traces it), but
   lowering can run INSIDE a process slot (an autoload's `code:load_binary` runs
   in code_server), so a naive `Term::cons` literal landed in that process's
   collectable `Region` and was reclaimed out from under the module -- the
   OTP "literals live in a non-moving literal area" rule, now enforced. **ADR-0009
   criterion still DECISIVELY MET** (sieve ~25x, unchanged -- the fixes touch
   escape boundaries / the rootset, not the hot path); **Miri UB-clean**;
   flip-OFF default suite + `just gate` GREEN (byte-identical default). The
   remaining ~7 (compile_forms, inets x2, phase4_elixir_boot, tprof, dream_erl
   REPL x2) shared a DEEPER class -- a cons cell's boxed head points at freed
   boxed memory under heavy workloads -- now root-caused AND **RESOLVED BY
   DESIGN (`docs/design/c4-copying-collector.md` section 9.11): refcount the
   boxed payloads (`Arc<Boxed>`, option a).** The hybrid model's
   `reclaim_dead`/`into_owned`/no-op-Drop all rest on "a cons cell's boxed head
   is uniquely owned by that cell," which word-copy cons `Clone` + the Cheney
   cell copy + bulk reclaim violate; refcounting removes the "freed while
   referenced" premise (free at strong-count zero, any drop order). It is OTP's
   `sweep_off_heap` refc-the-off-heap-objects model
   (`erl_gc.c:2965`/`erts_refc_*`) applied uniformly to DREAM's boxed set, NOT
   moving boxed (option b, rejected -- variable-size, huge blast radius, risks
   the cons hot path). The ~25x is PRESERVED: the change is the boxed arms of
   alloc/clone/drop only, never the immediate-int cons hot path (boxed clone even
   gets cheaper -- `Arc` bump vs deep copy). Miri-validated by a focused
   prototype: the `Arc`-shared-sibling + interior-rewrite + free-at-zero shape is
   UB-clean, while the negative control (today's `Box`-no-refcount) is the
   measured dangling-pointer UAF.

   **C3 (the `Arc<Boxed>` refcount swap) is now BUILT + MEASURED behind
   `unsafe-arena` (default OFF, byte-identical default build); it closes 6 of the
   residual 7, but the flip STAYS default-OFF on ONE distinct, pre-existing
   minor-GC relocation bug (`docs/design/c4-copying-collector.md` section
   9.11.7).** The swap is the boxed arms of `boxed_alloc`/`clone_word`/`drop_word`/
   `boxed_take` only (`Arc::into_raw` / `increment_strong_count` share /
   `decrement` free-at-zero / `into_inner`-or-`clone_boxed` take); the
   immediate-int + cons hot-path arms are byte-identical, and `deep_copy_word`
   (the cross-boundary `copy_into`) STAYS a deep copy so no `Arc` crosses a
   process boundary (SE-10). The resource-close hook needed a two-layer gate
   (SE-12 as built): under the flip a `Term::clone` shares the OUTER `Arc<Boxed>`
   without cloning the inner `ResourceRef`, so the hook gates on
   `term.boxed_strong_count() == 1` (outer, the new safe facade) AND
   `resource_ref.strong_count() == 1` (inner) -- `1`/inner-only under flip-OFF,
   preserving pre-flip behaviour. **The four C3 Miri obligations + the existing
   collector/arena suites are UB-clean.**

   **C5 (the `compile_forms_probe::compile_file` divergence) is ROOT-CAUSED +
   FIXED (`docs/design/c4-copying-collector.md` section 9.11.8).** The 9.11.7
   diagnosis ("a minor-GC intergenerational/box-interior relocation bug") was
   directionally right (a minor GC triggers it) but mislocated the cause: the
   copying minor collector is value-preserving (instrument-proven -- a GC-limit
   bisection pinned it to the 2nd minor GC, and post-GC dangle scans + per-root
   structural-hash checksums found zero corrupted reachable terms). The real bug
   was a **missing cross-boundary off-heap copy in `persistent_term:put`**:
   `erl_features` stores its keyword/feature tables in `persistent_term`, and
   DREAM's store kept the caller's arena-resident cons cells without
   `copy_into(Arena::off_heap())` (unlike ETS / message-send, which off-heap at
   the boundary, section 3.3). A process GC then relocated the cells out from
   under the store -> dangling read -> "unknown feature". Fix: `put`/`put_new`
   off-heap key+value on store; `get`/`all_pairs` copy into the reader's arena on
   the way out (the exact ETS idiom). `compile_forms_probe` now PASSES under the
   flip; flip-OFF is byte-identical (persistent_term oracle + full flip-OFF
   workspace green); `just gate` green.

   **C6 (9.11.9) closed the SIGSEGV class: 52 -> 53/54, ZERO crashes.** The two
   inets SIGSEGVs were TWO distinct escape/root UAFs, root-caused by a
   `DREAM_GC_LEAK`-bisection + dangle/reclaim-range instrumentation and FIXED:
   (1) **spawn-args escape** -- `SpawnIntent::Mfa` held the spawner's arena cons
   cells, but the spawner's slot-boundary GC runs BEFORE the spawn-intent drain,
   so the child read freed cells; fixed by detaching the args off-heap at intent
   construction (`SpawnIntent::mfa`, OTP `erl_create_process` `copy_struct`),
   routed through all 6 BIF sites + the dist-spawn path; (2) **y-stack rooting
   gap** -- `y_gc_extent` rooted only `[..max(y_top, catch_depth)]`, but a `Return`
   restoring `caller_y_top` (or a catch unwind) brings LIVE latent slots above
   `y_top` back into scope in a deep call chain (proc_lib/gen_server/supervisor);
   fixed by rooting the ENTIRE y_stack under the flip (the X-register full-file
   analogue, 9.10.1). Plus a defensive trap-resume off-heap detach. ALL byte-
   identical flip-OFF (`copy_into`==`clone`). `inets_with_active_check` now PASSES;
   the differential is **53/54 with ZERO SIGSEGV** (`tcp_active_once_probe` is a
   pre-existing flaky socket-delivery race, fails ~1/3 on the clean base too). Miri
   collector suite 19/0 UB-clean post-fix.

   **The flip STAYS default-OFF on ONE remaining MEASURED reason. C9 (9.11.12)
   REFUTED C8's cross-process theory: `inets_probe` is a SINGLE-PROCESS rootset/
   relocation UAF -- the dangling cell is in a region the crashing process freed
   by its OWN GC, not another process's.** C9 built an owner-attributing freed-
   range registry (`record_owner_ranges` at context-in, `set_freeing_owner` around
   the GC, `Term::first_foreign_cons`) on top of C8's poison tooling; it
   deterministically attributed the dangling cons to the crashing pid's OWN
   freeing GC (`freed by id<<32|serial == self`), and the per-field + old-region
   missed-root scans find NOTHING in any rooted field immediately post-GC -- so it
   is neither cross-process nor a simple missed root, but a value that survives a
   slot-boundary GC dangling in pure recursive list code (`httpd_request` /
   `http_request:headers/3`, the HTTP header parsers). C9 LANDED a real
   contributing fix: **the parked HO-BIF (`lists:filtermap`/foldl/sort/...)
   closure-result is now detached off-heap in `handle_sentinel_with_pending_apply_
   fun`** (an accumulator surviving across reductions must be heap-independent --
   the SE-10 / signal-detach / io_reply pattern; OTP's copy-on-cross-boundary).
   This closed the server-side filtermap leak. **C10 (`docs/design/c4-copying-
   collector.md` section 9.11.13) then EXACTLY localised the residual with a
   cheap per-op producer trace and CORRECTED the diagnosis: the consumer is
   `op_select_val` on X(3) in `http_request:headers/3`; the producer is a
   `GetList`/`Return` chain inside a `lists:filtermap(fun(H) ->
   httpd_custom:customize_headers(...) end, Headers)` closure customising HTTP
   request headers (`httpd_request` -> `httpd_custom`, the
   `APPLY_FUN_RETURN_SENTINEL` frame proves the HO-BIF). It is NOT a missing root
   (a complete-rootset reachability oracle -- x_regs/y_stack/pdict/mailbox/
   caught_stacktrace/exception/both pending_apply_fun/pending_pdict_writes/io_opts
   -- reaches EVERY live young cell at pid 50's SOLE GC; the collection frees zero
   live cells and bulk-reclaims the young slab after promoting survivors) and NOT
   cross-process. It is a STALE PRE-RELOCATION pointer: an alias to a cell that
   WAS relocated, held by something the complete rootset does not reach -- a
   Rust-side capture across the slot boundary, or an UNREWRITTEN boxed interior
   the cons-only `verify_region_has_no_young_pointers` region scan cannot see.**
   Differential under the flip remains **53/54** (`inets_probe`; no regression on
   the other 53). Per the arc's discipline (measured + blocked precisely beats a
   forced unsound default -- a copying-collector UAF is silent corruption), **C4
   stays default-OFF.** Next chunk **C11** adds (a) a BOXED-interior region
   verifier (walk every old-region survivor's boxed interiors for a young-from-
   space pointer -- the exact tool that would have fired here) and (b) a
   node-wide Rust-capture poison scan (socket-delivery registry / inet_async_inbox
   / spawned-task closures / io-server reply cells). The C10 per-op trace tooling
   reproduces the exact op chain in one `DREAMVM_GC_LEAK_POISON` run. C9 banked
   sound, byte-identical-flip-
   OFF, env-gated (`DREAMVM_GC_LEAK_POISON`) diagnostics kept on main: the owner-
   attributing freed-range registry + `first_foreign_cons` + `scan_old_for_foreign`
   missed-root scan + per-`op_select_val` crashing-function attribution. C8 had
   banked: `Slab::drop` poison-on-reclaim, the two GC verifiers, the two Miri
   kernel-soundness guards (still UB-clean). C7 earlier landed two sound, byte-identical-flip-OFF
   fixes kept on main: (a) a **dead-`cfg` fix** -- `dreamvm-bif-erlang` /
   `dreamvm-interp` never declared `unsafe-arena`, so their flip-gated escapes
   (incl. `route_send`'s cross-sched detach) compiled DEAD even under the flip; now
   wired + forwarded from `dreamvm-sched`; (b) a **timer-wheel escape** --
   `start_timer`/`send_after` stored `Dest`/`Msg` in the non-root `TimerWheel`
   without off-heap detach (a real latent reclaim UAF; fixed via
   `detach_timer_terms`, OTP `setup_bif_timer` `copy_struct`; unit-tested). Under
   the flip the differential is unchanged at "only `inets_probe` fails" (no
   regression from activating the BIF/interp flip code). **The perf lever IS real**
   (9.11.8a): sieve N=2000 240->10ms (~24x), N=10000 **23901->88ms (~270x)**.
   ADR-0009's >=20% met with huge headroom. Full record in
   `docs/design/c4-copying-collector.md` sections 9.10.1 + 9.11 + 9.11.7 + 9.11.8 +
   9.11.8a + 9.11.9 + 9.11.10 + 9.11.11 + 9.11.12 + 9.11.13.
2. **Chain-A `file_server_2` boot via the kernel supervisor -- LANDED.**
   `file_server_2` boots through OTP's own `kernel_sup` and the
   supervision tree is OTP-shaped: the release-handler P0 gate
   (`release_handler_1:get_supervised_procs/0`) walks the tree end to end
   on DREAM and enumerates `file_server_2` + the full kernel child set
   (`crates/dreamvm/tests/get_supervised_procs_probe.rs`; the
   highest-risk silent-no-op trap is discharged). P1
   (`erl_prim_loader:read_file/1` smoke,
   `erl_prim_loader_read_file_probe.rs`) and P2 (full `.boot`
   instruction coverage -- COMPLETE; `beam_lib:chunks/2` streaming-file
   reads, `beam_lib_chunks_probe.rs`) are now also proven green, so
   **all three hard prerequisites P0-P2 are LANDED**. The downstream
   R-series gates only on the R3-R7 chunks + the E1 erly-prep
   (`erly-release`): **R1 (single-node code-swap BIF parity) and R2
   (sys-chain round-trip fidelity) are now also LANDED.** R2 proved the
   relup suspend -> change_code -> resume cycle on DREAM over real
   gen_server / gen_statem / supervisor `.beam`: `sys:get_status/1` returns
   the exact 5-element shape `release_handler_1` matches, the
   running->suspended->running transition holds, and `sys:change_code/4`
   dispatches the right-arity code_change per behaviour (gen_server /3,
   gen_statem /4, supervisor /3) -- differential against C BEAM
   (`crates/dreamvm/tests/r2_sys_chain_probe.rs`). It also surfaced an
   orthogonal `unlink + exit(P, kill)` exit-signal mis-routing bug (filed in
   `backlog.md`, NOT R2 scope). The two-version current/old model,
   `code:soft_purge/1`/`code:purge/1` (real per-process live-frame scan via
   the O4d orchestrator), `code:load_binary/3`/`erlang:finish_loading/1`/
   `code:delete/1`, and `erlang:check_old_code/1` were already correct;
   `erlang:check_process_code/{2,3}` was a stale `false`-returning stub and
   is FIXED (`try_intercept_check_process_code`, same live-frame scan).
   Proven by the three-test two-version upgrade scenario in
   `crates/dreamvm-sched/tests/purge_live_frame_oracle.rs`
   (soft_purge refuse-then-succeed, check_process_code detect-then-dead,
   purge kills-and-drops). Detail + sequencing:
   `docs/design/release-handling-and-dist-applications.md` §4.

The C4 collector is the remaining open keystone; the rest of the v0.6 close
(perf-bar levers, the IN BIF/OTP surface drain, the perf rigs, the
push) is queued in `backlog.md` and sequenced in the readiness audit's
"to declare v0.6 done" checklist.

## Remaining / next (forward-looking)

The *Now*-adjacent slice behind the two keystones; full detail in
`backlog.md` + the readiness audit.

1. **Close the dispatch arc (A-series + N4) and re-measure fib.** Either
   it clears the 1.5x bar (unlikely alone) or it arms the ADR-0017
   Tier-2 trigger with the residual proven pure-dispatch -- the decision
   point ADR 0017 pre-specifies. Re-run `scripts/perf-throughput.sh` +
   `scripts/perf-spawn-rss.sh` under the multi-scheduler daemon.
   **Cross-module-call lever LANDED (separate from the fib/intra-module
   arc):** `call_ext`/`call_ext_only`/`apply`/`apply_last` resolved their
   target MFA by an O(functions) scan per call; `DreamModule::resolve_function`
   (lazy `(name,arity)->entry_ip` cache) made it O(1) -- ~10x per-call drop
   on a 200-fn module, the lever for the rebar3/Elixir-boot call storm
   (CB-3 in `backlog.md`). Does not move fib (intra-module `op_call`).
   **Intra-module cons-clone sub-lever LANDED (2026-06-13):** `term_to_vec`
   (the spine-to-`Vec` collector behind ~30 list BIFs) walked by clone-then-
   destructure; now walks by borrow (`view()`), ~2.4x isolated. The companion
   `eval_operand` bounds-check sub-lever was investigated and kept safe (the
   safe `.get()` fusion measured ~0%; `unsafe` cannot meet ADR 0009's >=20%
   bar). **Per-opcode `Term::clone` sub-lever LANDED (2026-06-14):** a borrow
   reader `peek_operand(op, process) -> &Term` replaced the `eval_operand`
   clone in the read-only opcode families (all type-test / comparison guards,
   `select_val` / `select_tuple_arity` / `is_function2` scrutinees) and the
   element-extract ops (`get_tuple_element` / `get_hd` / `get_tl` / `get_list`
   -- the last cloned the whole list spine before destructuring it). Criterion:
   list_walk(2000) -22.2%, fib(28) -11.0%, factorial(20) -3.7% (all p<0.05),
   zero behaviour change. Remaining intra-module lever: the 457-arm dispatch
   `match` itself + the genuine move/store/construct clones (op_move, put_*).
   See `rebar3-empirical-investigation.md`.
2. **Scheduler/spawn + mailbox/messaging levers** for ring (~95x) and
   gen_server (~19x); fix the closure-spawn-child scheduling bug
   (`unlink_ack_protocol_passes`); land cross-table mid-flight migration
   + the remaining per-seam loom harnesses (ADR 0014 DoD).
3. **GC reduction-cost model (K3)** and the `garbage_collect/0`
   deferred-GC bug (gated on preemption wiring;
   `system_monitor_large_heap_fires` is `#[ignore]`'d for it).
4. **Narrow-`Term` N4 + N5** (bignum/float boxing perf guard; magic
   refs). Term-rep chunks serialize.
5. **Drain the v0.6-IN BIF/OTP-surface backlog**, prioritizing the known
   incompatibilities Gate 1 must surface (`process_limit`/`port_limit`
   defaults, `BangOpResult::Badsig` drop, `erlang:send/2` for ports,
   `Inspect.Reference` non-ASCII, the dispatch-shim `catch_unwind` /
   hard-`assert!` resilience gaps), then the larger
   surfaces (`release_handler`/relup, distributed applications, `re:`
   PCRE2, password hashing, mTLS residuals).
6. **Build the missing perf rigs** (Phoenix-under-load, distribution
   throughput, cold-start) and adjudicate the remaining bar classes.
7. **Push both mains** (DREAM + erly), respecting the erly/DREAM
   atomic-landing discipline for any trait-shape commit.

## Last completed

**The substrate-buildout session.** The narrow-`Term` tagged-word flip,
the N-thread multi-scheduler runtime, the NodeSubstrate-over-ProcessTable
seam, and the BEAM observability surface substantially landed, plus the
cons-cell slab pool (C4 allocation half) and ADRs 0013-0017. Git log is
the authoritative list; the design-doc status sections and
`docs/process/v0.6-readiness-audit.md` carry the per-arc landed-state.

## Scope decisions (v0.5 -> v0.6 carry-forward)

- **OTP-AC is the boot driver** (ADR 0012). The Rust-AC was
  retired from main; preserved on `rust-ac` branch. Revival
  requires a fresh ADR with a real trigger.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host`
  + `erly-io-lib`.
- **Acceptance harness extends to v0.6**: from "Phoenix boots"
  to "Phoenix runs production-grade under load" -- concurrent
  sessions, cross-node Presence churn, rolling reload mid-traffic,
  partition+heal, BEAM-developer first-day flow.

## Known landmines

Surface when a chunk reaches them. Detail in `backlog.md`.
(Dispatch/worktree landmines live in `orchestration.md`.)

- **Bit-syntax non-ASCII correctness sweep.** The `Inspect.Reference`
  non-ASCII codepath + `json:decode` non-ASCII still want a bit-syntax
  correctness sweep against the `Repr::BitBinary` interpreter (probed
  clean in isolation; see backlog).
- **C4 collector flag-day is the `Term`-rep exclusion window.** No other
  `Term`-touching chunk may run concurrent with the C4 cons-variant
  ownership flip (the RAII-cons -> GC-owned young-heap flag-day). The
  remaining Term-rep work (N4 bignum/float guard, N5 magic refs,
  native-record) serializes around it (ADR 0013 / the N3 playbook).
- **`apply_fun` external-fun trap path** still falls back to
  synchronous in the multi-item `ets:foldl/foldr` case. Single-item
  works via the `BifReturn::ApplyFunCall` substrate; multi-item
  needs the iteration state to survive a trap+resume. Required for
  `telemetry:*` intercept removal.
- **Multi-scheduler residuals.** Cross-table process migration
  mid-flight is NOT wired (the `Stealer` seam is in place; the
  migration-FIFO-flush loom harness is owed), and the per-seam loom
  harnesses named in ADR 0014's DoD still owe coverage. Ports pin to
  their owner scheduler until migration lands. See
  `docs/design/multi-scheduler-runtime.md`.
- **Phase 1b pty test race.** One path hangs on the dev-container pty's
  master-to-slave forwarding limit. `#[ignore]`'d; un-ignore once the
  substrate change is confirmed sound under the multi_thread runtime.
- **`Inspect.Reference` format divergence.** DREAM's `ref_to_list`
  emits literal node-name codepoints vs OTP's numeric channel.
  ASCII-only "happens to work"; non-ASCII node names hit
  ArgumentError via Elixir's `IO.iodata_to_binary`. See
  `docs/process/inspect-reference-investigation.md`.
- **CLI panic on user-supplied input** -- UX failure; partially
  addressed (too-long app name now returns usage error).

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done is
`backlog.md`; per-crate questions live in each crate's scope-doc
*Open questions* section. Resolved questions are removed -- the
decision's durable home is its ADR + the design / scope doc, not a
"DECIDED" record left in place here.

(None open. The recent narrow-`Term`, JIT-Tier-2, NodeSubstrate-seam,
multi-scheduler, and observability decisions are settled in ADRs
0013-0017 and the design docs they cite.)

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
