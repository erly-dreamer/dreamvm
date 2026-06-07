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

**Interactive Erlang shell -- Phase 3+ smoke (`dream erl` REPL).** Phases
1-4 of the design doc all landed: prim_tty NIF surface (Phase 1 + 1b
async read), terminfo NIFs (Phase 2), boot-flag wiring (`dream erl`
subcommand, Phase 4 partial). Phase 3 smoke advances layer by layer
through each substrate gap as it surfaces. Layers cleared this batch:
**NifStart BIF intercept** (architectural — DREAM was missing intra-
module BIF intercept for `-nifs([..])`-declared functions; cross-module
already worked); **PCRE preprocessor** for OTP's ANSI_REGEXP (Rust regex
crate rejects PCRE class quirks; minimal translator); **terminfo NIF
surface** via the `terminfo` crate (system terminfo DB); **`os:set_signal/2`**
with tokio signal-watcher substrate (`dreamvm-resources::os_signal_inbox`
+ scheduler drain); **`init:get_status/0`** intercept. Current blocker:
shell process exits normally and supervisor restart-loops -- being
investigated. After Phase 3 green, Phase 5 polish (tab completion +
history) finishes the path.

## Up next

1. **Phase 3 shell restart loop** -- under diagnosis on the pool. Root
   cause likely: stdin EOF on the smoke test triggers shell exit; need
   real pty or graceful single-shot eval mode.

2. **Phase 1b pty test race open question** -- multi_thread runtime
   landed for one path; the second still hangs on the dev-container
   pty's master-to-slave forwarding limit. Documented; un-ignore once
   the substrate change is sound.

3. **`code:atomic_load/1`** -- single-node atomic load BIF. Cluster-meaning
   doc landed; BIF itself queued.

4. **Timer cross-node refs** -- currently `nonode@nohost`; cross-node
   `timer:cancel` broken.

5. **`mix release` embedded mode** -- `VmConfig::boot.boot_mode` stored
   + `Scheduler::run_one` autoload gate wired. Verify with a real
   `mix release --mode embedded` flow once Chain A AC lands.

## Last completed

**Phase 15 -- interactive shell layer-peel + production surfaces.** Building
on Phase 14's substrate + sched decomp foundation, this phase advanced
the dream-erl smoke test through six substrate layers, closed multiple
big production gaps, and pushed fresh-eyes through v7/v8/v9/v10 with
nearly all important findings resolved inline. **Phase 3 smoke layers
cleared:** proc_lib:init_fail/3 undef (root: missing intra-module BIF
intercept for `-nifs([..])`-declared functions → new `NifStartBifIntercept`
IR variant + post-lower pass; biggest architectural change); re:compile
ANSI_REGEXP (PCRE class-quirk translator); prim_tty:init_term/1 enotsup
(real terminfo NIF surface via `terminfo` crate + tty_init cooked-mode
fix); prim_tty_sighandler crash (os:set_signal/2 with new
`dreamvm-resources::os_signal_inbox` + tokio signal watchers + scheduler
drain to `erl_signal_server`); init:get_status/0 (registered-init shim);
plus the auxiliary `dream erl` CLI subcommand and interactive-shell
boot flag. **Other big landings:** **inets step 4 GREEN** (root cause:
prim_file:open didn't reject Linux directories → S_ISDIR check); **dets
4→15 ops** (added prim_file:ipread_s32bu_p32bu + binary_to_term trailing-
bytes fix); **rebar3 cliff #4** (compile:file/2-and-beyond all green
without new BIFs); **erts_debug surface 2→20** (10 real, 10 honest
undef); **erl_crash.dump erly-crashdump round-trip** closed; **net_kernel
abort_pending_connection** returns boolean (was returning `ok` → case_clause
under real boot); **GC tracer ordering** fix (`gc_minor_start` before
sweep, with full predicate covering young-gen content from prior slots);
**HO BIF F1 pdict drain** wired at all 7 dispatch sites; **F4 long_schedule
out_mfa** (was duplicating in_mfa); **rand** + **fullsweep_after** wiring.
Fresh eyes: v4-v10 all closed (v10 was 0 critical, 0 important);
accumulated nits swept.

## Scope decisions (v0.5 -> v0.6 carry-forward)

