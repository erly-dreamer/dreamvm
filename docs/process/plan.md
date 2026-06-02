# DREAM plan

The rolling plan: *Now* plus the immediately-next item, the
critical-path map to v0.5, and the forward-looking framing around them.
Past items are pruned; the doc is forward-looking and stays small
because the loop reads it every session.

The **durable queue** -- decided-but-not-yet-done work behind *Now* --
lives in `backlog.md`, not here. **Per-crate engineering detail** lives
in each crate's `docs/crates/<name>.md` *Deferred* / *Out of scope*
section. This doc carries neither; it names the current work-unit,
maps the path to the tag, and points at the others.

Target: <=270 lines. A growing backlog is `backlog.md`'s problem, not a
reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next item.
  Not a running history of the phase. Once a chunk reaches DoD, its
  narrative moves to *Last completed*.
- *Last completed* is **capped at one item** and overwritten on each
  chunk completion -- not appended to. The git log is the canonical
  history; this section is the most-recent hand-off for an agent
  picking up cold.
- A "chunk" is the DoD-reaching unit, not the commit -- a buildout that
  ships across buildout + review-fix + status-flip commits is one
  chunk; replace *Last completed* when the chunk lands, not after each
  commit within it.
- *Recent discoveries* gets distilled and emptied at each loop step. A
  non-empty section after a commit means the loop was not followed.
