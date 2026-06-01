# DREAM plan

The rolling plan: *Now* plus the immediately-next item, and the
forward-looking framing around them. Past items are pruned; the doc is
forward-looking and stays small because the loop reads it every session.

The **durable queue** -- decided-but-not-yet-done work behind *Now* --
lives in `backlog.md`, not here. **Per-crate engineering detail** lives
in each crate's `docs/crates/<name>.md` *Deferred* / *Out of scope*
section. This doc carries neither; it names the current work-unit and
points at the others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem, not a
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
- *Eventually* mostly points at the roadmap; do not duplicate it.
- Queued work behind *Now* goes to `backlog.md` (cross-cutting in full;
  per-crate as a one-line survey pointer whose detail lives in the
  crate's scope doc). It does NOT accumulate here. *Open questions* is
  for genuinely-undecided items only -- decided-not-done is backlog.

## Context: why this plan was rebuilt

The previous plan modelled v0.5 as a set of feature chunks (A/B/C/D/K/Z
tiers) bolted onto a working substrate. Running the *real* provisioned
Phoenix tree (OTP 28.3 / Elixir 1.19.4 / Phoenix 1.8.7) proved otherwise:
**booting a real Elixir/Phoenix OTP application is "the rest of being a
real BEAM node" -- a substrate program, not a test flip.** This plan
supersedes the chunk model with a **prereqs-first boot-substrate
program** (Phases 0-7), settled against the erly-prep assumptions in
ADR 0011 and `docs/stewardship/erly-boundary.md`.

## What already works (green on `main`)

The BEAM-node half: 3-node TLS distribution cluster, EPMD registration,
mesh formation, crash / nodedown at the dist-link level, on-demand code
loading from disk, the unified single-scheduler run-loop (reductions +
BIF trap/resume + node drive loop), the Rust `application_controller`
(`dreamvm-application` + the `dreamvm_app_master` boot protocol +, since
the Phase 3 design pass, the `dreamvm_boot_driver` BEAM-side script
driver), pg cross-node convergence, and the **G1a** cluster acceptance
(formation + crash handling across 3 real OS processes over mTLS).

Phase 0 (dispatch foundation) and Phase 1 (file I/O, erly-first) closed;
Phase 2 (dual-impl scaffolding + BIF gap-fill batches 1-5) closed. Phase 3
is the empirical boot loop, in flight; see *Now* below.

## What blocks the Phoenix headline (verified)

1. **The OTP kernel/stdlib boot.** The empirical loop's current target;
   each iteration surfaces one missing primitive.
2. **The Elixir + `:logger` + Phoenix/bandit runtime boot** on top of a
   booted OTP. Same loop, on a deeper stack; phases 4-5.

## The empirical loop (Phases 3-5)

The middle phases are not a fixed checklist; they are a serialized,
instrumented **boot -> observe next blocker -> implement -> repeat**
loop. The instrument is the probe at
`crates/dreamvm/tests/phase3_otp_boot.rs` (`#[ignore]`d so
`just preflight` stays green; run with `--ignored --nocapture` plus
`DREAMVM_TRACE_DISPATCH=1` to see the current surface). Single stream;
one missing primitive at a time.

## Verification gate (the tag bar)

The headline tags only when the real 3-node Phoenix acceptance passes on
the **real binary**:

```sh
cargo build --release -p dreamvm-cli && just acceptance
```

`just acceptance` runs the **6 G1b assertions** against three real
`dreamvm-cli daemon` OS processes over mTLS. No in-process "3 logical
nodes" shortcut (mock-the-VM anti-pattern).

---

## Now

**Phase 3 iteration 24 -- `bs_get_utf8` IR-lowering gap blocks
`unicode.beam` autoload.** iter 23 registered `erlang:round/1`;
the probe now autoloads `gb_sets.beam` cleanly, then `unicode.beam`
which the IR lower bails on: `unsupported opcode in v0.1: Opcode
{ num: 138, name: "bs_get_utf8", arity: 5, deprecated: false }`.
It's the UTF-8 codepoint extraction match opcode (sibling of
`bs_get_utf16` / `bs_get_utf32`). `bs_match` (OTP 25+) covers
most binary-match shapes but UTF segments are still emitted as
separate `bs_get_utf*` opcodes per the scope doc's Deferred
note. Adding `bs_get_utf8` (the only utf variant actually used
on the kernel boot path -- unicode.beam is the surface) is the
fix.

