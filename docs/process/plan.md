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
| 3 -- OTP kernel/stdlib boot | IN FLIGHT (iter 24) | `application:ensure_all_started(kernel)` reports kernel `running` on the probe at `crates/dreamvm/tests/phase3_otp_boot.rs` (`#[ignore]` flag dropped in the same commit when it goes green) | `docs/process/loop.md` + `docs/crates/dreamvm-interp.md` for dispatch arms |
| 4 -- Elixir + `:logger` boot | next | `application:ensure_all_started(elixir)` runs and `:logger`'s handler chain accepts a `log/2` call -- known landmine: `logger:macro_log` short-circuits the OTP handler chain, see `backlog.md` | the iter trace + Elixir source under `~/github/elixir-lang/elixir/lib/elixir/` |
| 5 -- Phoenix + bandit boot | after | the acceptance app at `acceptance/phoenix_app/` boots; the HTTPS endpoint listens on the per-node port; PubSub + Presence are registered cross-node | the acceptance app source + `acceptance/phoenix_app/lib/` |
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

**Phase 3 iteration 26 -- `bs_get_utf32` IR-lowering gap is the
final `unicode.beam` blocker.** iter 25 landed `bs_get_utf16`
(IR + interp + match_context decode with surrogate-pair join + BE/LE
endianness + tests at every layer); the probe re-surfaces with
`unsupported opcode in v0.1: Opcode { num: 142, name: "bs_get_utf32",
arity: 5, deprecated: false }`. OTP lowers this opcode differently:
not its own emulator body but a composition -- `bs_get_integer2` to
read 32 bits with the BSF_LITTLE flag, then
`i_bs_validate_unicode_retract` to verify the result is a valid
codepoint (>= 0, <= 0x10FFFF, not in `0xD800..=0xDFFF`) and rewind
the position by 32 bits on validation failure (`ops.tab:1296`).
DREAM has a natural alternative thanks to commit-on-success: a
single `BsGetUtf32 { fail, ms, flags, dst }` IR variant whose
interp handler reads + validates + only commits on success. No
explicit retract step needed.

**Definition of done:** add `BsGetUtf32` IR variant; lower from
genop 142 (`Fail Ms Live Flags Dst`, dropping Live); add
`BinaryMatchContext::get_utf32(flags)` (read 32 bits big- or
little-endian, validate the codepoint, return `InvalidUtf8` on
out-of-range or surrogate); wire interp dispatch with the same
commit-on-success discipline; lower-tests + interp E2E +
match_context unit tests. Flip the `unicode` entry in
`BOOT_CRITICAL_MODULES` from `KnownGap` to `Expect::Ok` when
unicode.beam lowers cleanly.

## Last completed

**iter 25 -- `bs_get_utf16` IR + interp + match_context.** Same
three-layer pattern as iter 24 plus an endianness axis: new
`BinaryMatchContext::get_utf16(flags)` decoding BMP code points
(single 16-bit word) and supplementary code points via the
UTF-16 surrogate-pair formula `0x10000 + ((hi & 0x3FF) << 10) |
(lo & 0x3FF)`, with `flags.little`/`native` selecting the byte
order through `resolved_little()`. Rejects lone low surrogates as
the lead word, high surrogates not followed by a valid low
surrogate, and truncated buffers (with the two-step length check
mirroring OTP's `erts_bs_get_utf16`). `BsGetUtf16 { fail, ms,
flags, dst }` IR variant keeps Flags (UTF-16 has an endianness
choice) but drops Live (GC hint). 9 new match-context unit tests
(BE/LE BMP, BE/LE surrogate pair, lone low surrogate, high
surrogate without low, both truncation paths, non-byte-aligned
context). 5 new interp E2E tests. 2 lower_tests pinning the
default-BE and BSF_LITTLE-flip. The `unicode` entry now records
`KnownGap("bs_get_utf32")` as the next iter-26 surface.

## Up next

The UTF segment family continues: after utf16 lands the probe
surfaces `bs_get_utf32` (genop 142). OTP lowers utf32 differently
-- not its own opcode body but `bs_get_integer2` + an
`i_bs_validate_unicode_retract` step that rolls back the position
on a non-codepoint value. DREAM can either follow OTP's compose
(a separate validate step) or implement utf32 as a single IR
variant with the validate inline; the latter is the natural fit
for DREAM's commit-on-success discipline. iter 26 will pick a
shape and commit. The skip variants (`bs_skip_utf{8,16,32}`,
genops 139/141/143) are not used by `unicode.beam` per the source
inspection; defer until the probe surfaces one.

The `backlog.md` *Phase 3 design-pass follow-ups* section carries
lower-priority cleanups (`cached_module_repr` Mutex,
`dispatch_code_bif` splice helper, the
`prim_file:read_file_info` calendar-time follow-up,
`init:get_argument` plumb-in) -- pull when an iteration window
opens. The `just gate` vs preflight workflow gap (snapshot
regression slipped past iters 19/22/23 locally) wants a thin
`just check` recipe between gate and preflight -- backlog item.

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
