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

**Phase shift: the BEAM-shaped parallel-friendly backlog is largely
cleared (2026-06-12, ~40 chunks).** A 4-agent worktree-parallel
session swept the bounded, crate-disjoint parity / gap-fill backlog
to near-exhaustion (git log is the record): the match-spec parity
ladder, the full distributed-spawn arc (link+monitor, single-peer +
daemon, 2-node-acceptance-verified), the entire ETS stdlib family,
two stdlib coverage sweeps + their gap-fill (os:env, the bif-erlang
BIF batches, prim_file, the zlib family, EdDSA, mTLS, port-exit,
jiffy, re/unicode), and daemon/shell UX hygiene -- fixing a long run
of real BEAM divergences along the way.

**What remains is NOT 4-way-parallel-shaped, and the perf bar is now
ADJUDICATED.** `scripts/perf-throughput.sh` (the DREAM-vs-`erl`
wall-clock oracle; `just perf-throughput`,
`docs/process/perf-throughput-2026-06-12.md`) landed and produced the
first C-BEAM-relative verdict. Headline: DREAM **PASSES** the 1.5x bar
on bignum arithmetic (factorial 0.69x -- beats C BEAM) but **FAILS
badly on the two hot paths**: process-spawn (ring ~33-53x slower) and
list-compute (sieve >100x slower). Outputs are byte-identical on both
VMs -- pure perf, not divergence. Method note: subtract each VM's
start-up floor (DREAM ~4ms, erl ~127ms) and adjudicate on *compute* --
the naive raw-wall-clock version falsely PASSes all three.

So the v0.6 perf priorities are now CONFIRMED (no longer soft signals):
1. **Process-spawn cost (ring ~50x).** Feeds the multi-scheduler /
   spawn-cost / X-register-file substrate work (this is now a HARD
   trigger for the X-register-scale CONTINGENT item; re-measure under
   the multi-scheduler daemon, not single-shot `dream run`, before
   committing the fix shape).
2. **Interpreter list-compute (sieve >100x).** The interpreter's
   list/cons hot path needs profiling + optimization.
3. **Substrate (single-stream):** multi-scheduler, GC reduction
   model, bit-level binaries, Chain A `file_server_2` -- these don't
   parallelize cleanly. Next phase likely drops from 4 agents to a
   focused single stream; worth a maintainer check-in given the
   "keep 4 agents" directive no longer maps to available work.

Perf-harness follow-ups (in the perf doc, parallel-friendly):
unblock the `gen_server` workload via a multi-module headless runner
(`dream run` has no lazy code-server -> cross-module `undef`); add an
in-VM erl-side timer to replace the `[C-floor]` lower bounds; add a
`fib` fixture (factorial mixes in bignum, which flatters DREAM).

Orchestration mechanics (disk-route heavy builds; orchestrator
reviews since worktree agents can't self-dispatch one; verify each
slot branch committed before integrating; watch for `rust_out`) are
in the `feedback_four_agent_disk_routing_orchestration` memory.

## Up next

1. **Phase 1b pty test race open question** -- multi_thread runtime
   landed for one path; the second still hangs on the dev-container
   pty's master-to-slave forwarding limit. Documented; un-ignore once
   the substrate change is sound.

2. **`mix release` embedded mode** -- `VmConfig::boot.boot_mode` stored
   + `Scheduler::run_one` autoload gate wired. Verify with a real
   `mix release --mode embedded` flow once Chain A AC lands.

## Last completed

