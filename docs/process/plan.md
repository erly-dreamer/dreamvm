# DREAM plan

The rolling-resolution plan. Forward-looking. Detail decreases with
distance from *Now*.

See `loop.md` for how to update this file. Per ADR 0005, per-crate
detail lives in `docs/crates/<name>.md`; this doc names work units and
points at the canonical detail rather than duplicating it.

## Context: why this plan was rebuilt

The previous plan modelled v0.5 as a set of feature chunks (A/B/C/D/K/Z
tiers) bolted onto a working substrate, with "Phoenix boots" assumed to
fall out near the end. Running the *real* provisioned Phoenix tree (OTP
28.3 / Elixir 1.19.4 / Phoenix 1.8.7) proved otherwise: **booting a real
Elixir/Phoenix OTP application is "the rest of being a real BEAM node"
-- a substrate program, not a test flip.**

That earlier chunk work *landed and is green* -- it built the BEAM-node
half: the 3-node TLS distribution cluster, EPMD registration, mesh
formation, crash/nodedown at the dist-link level, on-demand code loading
from disk, the unified single-scheduler run-loop with BIF trap/resume,
the Rust `application_controller`, pg cross-node convergence, and the
G1a cluster-formation acceptance. None of that is discarded; it is the
foundation this program builds the boot path on top of. The old chunk
list and its per-chunk landings are recoverable from git history.

What that work surfaced -- and what this rebuilt plan is ordered around
-- is the boot path itself: no file I/O at all, a BIF-dispatch shadowing
bug, and the iterative Elixir + `:logger` + Phoenix/bandit runtime boot.
This plan supersedes the chunk model with a **prereqs-first
boot-substrate program** (Phases 0-7), written against settled
erly-prep assumptions: consume `erly-io-lib`, do file I/O via an erly
file-host, and (long-term) consume erly's OTP-service hosts via the
`NodeSubstrate` seam. See ADR 0011 (dual application-controller) and
`docs/stewardship/erly-boundary.md`.

## What already works (green on `main`)

The BEAM-node half: 3-node TLS distribution cluster, EPMD registration,
mesh formation, crash/nodedown at the dist-link level, on-demand code
loading from disk (error_handler auto-load hook + `code:*` BIFs + daemon
CodePath), the unified single-scheduler run-loop (reductions + BIF
trap/resume + node drive loop), the Rust `application_controller`
(`dreamvm-application` + the `dreamvm_app_master` boot protocol), pg
cross-node convergence, and the **G1a** cluster acceptance (formation +
crash handling across 3 real OS processes over mTLS). The cluster
acceptance passes.

## What blocks the Phoenix headline (verified)

1. **No file I/O.** `file:read_file` / `file:consult`, `prim_file:*` ->
   `undef`. `application:load/1` reads the `.app` via `file:consult`, so
   `ensure_all_started` dies immediately.
2. **BIF-dispatch shadowing.** DREAM has native BIFs (`lists:member`
   etc.), but auto-loading the real OTP `.beam` (whose C-BIF bodies are
   `erlang:nif_error(undef)` stubs) shadows them on the `apply` /
   `apply_last` (and Call/CallExt) dispatch paths.
3. **The Elixir + `:logger` + Phoenix/bandit runtime boot** on top,
   iterative: each boot attempt surfaces the next missing OTP/Elixir
   C-BIF.

## The empirical loop (Phases 3-5)

The middle phases are not a fixed checklist; they are a serialized,
instrumented **boot -> observe next `undef` -> implement -> repeat**
loop. The instrumentation (Phase 0) is what makes it tractable: an
env-gated dispatch trace that logs every `undef` / shadow with M:F/A +
the dispatch site, so each iteration names its own next target. Drive
the boot, read the first failure, implement the missing primitive
(survey-driven where the survey covers it), re-drive. Single stream; one
missing primitive at a time.

## Verification gate (the tag bar)

The headline tags only when the real 3-node Phoenix acceptance passes on
the **real binary**:

```sh
cargo build --release -p dreamvm-cli && just acceptance
```

`just acceptance` runs the **6 G1b assertions** against three real
`dreamvm-cli daemon` OS processes over mTLS (the G1a harness, already
pre-wired): LiveView mount over HTTPS, cross-node PubSub broadcast,
cross-node Presence diff, rolling hot reload with no dropped session,
plus the two carried cluster assertions. No in-process "3 logical nodes"
shortcut (mock-the-VM anti-pattern).

---

## Now