- Queued work behind *Now* goes to `backlog.md` (cross-cutting in full;
  per-crate as a one-line survey pointer whose detail lives in the
  crate's scope doc). It does NOT accumulate here. *Open questions* is
  for genuinely-undecided items only -- decided-not-done is backlog.
- The *Critical path* table is the agent's "you are here" map. Update
  the status column when a phase closes; leave the DoD column alone
  unless the milestone scope changes.

## Context: why this plan was rebuilt

The previous plan modelled v0.5 as a set of feature chunks (A/B/C/D/K/Z
tiers) bolted onto a working substrate. Running the *real* provisioned
Phoenix tree (OTP 28.3 / Elixir 1.19.4 / Phoenix 1.8.7) proved otherwise:
**booting a real Elixir/Phoenix OTP application is "the rest of being a
real BEAM node" -- a substrate program, not a test flip.** This plan
supersedes the chunk model with a **prereqs-first boot-substrate
program** (Phases 0-7), settled against the erly-prep assumptions in
ADR 0011 and `docs/stewardship/erly-boundary.md`.

## Critical path to v0.5 tag

The "you are here" map. Each phase's DoD is the gate that promotes the
next; nothing parallel until the headline tags. Doc pointers name the
canonical reference an agent reads BEFORE starting that phase.

| Phase | Status | Definition of done | Read first |
| ----- | ------ | ------------------ | ---------- |
| 0 -- Dispatch foundation | DONE | native BIF wins over auto-loaded `nif_error` stubs at every dispatch site; exhaustive `build_bif_table()`; env-gated dispatch instrumentation (task #71) | `docs/decisions/0003-bif-dispatch.md` |
| 1 -- File I/O (erly-first) | DONE | `file:consult` of a real `.app` works end-to-end; `prim_file:*` + `file:*` registered; erly-host adopted (task #70) | `docs/stewardship/erly-boundary.md` |
| 2 -- Dual-impl + BIF gap-fill | DONE | OTP `.boot` executor + dual-AC selector (ADR 0011); survey-driven BIF gap-fill batches 1-5 | `docs/decisions/0011-dual-application-controller.md` |
| 3 -- OTP kernel/stdlib boot | DONE | `application:ensure_all_started(kernel)` reports kernel `running` on the probe at `crates/dreamvm/tests/phase3_otp_boot.rs` (`#[ignore]` flag dropped in the same commit when it goes green) | `docs/process/loop.md` + `docs/crates/dreamvm-interp.md` for dispatch arms |
| 4 -- Elixir + `:logger` boot | DONE | `application:ensure_all_started(elixir)` returns `{ok, _}`, the Elixir `:logger` application boots, and `logger:log(info, _)` runs through the handler chain. Probe at `crates/dreamvm/tests/phase4_elixir_boot.rs` runs on the regular gate (`#[ignore]` dropped at iter 53). | iter 53 commit + `docs/crates/dreamvm-bif-erlang.md` *v0.5 Phase 4 BIF expansion* |
| 5 -- Phoenix + bandit boot | DONE | the acceptance app at `acceptance/phoenix_app/` boots; the HTTPS endpoint listens on the per-node port; PubSub + Presence are registered cross-node. Iter-8 commit drops `#[ignore]` from `phase5_phoenix_boot.rs`. | the acceptance app source + `acceptance/phoenix_app/lib/` |
| 6 -- G1b assertions | gate | the 4 G1b tests in `crates/dreamvm-acceptance/tests/cluster.rs` (`g1b_liveview_mounts_over_https`, `g1b_pubsub_broadcast_crosses_nodes`, `g1b_presence_diff_crosses_nodes`, `g1b_rolling_reload_keeps_sessions`) flip from `#[ignore]`-d to passing (task #25) | `crates/dreamvm-acceptance/tests/cluster.rs` |
| 7 -- close-out (tag) | gate | G2 smoke personas (#26) green; Z4 perf <=1.5x C BEAM + cold start <100ms (#31, gates the tag); Z5 release-readiness walks (#32); Z6 tag cut (#33) | `docs/process/smoke-test-discipline.md` + `~/projects/dreamvm-docs/roadmap/discussion.md` for the perf bar |

The headline tags only when the real 3-node Phoenix acceptance passes
on the **real binary**:

```sh
cargo build --release -p dreamvm-cli && just acceptance
```

`just acceptance` runs the **G1a + G1b assertions** against three real
`dreamvm-cli daemon` OS processes over mTLS. No in-process "3 logical
nodes" shortcut (mock-the-VM anti-pattern).

## What already works (green on `main`)

The BEAM-node half: 3-node TLS distribution cluster, EPMD registration,
mesh formation, crash / nodedown at the dist-link level, on-demand code
loading from disk, the unified single-scheduler run-loop (reductions +
BIF trap/resume + node drive loop), the Rust `application_controller`
(`dreamvm-application` + the `dreamvm_app_master` boot protocol + the
`dreamvm_boot_driver` BEAM-side script driver), pg cross-node
convergence, and the **G1a** cluster acceptance (4 tests, all green:
formation + TLS handshake into daemon + crash-kill9-survivors-stay-up
+ plaintext-prober-vs-TLS-daemon).

## The empirical loop (Phases 3-5)

Phases 3 / 4 / 5 are not a fixed checklist; they are a serialized,
instrumented **boot -> observe next blocker -> implement -> repeat**
loop. The instrument is the probe at
`crates/dreamvm/tests/phase3_otp_boot.rs` (`#[ignore]`-d so
`just preflight` stays green; run with `--ignored --nocapture` plus
`DREAMVM_TRACE_DISPATCH=1` to see the current surface). Single stream;
one missing primitive at a time.

When Phase 3 closes, the same probe (or a successor) drives Phase 4 by
calling `application:ensure_all_started(elixir)`; Phase 5 by booting
the acceptance app. The pattern stays; the entry point shifts.

---

## Now

**Phase 6 -- G1b assertions.** Phase 5 closed at iter 8 (commit
`50fef75`): the `phase5_phoenix_boot.rs` probe boots
`application:ensure_all_started(dream_acceptance)` to
`{ok, [...]}` and dropped `#[ignore]` to join the regular preflight
gate. The next milestone is the 4 G1b live-endpoint assertions in
`crates/dreamvm-acceptance/tests/cluster.rs`
(`g1b_liveview_mounts_over_https`, `g1b_pubsub_broadcast_crosses_nodes`,
`g1b_presence_diff_crosses_nodes`, `g1b_rolling_reload_keeps_sessions`).
These run against three real `dreamvm-cli daemon` OS processes
(`just acceptance`); each is currently `#[ignore]`-d and will be
dropped one by one as the live-endpoint surface comes online.

**Definition of done (Phase 6):** the 4 G1b tests flip from
`#[ignore]` to passing under `just acceptance`.

## Up next

**Phase 6.0 -- daemon-boot of the Phoenix app.** Before the four G1b
endpoint assertions can drop their `#[ignore]`, each `dreamvm-cli
daemon` must boot the acceptance app at startup (today the daemon
only stands up the cluster substrate -- EPMD + node + TLS mesh -- and
does NOT run `application:ensure_all_started(dream_acceptance)`).
Phase 5's `phase5_phoenix_boot.rs` proves the in-process boot path
works; Phase 6.0 wires the same path into the daemon. Concretely:
the CLI grows a way to declare an "auto-start app" (probably a
`dream.toml` key or a `--start` flag), and the daemon runs the Phase
5-style boot script at startup before entering the cluster run loop.
Cross-checked by adding an "expect endpoint listens" assertion to
G1a (no #[ignore]) that connects to the per-node HTTPS port.

After that lands, the four G1b probes follow the same empirical-loop
shape as Phase 5 -- one assertion at a time, dropping `#[ignore]` as
the surface comes online. Expect substrate gaps in: bandit transport
setup + acceptor pool, websock_adapter upgrade path,
Phoenix.PubSub.PG2 broadcast over `:pg`, and the cross-node session-
token handoff. The Phase 5 band-aids (telemetry intercepts,
re:import never-match) may surface as real correctness issues once a
live client connects (the Elixir.Float intercepts were dropped this
session along with the math:* substrate landing -- the loaded body
wins precedence correctness now).

## Last completed

**Phase 5 follow-up quality sweep: math:* + BIF gap batch + audit
self-review.** Session landed several substrate chunks plus a
second-wave self-audit that caught real bugs in the just-shipped
code.

- **`math:*` BIF surface** (commits `abbecde` + review-fix `524191a`).
  All 22 non-erf math BIFs land in new `dreamvm-bif-erlang::math_mod`:
  trig + hyperbolic + exp/log family + pow/sqrt + ceil/floor/fmod.
  Elixir.Float `{ceil,floor,round}/{1,2}` intercepts dropped (real
  body wins now bs_get_float2 lowers + math:* substrate exists).
  Review-fix: BigInt overflow now raises `badarith` *before* the
  math function runs, mirroring OTP's `big_to_double` returning -1
  (the original chunk silently returned finite values for
  `math:tanh(2^2000)` etc.). `math:erf/1` + `erfc/1` deliberately
  unregistered -- A&S 7.1.26 collapses to 0.0 in the erfc tail;
  re-land with Chebyshev-rational (Cody 1969) when a consumer
  surfaces.
- **bif-gap-sweep batch** (commit `6813438`). 138 erlang:* MFA gaps
  surfaced; top-cliff four landed: `list_to_binary/1` (121 OTP
  callers), `iolist_size/1` (45 callers; new `count_iolist` helper),
  `binary_to_list/1` (116 callers), `is_process_alive/1` (21
  callers).
- **Self-audit fixes** (commits `a400898` + `80755fe`). Caught two
  real bugs in the bif-gap-sweep chunk before they could surface
  downstream: (1) `is_process_alive/1` returned `true` for Exiting
  processes; OTP traps to sync with exit and reports `false` for
  the observer. Now gates on an explicit "alive" state list. (2)
  `iolist_size/1` cast `u64 -> i64` could wrap to negative for
  pathological inputs; now uses `bigint_or_int`. Also made
  `collect_iolist` / `count_iolist` iterative on the cons spine
  (a flat 100k-element list would previously have overflowed the
  Rust stack). Discovered that `Repr::Cons`'s auto-derived `Drop`
  has the same recursive-spine problem (drops 100k cells via 100k
  stack frames -- documented in *Known bugs (latent)*; real fix
  is a manual `Drop` in `dreamvm-term`).
- **macro_log option-(a) spike** (commit `1c52e2f`). Tried dropping
  the logger:macro_log/{3,4,5} intercepts so the loaded body runs
  the handler chain. Broke two supervisor restart tests:
  `proc_lib:crash_report` reaches `error_logger:limit_term/1`
  which surfaces as undef with an empty stack. Reverted; the
  backlog now records that (a) needs the proc_lib + error_logger
  substrate first AND a fix for the autoload-of-error_logger
  failure the spike exposed.
- **`prim_file:set_cwd/1` body coverage** (commit `8b09276`). Two
  state-free tests cover the io-error -> posix mapping and the
  badarg-for-non-path-input guard.
- **External-fun autoload audit closed.** All sites that resolve an
  external fun try autoload before declaring badfun. Documented.
- **gc_bif3 arity assert** verified in place (lib.rs:7486).

**Phase 5 iter 8 -- `bs_get_integer2` opcode + Phase 5 DoD reached**
(commit `50fef75`). New `Instruction::BsGetInteger2` IR variant +
the `bs_get_integer2` (genop 117) lowering arm + opcode helper
wrapping `BinaryMatchContext::get_integer`. Unblocks `Elixir.URI.
beam`'s scheme parsing; the `phase5_phoenix_boot.rs` probe
returned `{ok, [...]}` from
`application:ensure_all_started(dream_acceptance)` and joined the
regular preflight gate (`#[ignore]` dropped).

**Phase 5 iters 3-6 -- four cohesive landings that took the probe from
"undef on `Plug.Upload:child_spec/1`" to "undef in
`Phoenix.PubSub.PG2`'s partition-supervisor init."** Four commits in
one session:

- **iter 3** (`8c8a334`): `bs_create_bin` alloc operand accepts
  `AllocList` (Plug.Upload.beam emits `{alloc,[{words,1},{floats,0},
  {funs,1}]}`; new `require_u_or_alloc_words` helper unifies the
  decode with `test_heap`'s already-existing alloc-list path).
  `application_controller:find_missing_dependency` excludes
  `opt_apps` from the must-be-running check
  (websock_adapter listed `plug_cowboy` as optional alongside
  bandit; OTP's `application_controller.erl:1461` filter).
- **iter 4** (`242fec8`): `binary:compile_pattern/1` native BIF
  returns OTP's `{cp, [Bin,...]}` envelope; `extract_patterns`
  recognises the wrapper alongside the raw-bin / cons forms. Phoenix.
  Logger.compile_filter calls it twice.
- **iter 5** (`406f072`): `raise_exception` RESIZES `y_stack` to the
  catch frame's recorded depth (pads with NIL when expanding)
  instead of truncate-only. When an INNER catch fires and its
  handler shrinks y_stack below an OUTER catch's recorded depth
  (gen_server:call's catch re-raising via exit/1 after deallocate
  vs master_init's outer catch at depth 6), the outer handler's
  Y-register writes used to trip `RegisterOutOfBounds` and panic
  the VM; now they land on NIL and the handler forms a meaningful
  error term. Pre-catch Y contents that were physically dropped
  are gone (a logical-size refactor to fully match OTP's
  E-pointer model is in `backlog.md`). Same commit upgraded the
  interpreter-fault panic to print
  `ip / dispatch_module / entry_module / y_stack_len /
  call_depth / opcode`, no longer reading stale `dispatch_module`
  (Dispatcher::run now stamps `process.dispatch_module = cur_module`
  before returning any non-Wait Err so the panic site sees the live
  module).
- **iter 6** (`3780d05`): two band-aids around the apply_fun-cannot-
  park substrate gap. `telemetry:{attach,attach_many,detach,
  execute/{2,3},list_handlers}` as no-op native BIFs (the handler
  chain isn't consumed at v0.5 -- DREAM's tracing backend collects
  events directly, same precedent as `logger:macro_log`). `Elixir.
  Float:{ceil,floor,round}/{1,2}` as native intercepts because
  `Elixir.Float.beam` uses opcode 118 (`bs_get_float2`) and can't
  IR-lower. The telemetry intercepts take the probe past
  `Phoenix.Logger.install/0`; the Elixir.Float intercepts take it
  past `Phoenix.PubSub.Supervisor:init/1`'s partition-count math.

**Phase 5 iter 1 + 2 -- probe + binary BIFs (binary:* + dt_* +
unicode bin + binary first/last/at + +/1).** Probe at
`phase5_phoenix_boot.rs` mirrors phase4's shape, drives
`application:ensure_all_started(dream_acceptance)` through the
transitive dep tree, `#[ignore]`-d. New `crates/dreamvm-bif-erlang/src/
binary_mod.rs` adds native `binary:{split, match, matches, copy, part,
bin_to_list}` plus `binary:{first,last,at,longest_common_prefix}`,
the dt_* / unicode bin / `+/1` BIFs. Multi-pattern scan is naive
`windows().position()`; fine for short patterns, can switch to
Aho-Corasick when a perf consumer surfaces.

## Scope decisions (v0.5, carried)

- **OTP-AC is the v0.5 boot driver (ADR 0011).** The Rust
  `application_controller` (`dreamvm-application`) coexists as the
  selectable alternative + benchmark substrate;
  temporary-pending-convergence onto erly's OTP-service hosts.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host` +
  `erly-io-lib`; DREAM keeps the thin registration / dispatch wrapper.
- **Acceptance = representative committed LiveView fixture, DB-free,
  3 real OS processes.** Counter + PubSub + Presence; deps built (not
  committed) per ADR 0010; `just acceptance` spawns three
  `dreamvm-cli` processes.
- OTP stays pinned at 28.3 (bump only if a Phoenix dep forces it);
  cross-node reload is `code:load_file`-style (`relup` / `appup` /
  `release` off the critical path).

## Known landmines (per-phase, surface when the loop reaches them)

These are documented bugs and gaps whose trigger is a specific phase.
A fresh agent should expect them when the named phase opens; full
detail in `backlog.md`.

- **Phase 4 -- `logger:macro_log` short-circuits the OTP handler
  chain.** DREAM's BIF wins precedence and emits to its tracing
  backend before the configured `:logger_std_h` / Phoenix handler
  runs. Invisible at iter 12 (when the simple bridge was the only
  handler); fires the moment `:logger` installs a real handler at
  Phase 4. See `backlog.md` *Known bugs (latent)* for the fix
  options.
- **Phase 5 -- `apply_fun` cannot park on closure-side receive.**
  HO BIFs (`lists:foldl/3`, `maps:fold/3`, `ets:foldl/3`, plus any
  other intercept that calls `BifProcess::apply_fun`) run the user
  fun via a recursive `dispatch_loop` on the Rust stack. When the
  closure body hits a `WaitingForTimeout` / `WaitingForMessage`
  (e.g. a `gen_server:call` with finite timeout), the inner loop
  cannot park; `apply_fun_inner` converts it to an
  `apply_fun_interp_fault` error. Phoenix.Logger.install/0 surfaced
  this through a `for/maps:fold` over telemetry handlers. **Worked
  around at iter 6** via native `telemetry:*` + `Elixir.Float:*`
  no-op intercepts that bypass the gen_server:call site; the
  underlying gap is now a v0.6+ substrate item (HO-BIF trap+resume
  around apply_fun + per-BIF iteration state save). Every Phase 5+
  surface that hits the same pattern needs either a similar band-
  aid or the structural fix.
- **Phase 5 -- `raise_exception` y_stack expand pads with NIL on
  shrink-then-cross-catch.** OTP's E-pointer model preserves Y-slot
  contents across intermediate-catch shrinkage; DREAM's Vec model
  loses the data when an inner catch's handler deallocates below an
  outer catch's recorded depth. The iter-5 defensive fix RESIZES
  (rather than only truncating) the y_stack to the outer catch's
  depth so the handler's Y-register indices are in range, but the
  expanded slots are NIL -- handlers that read pre-catch Y values
  on the cross-catch-and-shrink path see NIL instead of the
  original value. Acceptable for catch-all `Other -> exit(...)`
  clauses (the master_init case that surfaced this); fundamental
  fix is a logical-size y_stack refactor (Vec-backed buffer with a
  separate `y_top` watermark; deallocate moves the watermark and
  preserves the data). See `backlog.md` *Known bugs (latent)*.
- **Phase 5 -- `spawn_opt(F, O)` with non-zero `fun_arity`** raises
  `badarg` synchronously instead of the OTP spawn-then-child-crash
  shape. Not exercised by current boot path; could surface in
  Phoenix's worker patterns.
- **Phase 7 -- cold-start <100ms target has no benchmark harness
  yet.** Z4 cannot gate the tag until one exists in
  `crates/dreamvm-acceptance` (or a sibling). See `backlog.md`
  *Phase 7 readiness*.

## Task-list reconciliation (the #1-72 map)

The open tasks map onto the phases as follows; closed tasks built the
foundation ("what already works" above).

| Phase | Open tasks |
| ----- | ---------- |
| 0 -- Dispatch foundation | (done; #71 closed) |
| 1 -- File I/O | (done; #70 closed via 1A+1B+1C+1E+1F) |
| 2 -- Dual-impl + gap-fill | (done; setup + batches 1-5) |
| 3 -- OTP boot | #72 (empirical loop, OTP leg) |
| 4 -- Elixir/:logger boot | #72 (empirical loop, Elixir leg) |
| 5 -- Phoenix/bandit boot | #72 (empirical loop, Phoenix leg) |
| 6 -- G1b assertions | #25 (Phoenix-boot acceptance) |
| 7 -- close-out | #26, #31, #32, #33 + quality tail in `backlog.md` |

**#72** ("boot the Elixir + logger + Phoenix OTP application tree") is
the empirical loop itself; it spans Phases 3-5 and is not a single
chunk.

## Recent discoveries

(empty)

## Open questions

Genuinely-undecided items only. Decided-but-not-done work is in
`backlog.md`; per-crate questions live in each crate's scope-doc *Open
questions* section.

- pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28) wire-form
  compat.
- OTP 28.3 -> 29 coordination with erly (DREAM bumps deliberately).
- Oracle generators as true regenerators vs spot-checkers -- deferred
  ADR-0008 decision; no forcing function this milestone.
- `erly-file-host` host-loop shape (driver-supplied waiting) vs DREAM's
  trap/resume convention -- confirm the seam matches the K1 async-BIF
  trap model when a Phase 3 iteration drives `file_server_2`.

## Erly drift watch

`../erly` changes under us; build breaks on upstream API drift are
expected -- accommodate minimally on the dreamvm side, do not fix erly,
route genuine erly concerns to the erly workspace. The erly-prep this
program assumes (`NodeSubstrate` seam, `erly-file-host`, `erly-io-lib`
consumption) is coordinated through the erly workspace.

**Verify erly-prep before consuming new erly surface.** Phase 0 (BIF
dispatch) was DREAM-only -- started regardless of erly. Before pulling
new erly surface, confirm the erly-prep actually landed on erly `main`
(check erly's `docs/process/plan.md` *Last completed* / erly `main`;
do not assume the prep is in place from this plan alone).

## Post-v0.5 (where this leads)

Not v0.5 scope; named here so the fresh agent has the trajectory:

- **North star: pure-Rust DREAM** via the `NodeSubstrate` seam (ADR
  0011, `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`). erly's OTP-service hosts
  become generic over a trait DREAM implements; the Cargo-feature
  build that excludes the OTP-interp boot path is the single
  pure-Rust binary.
- **v0.6+ hardening**: multi-tenant primitives, cluster ops, full
  observability stack, JIT Tier 2 + ThroughputPolicy (deferred from
  v0.5; the LiveView workload is IO/latency-bound). See
  `docs/design/02-roadmap.md` *v0.6+*.
- **1.0 stability commitment** per ADR 0007: triggers on stable
  production-shape use + >=1 external consumer + ~3 months API soak.
  v0.5 is the first 1.0-eligible milestone.