**v0.6 parallel backlog sweep, 2026-06-12 (continuous; ~26 chunks).**
Dynamic-apply pdict wiring (the shell-arc closer) then a 4-agent
worktree-parallel sweep of the BEAM-shaped backlog. Real BEAM
divergences fixed along the way (each crate-tested + reviewed +
preflight-gated at wave boundaries): match-spec `dmc_list` silent
wrong-result, match-spec comparator total-order-vs-arithmetic,
`erts_internal:term_type/1` badarg, RSA-PSS `saltlen=-2`, EC
`ECPrivateKey` shape, `{time,bogus}` file-info badarg,
`prim_inet:async_accept` ref-vs-int, ECDSA verify curve/digest
coupling (pkix leaf). Parity/gap-fill landed: `halt` flush-drain,
bif-inet closed-socket einval, ssl `filter_cipher_suites` +
server-side mTLS client-cert verify, port-exit-on-EOF signal, dist
SPAWN_REQUEST link-arm convergence + name/alias + alias-demonitor ref
normalization, match-spec guard_tab completion, `NifStartBifIntercept`
trap threading, `maps:iterator/2` fun-Order, float-scientific dedup
into `dreamvm-term`, `raise/2` deletion, `os:env/0`, xtask ETS-oracle
spot-checks, daemon banner / NodeTerminated shell-mode hygiene, inline
`-args_file` expansion, persistent_term memory estimate. Git log is
the authoritative list.

**Parallel backlog batch (3 waves, 2026-06-12), all integrated,
preflight green.** Concurrency cap now **2 agents** (maintainer
directive after the 6-way experiment). Landed: `code:atomic_load/1`
OTP-staged error semantics; timer cross-node refs (creation-stamp
normalization); `DREAM_LOG_FILE`; d1c precedence-test reshape;
`demonitor [flush]` fired-monitor fix (boot clean of the DOWN
report); init:stop halt-drain (`q().` prints `ok` + prompt,
OTP-identical); ETS match-spec `is_record/3` guard + DBIF_ALL
body-position lift + truth semantics (matchTrue exactness, strict
and/or, andalso/orelse raw-value passthrough); shell-mode banner
hygiene (boot OTP-shaped to the byte); `system_info(version)` ->
emulated ERTS version ("Eshell V17.0.1"); default-tracing-filter fix
(bare "notice" dropped ALL events); dispatch-trace process-BIF +
send streams; all 7 pdict BIFs registered (REPL `put` was a VM
panic, now a typed error pending the *Now* item). Every chunk
review-gated; findings routed to `backlog.md` per the loop.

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
- **CLI panic on user-supplied input** -- UX failure; partially
  addressed (too-long app name now returns usage error).

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done is
`backlog.md`; per-crate questions live in each crate's scope-doc
*Open questions* section.

- **`erly-file-host` host-loop shape** (driver-supplied waiting)
  vs DREAM's trap/resume convention -- confirm seam matches the
  K1 async-BIF trap model when a v0.6 chunk drives `file_server_2`.
- **JIT Tier 2 trigger condition.** "Perf bar measurement says
  Tier 1 doesn't meet it" is the trigger; the exact bar shape
  for each workload class is named in
  `docs/stewardship/performance-bar.md`. The chunk that runs
  the measurement is itself the trigger evaluator.
- **`unsafe_code = "forbid"` vs the BIF layer's OS wrappers.**
  Rust edition 2024 made `std::env::set_var`/`remove_var` `unsafe fn`,
  so the workspace `forbid(unsafe_code)` blocks `os:putenv/2` +
  `os:unsetenv/1` (surfaced 2026-06-12). BIF crates are thin wrappers
  over inherently-unsafe OS primitives (env mutation, signals, process
  title); a narrow per-crate `unsafe` allowance (forbid->deny + a
  documented, audited wrapper, distinct from ADR 0009's *perf*-unsafe
  gate) may be the right posture for the BIF tier. Needs a decision /
  ADR before that family of BIFs can land.
- **Id-word table keying to retire the ref-normalize helpers.** Timer,
  monitor, and alias tables all key on the full `ErlRef` (incl.
  creation), so every locally-minted ref that crosses the dist wire and
  bounces back misses the lookup -- fixed three times now with
  `normalize_*_for_lookup` shims (timer, then monitor/alias 2026-06-12).
  OTP's internal-ref repr carries no creation; keying these tables on
  id-words alone would collapse all the shims. Spans
  `dreamvm-term`/`dreamvm-process` keying -- a future cleanup, not yet
  a backlog entry.

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