**Phase 0 -- Dispatch foundation (task #71).** Native BIF wins over an
auto-loaded `nif_error` / `undef` stub for registered BIF MFAs, across
*all* dispatch sites (`Call` / `CallExt` / `CallExtOnly` / `apply` /
`apply_last` / `apply_fun`). The BEAM-faithful invariant: a `bif.tab`
function's `.beam` stub body is **never executed** -- the native BIF
takes precedence even after the module is auto-loaded.

Definition of done:

- Registered-BIF MFAs dispatch to the native BIF at every site, even
  when the auto-loaded module's body is an `erlang:nif_error(undef)`
  stub. Regression fixture: auto-load a real OTP module whose exported
  function is a C-BIF stub, call it through each dispatch site, assert
  the native result (not `undef`).
- `build_bif_table` is exhaustive: `dreamvm-bif-pg` and
  `dreamvm-bif-jiffy` (and any other registered NIF crate) are wired in,
  not silently absent.
- Env-gated dispatch instrumentation: every `undef` / shadow logged with
  M:F/A + dispatch site. This is the Phase 3-5 empirical-loop
  instrument; it ships here.
- Gates green.

See `docs/crates/dreamvm-interp.md` (dispatch sites) and
`docs/crates/dreamvm-bif-erlang.md` / `dreamvm-bif-traits.md` (BIF table).

## Up next

**Phase 1 -- File I/O, erly-first (task #70).** Consume an erly
`erly-file-host` (the local file-server / `prim_file` host erly does not
yet have -- built there per the erly-first policy); DREAM adds a thin
wrapper registering the `file:` / `prim_file:` BIFs + the `file_server_2`
process, and lazy-loads `file.beam` / `file_server.beam` from the code
path. Also adopt `erly-io-lib` (delete the `io_format.rs` subset). Prove
`file:consult` of a real `.app`. DoD: `application:load/1` reads a real
`.app` off disk without `undef`. See
`docs/crates/dreamvm-bif-file.md` (file I/O consumption + registration)
and `docs/crates/dreamvm-bif-erlang.md` (io_lib adoption).

## Soon

**Phase 2 -- Dual-impl scaffolding + BIF gap-fill.** The `.boot`-script
*executor* (the OTP path) in `dreamvm-code-server::boot.rs` consuming
`erly-boot-script`, plus the Cargo-feature gate + `dream.toml [boot]
controller = otp|rust` runtime selector (ADR 0011). Survey-driven BIF
gap-fill (verify-and-fill against the OTP-stdlib-BIF inventory: the 18
bootstrap modules + the 10 named gaps -- persistent_term,
erts_code_purger, erl_prim_loader, io_lib_format [-> `erly-io-lib`],
monitor/3 alias, send/3 noconnect, cancel_timer/2 opts, ETS
completeness, code-loading pipeline, processes_iterator). A parallel
Elixir-side BIF audit runs alongside (Elixir's `:elixir` / `:logger`
deps are not in the OTP survey). See
`docs/crates/dreamvm-code-server.md` (boot executor + dual-AC selector)
and `docs/crates/dreamvm-application.md` (the Rust path).

**Phase 3 -- OTP kernel/stdlib boot (empirical loop).** The daemon
drives `application:load` (real `file:consult` from Phase 1) +
`ensure_all_started(kernel / stdlib / sasl)` in dependency order via the
OTP path. Boot -> observe undef -> implement -> repeat.

**Phase 4 -- Elixir + `:logger` boot (empirical loop; the long pole).**
Same loop, on top of a booted OTP. The Elixir runtime + `:logger`
surface the bulk of the missing C-BIFs.

**Phase 5 -- Phoenix + bandit boot (empirical loop).** Same loop, on top
of a booted Elixir. Endpoint supervisor, PubSub, Presence, bandit HTTP.

## Eventually

**Phase 6 -- the 6 G1b assertions (task #25)** on the real binary (the
verification gate above). The G1b harness is pre-wired; flipping the
`#[ignore]`d assertions on once the app boots is a small change.

**Phase 7 -- release close-out.** G2 smoke personas (task #26); Z4 perf
(task #31, gates the tag, `<=1.5x` C BEAM + cold start); Z5
release-readiness walks (task #32); Z6 tag (task #33). Plus the quality
tail: pg churn hardening (#59), K1 robustness follow-ups (#62),
match-spec `==` loose-equality verify/fix (#64), pdict-through-HO-BIF
visibility (#69), async-IO delivery hardening (#35).

See `docs/design/02-roadmap.md` for the milestone arc and the north star
(post-v0.5 pure-Rust DREAM = erly's OTP-service hosts on `NodeSubstrate`
+ DREAM's VM substrate).

## Task-list reconciliation (the #1-72 map)

The open tasks map onto the phases as follows; the closed tasks built
the foundation ("what already works" above).

| Phase | Open tasks |
| ----- | ---------- |
| 0 -- Dispatch foundation | #71 (BIF dispatch wins over stub) |
| 1 -- File I/O | #70 (file / prim_file + file_server); io_lib adoption |
| 2 -- Dual-impl + gap-fill | #72 setup (boot executor + selector); survey gap-fill |
| 3 -- OTP boot | #72 (empirical loop, OTP leg) |
| 4 -- Elixir/:logger boot | #72 (empirical loop, Elixir leg) |
| 5 -- Phoenix/bandit boot | #72 (empirical loop, Phoenix leg) |
| 6 -- G1b assertions | #25 (Phoenix-boot acceptance) |
| 7 -- close-out | #26 (G2), #31 (Z4), #32 (Z5), #33 (Z6), #59, #62, #64, #69, #35 |

Notes:

- **#72** ("boot the Elixir + logger + Phoenix OTP application tree") is
  the empirical loop itself; it spans Phases 3-5 and is not a single
  chunk. Its setup (the OTP path's boot executor + selector) is Phase 2.
- **#71** is Phase 0 -- the prerequisite for #72 (a shadowed native BIF
  would derail every boot iteration).
- **#70** is Phase 1 -- the prerequisite for Phase 3 (`application:load`
  needs `file:consult`).
- **#35** (async-IO hardening) and **#62** (K1 follow-ups) are not on
  the boot critical path; they sit in the Phase 7 quality tail.

## Scope decisions (v0.5, carried)

- **OTP-AC is the v0.5 boot driver (ADR 0011).** The Rust
  `application_controller` (`dreamvm-application`) coexists as the
  selectable alternative + benchmark substrate; it is
  temporary-pending-convergence onto erly's OTP-service hosts, not a
  permanent fork.
- **File I/O + io_lib are erly-first** (`docs/stewardship/erly-boundary.md`):
  consume `erly-file-host` + `erly-io-lib`; DREAM keeps the thin
  registration / dispatch wrapper. DREAM-native is a documented fallback
  only if the erly-first route cannot absorb the headline schedule.
- **JIT Tier 2 -> v0.6; ThroughputPolicy -> v0.6.** The headline is
  functional; the LiveView workload is IO/latency-bound. Measure on
  Tier 1 / LatencyPolicy; revisit on a real miss.
- **Acceptance = representative committed LiveView fixture, DB-free, 3
  real OS processes.** Counter + PubSub + Presence; deps built (not
  committed) per ADR 0010; `just acceptance` spawns three `dreamvm-cli`
  processes.
- OTP stays pinned at 28.3 (bump only if a Phoenix dep forces it);
  cross-node reload is `code:load_file`-style (`relup` / `appup` /
  `release` off the critical path).

## Deferrals (engineering reasons in scope docs)

Tier 2 JIT, ThroughputPolicy (above). Not on the boot critical path:
`erlang:error/3` EEP-54; dist malformed-peer-reason validation
(multi-tenant/v0.6); send-to-registered-port delivery; remote-process
stacktrace; `binary_to_term [safe]` (multi-tenant/v0.6); Port
serialization (V4_PORT_EXT); `phash2` for funs/resources;
`Signal::Down` producer; `io:format` `~p` / `~g` + group-leader polish.
**Perf/scale -> v0.6:** X-register file scale (NaN-boxing / tagged
pointer rep) and true multi-scheduler execution (v0.5 is
single-scheduler + K1 trapping; multi-core matters for the perf number,
not the gate).

## North star (post-v0.5; documented, not built)

The pure-Rust single-binary DREAM = **erly's OTP-service hosts (on the
`NodeSubstrate` seam) + DREAM's VM substrate.** The Rust OTP services
(supervisor / gen_server / `application_controller` logic) converge into
erly over time; `dreamvm-application` is temporary-pending-convergence.
DREAM's scheduler/process-table implement `NodeSubstrate`; the
Cargo-feature build that excludes the OTP-interp boot path is the
single-binary build. Also long-term: migrate pure BIF computation
(lists/maps/binary/string/crypto) into erly with DREAM keeping
dispatch/cost wrappers. See ADR 0011, `docs/stewardship/erly-boundary.md`,
`docs/crates/dreamvm-node-substrate.md`, and `docs/design/02-roadmap.md`.

## Erly drift watch

`../erly` changes under us; build breaks on upstream API drift (removed
variants / new fields / changed sigs) are expected -- accommodate
minimally on the dreamvm side, do not fix erly, route genuine erly
concerns to the erly workspace. The erly-prep this program assumes
(`NodeSubstrate` seam, `erly-file-host`, `erly-io-lib` consumption) is
coordinated through the erly workspace.

**Verify erly-prep before Phase 1.** Phase 0 (BIF dispatch) is
DREAM-only -- start it regardless of erly. Before Phase 1+, confirm the
erly-prep actually landed on erly `main`: the `erly-node-substrate` trait
crate + `impl NodeSubstrate`, `erly-file-host`, and that `erly-io-lib` is
consumable. Check erly's `docs/process/plan.md` *Last completed* / erly
`main`; do not assume the prep is in place from this plan alone.

## Recent discoveries

(empty)

## Open questions

- pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28) wire-form
  compat.
- OTP 28.3 -> 29 coordination with erly (DREAM bumps deliberately).
- Oracle generators as true regenerators vs spot-checkers -- deferred
  ADR-0008 decision; no forcing function this milestone.
- `erly-file-host` host-loop shape (driver-supplied waiting) vs DREAM's
  trap/resume convention -- confirm the seam matches the K1 async-BIF
  trap model when Phase 1 lands.
