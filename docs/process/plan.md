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

**Interactive Erlang shell -- Phase 2 (lift `-nouser` injection + CLI flag).**
Phase 1 + 1b landed the `prim_tty` NIF surface (termios + window_size +
async `read_nif` via tokio AsyncFd) and a 5-phase design doc
(`docs/design/interactive-erl-shell.md`). Phase 2: introduce an
interactive-shell CLI flag that suppresses DREAM's `-user dreamvm_user_io`
injection in `init_get_argument_answer`, so `user_drv:start/0` runs and
drives `prim_tty:init/1`. After Phase 2 a `dream erl` invocation can
boot `user_drv`; Phase 3 is the smoke (`1+1.` → `2.`); Phase 4 polish
(tab completion, history). The path is the load-bearer for `iex`,
`mix`, `gleam` interactive shells (all wrap `erl` per
`docs/process/backlog.md` *Compat-binary tree*).

## Up next

1. **prim_tty Phase 1b open question** -- the two pty round-trip tests
   are `#[ignore]`d due to a current_thread-runtime / AsyncFd readable
   race. Resolve via multi-thread runtime in tests OR explicit fdtable
   poll, then un-ignore. See `docs/design/interactive-erl-shell.md`
   Phase 1b open question.

2. **inets step 4 (HTTP round-trip)** -- two prior agents thrashed
   with debug-trace eprintlns without converging. Next attempt:
   disciplined read of OTP `httpc -> request -> connect` flow vs
   DREAM's gen_tcp:connect/4 implementation BEFORE running the probe.
   Hypothesis-driven, not trace-driven.

3. **erts_debug remaining surface audit** -- auto-loads but mostly
   undefs; `flat_size` + `size` landed; remaining surface unaudited.

4. **prim_tty Phase 2-5** -- per the design doc: terminfo crate
   decision (Phase 2), CLI flag (Phase 4), `dream erl` smoke test
   (Phase 3), tab-completion + history (Phase 5).

5. **`mix release` embedded mode** -- `VmConfig::boot.boot_mode` stored
   + `Scheduler::run_one` autoload gate wired per integration tests.
   Verify with a real `mix release --mode embedded` flow once Chain A
   AC lands.

## Last completed

**Phase 14 -- v0.6 sweep + scheduler decomp + interactive shell groundwork.**
~50 functional commits across mnesia, rebar3-compile chain, scheduler
decomposition (lib.rs 8063 → 4022 across Phases 1-5), prim_tty NIF
surface with async `read_nif`, GC live-register narrowing, plus three
fresh-eyes rounds (v4/v5/v6). Substrate fixes: HO BIF tail-call frame
leak; `pending_pdict_writes` drain at all 7 dispatch sites; io_reply
mailbox dedup; `byte_size/bit_size/binary_to_list` accept MatchContext;
GC root scan narrowed to BEAM `live` extent. File I/O: `file:copy`
Pid fallthrough + integer ByteCount; `set_primary_archive` loud errors;
`io:setopts/getopts` forward to Pid io_servers. BIF surface: `decode_packet`
http vs http_bin; `external_size` compressed; `system_info` time keys +
flat `cpu_topology` shape; `lists:keyfind/keysearch/keymember` skip
non-tuples; `rand` exsplus + normal_s + pdict; `fullsweep_after` spawn-default
wire. Probes green: mnesia full cycle, compile:forms/2 + compile:file/2,
file_io_server io:get_line, put_record_test.beam loads (stub for opcode 189).
prim_tty: 14 NIFs (termios + window_size + read_nif async via tokio AsyncFd),
ShellState resource with Drop-restore termios; F1/F2/F3 (tty_is_open POLLHUP,
tty_init OPOST off + TCSANOW) applied. Sched decomposition: 5 phases all
landed; `Environment`, `ControllerSet`, `SchedulerIo`, `run_loop/*` split.
Tooling: 4-slot persistent agent pool (dreamvm + erly), `target-dir`
preserved across reset. Fresh eyes: v4 fully closed; v5 important closed
(F1/F3/F5); v6 critical + important closed (F1/F2/F3/F6/F11) + 12 nits done.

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

- **Fresh-eyes v5 review complete; important findings resolved.** 15
  findings (0 critical, 3 important, 12 nit). Important resolved:
  F1 (pdict drain at all 7 dispatch sites), F3 (byte_size MatchContext
  rounds up), F5 (cpu_topology shape). 12 nits queued in *Up next*.
  See `docs/process/fresh-eyes-v5-findings.md`.

- **Agent worktree pool.** The ephemeral-worktree-per-dispatch
  pattern triggered full from-scratch workspace compiles and hit
  /tmp pressure twice. Replaced with a 4-slot persistent pool at
  `.claude/agent-pool/slot-{1..4}`. See `scripts/agent-pool-init.sh`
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
