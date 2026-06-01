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

**Phase 3 iteration 17 -- `peer:supervision_child_spec/0` autoloads
to undef inside `kernel:init/1`.** Iters 15+16 closed the
filesystem-NIF chain (`file:native_name_encoding/0` returns `utf8`;
`prim_file:read_file_info/2` accepts `Opts` and returns the same
posix-seconds shape `/1` does). With those gone, `kernel:start`
advances through `kernel_sup:init/1` -> `supervisor:init/1` ->
`kernel:init/1`, which builds the kernel supervision tree and
inserts a `peer:supervision_child_spec/0` child for the peer-node
subsystem (replaces the old `slave` module). DREAM's autoload finds
`peer.beam` on the code path but the dispatch resolves to undef on
re-run -- this is the same pattern iter 14 chased (autoload-then-undef
where the autoload's load itself failed at lower-time on a missing
BIF), so iter 17 starts by re-running the diagnostic (a one-shot
test that loads `peer.beam` and prints its lowered functions vec)
to either confirm the missing-BIF hypothesis or name the real gap.

**Definition of done:** name why `peer:supervision_child_spec/0`
resolves to undef despite OTP's `peer.beam` exporting it, implement
the fix, and confirm `kernel:init/1` then advances into the next
supervisor child spec (or whichever subsequent kernel-init step
surfaces). When `is_running("kernel")` flips green, drop `#[ignore]`
on the probe in the same commit and Phase 3 joins the regular gate.

## Last completed

**Phase 3 iterations 14-16 -- filesystem-NIF chain unblocked.**
Three-commit run: iter 14 added the bitwise BIF family (`band/bor/
bxor/bsl/bsr/bnot`, which is what `os.beam`'s lower needed -- the
"autoload-then-undef" pattern from iter 13's trace was misleading,
it was a lower-time `UnknownBif { erlang:band/2 }` symptom);
iter 15 added the `file:native_name_encoding/0` BIF returning
`utf8` (OTP's body is `erlang:nif_error(undef)`; DREAM doesn't
load NIFs so the placeholder propagated undef); iter 16 added
`prim_file:read_file_info/2` as a thin pass-through to `/1` (the
`raw` path in `file:read_file_info` goes straight to `prim_file/2`;
the Opts proplist's `{time, _}` value is currently ignored -- the
existing `/1` posix-seconds convention is preserved for both, with
a backlog item to add calendar-tuple conversion when a real caller
inspects time fields).

With these, boot advances past every filesystem touch
`os:internal_init_cmd_shell` triggers and reaches
`kernel:init/1`'s supervisor child-spec build.

Earlier iters (13/12/11/10/9/7/6) added the
`application_controller:set_env/4 + unset_env/3` intercept (iter
13), missing-MFA top frame synthesis for undef (iter 12), the
catch-stack double-pop fix + logger_formatter:check_config/1 stub +
apply/3 no-ctx fallback (iter 11), `os:*` time BIFs (iter 10),
spawn_monitor/1 + pdict /0 family (iter 9), spawn_opt/2 + type-test
BIF batch + boot-driver no-double-register (iter 7), and apply/3
auto-load + ets:whereis/1 (iter 6).

## Up next

Iter 17: diagnose `peer:supervision_child_spec/0` undef. Apply the
iter-14 lesson up front -- a one-shot test that loads `peer.beam`
and prints the lowered functions vec distinguishes "module load
failed at lower-time" (likely another missing BIF) from "function
genuinely missing / exports gap" before the dispatch fix attempt.
The `backlog.md` *Phase 3 design-pass follow-ups* section carries
the remaining low-priority cleanups (cached_module_repr Mutex,
dispatch_code_bif splice helper) plus the new
`prim_file:read_file_info` calendar-time follow-up -- pull from
there when an iteration window opens.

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

(empty -- iters 14-16 routed: bitwise BIFs +
file:native_name_encoding + prim_file:read_file_info/2 closed the
filesystem-NIF chain; the misleading-trace lesson from iter 14
(autoload-then-undef = often a lower-time BIF resolution failure)
applies again at iter 17 -- run the load-and-inspect probe FIRST.
The `prim_file:read_file_info` calendar-time conversion is a known
divergence from OTP carrying to a backlog item; not load-bearing
for v0.5 boot.)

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