- **OTP-AC is the boot driver** (ADR 0012). The Rust-AC was
  retired from main; preserved on `rust-ac` branch. Revival
  requires a fresh ADR with a real trigger.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host`
  + `erly-io-lib`.
- **OTP bumping to 29.0.1** (user-directed early in v0.6 -- top
  priority sequencing per `v0.6-sequencing.md`). Closes the
  "OTP 28.3 -> 29 coordination with erly" open question; coordinates
  with erly's `mise.toml` bump. Slotted before any other v0.6 chunk
  begins so the rest of v0.6 targets the right oracle reference.
- **Acceptance harness extends to v0.6**: from "Phoenix boots"
  to "Phoenix runs production-grade under load" -- concurrent
  sessions, cross-node Presence churn, rolling reload mid-traffic,
  partition+heal, BEAM-developer first-day flow.

## Known landmines

Surface when a chunk reaches them. Detail in `backlog.md`.

### Active regressions from the v0.6 sweep

- **Fresh-eyes v4-v10 all closed.** v10 was the clean batch (0
  critical, 0 important, 7 nits — all 7 swept inline). v9 F1+F2
  (PCRE \Q\E + POSIX depth) landed; v8 F1 (will_gc young_nonempty)
  landed; v7 F1+F4+F5+F10 all closed; v6 critical + important closed.
  Accumulated nit batches addressed cross-version.

- **Agent worktree pool.** The ephemeral-worktree-per-dispatch
  pattern triggered full from-scratch workspace compiles and hit
  /tmp pressure twice. Replaced with a 4-slot persistent pool at
  `.claude/agent-pool/slot-{1..4}` (dreamvm + erly). See
  `scripts/agent-pool-init.sh`
  and `scripts/agent-pool-reset.sh`. Cargo target dirs persist
  between dispatches; reset to main HEAD before each new agent.

### Standing landmines (pre-session)

- **Bit-level binary repr** is a substrate prerequisite for
  `bs_get_integer2` unaligned + several `bs_*` opcode arms +
  `Inspect.Reference` non-ASCII codepath. Multiple v0.6 items
  block on it. `uri_string` unblocked separately: OTP 29.0.1 uses
  standalone `bs_get_utf8` (not `bs_match` utf commands), and the
  actual blocker was `erlang:split_binary/2` (now implemented).
  `json:decode` non-ASCII may still block on bit-level repr.
- **`apply_fun` external-fun trap path** still falls back to
  synchronous in the multi-item `ets:foldl/foldr` case. Single-item
  works via the `BifReturn::ApplyFunCall` substrate; multi-item
  needs the iteration state to survive a trap+resume. Required for
  `telemetry:*` intercept removal.
- **Chain A file_server_2 phase.** The Rust-AC intercept is retired
  and real OTP AC boots. The next hard gate is `file_server_2`
  booting via the kernel supervisor. Unblocks io_server Pid-device,
  dets, net_adm:host_file, xmerl, and several more.
- **Multi-scheduler substrate** is the load-bearing v0.6 item:
  fcalls carry-forward + multi-pool + work-stealing + per-VM
  isolation of global state + signal queue MPSC + `PortTable`
  Send+Sync all converge here. Per-VM isolation Phases 1, 1.5, and
  2 all landed; `async_bif::CURRENT_PID` full multi-thread safety
  is the remaining per-VM item under the multi-scheduler chunk.
- **`Inspect.Reference` format divergence.** DREAM's `ref_to_list`
  emits literal node-name codepoints vs OTP's numeric channel.
  ASCII-only "happens to work"; non-ASCII node names hit
  ArgumentError via Elixir's `IO.iodata_to_binary`. See
  `docs/process/inspect-reference-investigation.md`.
- **Timer cross-node refs.** Currently `nonode@nohost`; cross-node
  cancellation broken.
- **CLI panic on user-supplied input** -- UX failure; partially
  addressed (too-long app name now returns usage error).

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done is
`backlog.md`; per-crate questions live in each crate's scope-doc
*Open questions* section.

- **Oracle generators as true regenerators vs spot-checkers** --
  ADR 0008 deferred decision; no forcing function this milestone.
- **`erly-file-host` host-loop shape** (driver-supplied waiting)
  vs DREAM's trap/resume convention -- confirm seam matches the
  K1 async-BIF trap model when a v0.6 chunk drives `file_server_2`.
- **JIT Tier 2 trigger condition.** "Perf bar measurement says
  Tier 1 doesn't meet it" is the trigger; the exact bar shape
  for each workload class is named in
  `docs/stewardship/performance-bar.md`. The chunk that runs
  the measurement is itself the trigger evaluator.

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