**Definition of done:** implement `bs_get_utf8 {fail, ms, live,
flags, dst}` -- read one UTF-8 codepoint from the match context
(1-4 bytes), advance the position, and bind the codepoint as an
integer in `dst`. On a malformed or truncated UTF-8 sequence,
branch to `fail`. Mirrors OTP's `i_bs_get_utf8` body in
`bs_instrs.tab`. Lower test + interp tests; flip `unicode` in
phase3_otp_module_loadability if it goes green.

## Last completed

**Post-iter-23 design-review cleanup.** Five-commit followup
after the user asked "any design issues worth addressing?"
post-iter-23. Landed: (1) module reflection metadata plumbed
through the loader -> IR (`compile_info` lifted from `ParsedBeam`
into `ModuleRepr`; `ModuleMetadata` sub-struct on `DreamModule`;
`get_module_info` reads real attributes / md5 / exports + adds
code_server fallback to lookup). (2) Snapshot test was silently
stale since iter 22's BIF index shift; switched `bif_name` from
`bif=<index>` to `bif=<module>:<fun>/<arity>` (stable across
registry layout changes). (3) Pure-helper extraction +
9 unit tests for `init_get_argument_answer` /
`module_info_answer` (closes the "phase3 probe is `#[ignore]`d,
intercepts have no preflight regression net" gap). (4) Split
`erly_etf_term_to_dream_term` on `LiteralContext` so chunk-data
lowering (attributes / CInf) no longer fakes a synthetic
`Opcode` for error formatting; new `IrError::ChunkDecode`
variant. (5) `DreamModule::with_defaults` constructor + 48 test
sites converted, plus a loader-to-metadata integration test
that exercises the real `.beam` -> `metadata` path the unit
tests cannot. Two backlog entries also captured (`bs_init_writable`
perf gap, `bif-gap-sweep` process note, `init:get_argument`
plumb-in design). Empirical-loop iter chain pauses at 23; iter
24 (`bs_get_utf8`) is the next named step in *Now*.

## Up next

When iter 24 closes, the next blocker is whatever the probe
trace surfaces beyond `unicode.beam`. The `backlog.md` *Phase 3
design-pass follow-ups* section carries lower-priority cleanups
(`cached_module_repr` Mutex, `dispatch_code_bif` splice helper,
the `prim_file:read_file_info` calendar-time follow-up,
`init:get_argument` plumb-in) -- pull when an iteration window
opens.

## Soon

**Phase 4 -- Elixir + `:logger` boot (empirical loop; the long pole).**
Same loop, on top of a booted OTP. The Elixir runtime + `:logger`
surface the bulk of the missing C-BIFs.

**Phase 5 -- Phoenix + bandit boot (empirical loop).** Same loop, on
top of a booted Elixir. Endpoint supervisor, PubSub, Presence, bandit
HTTP.

## Eventually

**Phase 6 -- the 6 G1b assertions (task #25)** on the real binary (the
verification gate above). The G1b harness is pre-wired; flipping the
`#[ignore]`d assertions on once the app boots is a small change.

**Phase 7 -- release close-out.** G2 smoke personas (#26); Z4 perf
(#31, gates the tag, `<=1.5x` C BEAM + cold start); Z5 release-readiness
walks (#32); Z6 tag (#33). The quality tail (pg churn hardening, K1
robustness, match-spec loose-equality, pdict-through-HO-BIF,
async-IO delivery hardening) is in `backlog.md`.

See `docs/design/02-roadmap.md` for the milestone arc; the post-v0.5
north star (erly's OTP-service hosts on `NodeSubstrate` + DREAM's VM
substrate) is in `backlog.md`'s *Standing background threads*.

## Task-list reconciliation (the #1-72 map)

The open tasks map onto the phases as follows; the closed tasks built
the foundation ("what already works" above).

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

## Recent discoveries

(empty -- post-iter-23 design-review surfaced four addressable
issues + one process gap (`just gate` doesn't run tests, so the
factorial snapshot regression slipped past iters 19/22/23
locally; only caught when I ran a workspace test during the
Round 1 metadata refactor). Four issues landed as code (see
*Last completed*); the process gap was flagged but not fixed --
preferred fix would be a thin `just check` recipe between gate
and preflight that runs fast `cargo test --lib --tests` to
catch test regressions on the local-commit workflow without
the full preflight overhead.)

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
(check erly's `docs/process/plan.md` *Last completed* / erly `main`; do
not assume the prep is in place from this plan alone).
