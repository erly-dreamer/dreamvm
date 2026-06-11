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

**Interactive Erlang shell -- Phase 5 polish + `dream erl` UX.** The
Phase 3/4 DoD is GREEN: `dream erl` (via `daemon --shell --start
kernel` + OTP `-pa` paths) boots the real user_drv/group/shell stack,
prints the Eshell banner and `1>` prompt, and `1+1.` evaluates to `2`
(`crates/dreamvm-cli/tests/dream_erl_smoke.rs` un-ignored and green).
Remaining for the headline UX:

1. **Zero-config `dream erl`: DONE.** Shell mode discovers an OTP
   root (`DREAM_OTP_ROOT`, else `code:root_dir()` from the `erl` on
   PATH with anti-recursion guards), appends `lib/*/ebin` after any
   user-supplied paths, and defaults `--start kernel` when no boot
   source exists. Bare `dream erl` opens the REPL; zero-config smoke
   committed.
2. **Raw-mode (real pty) REPL: DONE.** Three layers peeled: nested
   iolists in the terminfo cap-name path (flatten_iovec), wcwidth's
   bare-int return shape (npwcwidth does arithmetic on it), and the
   is_map guard missing Repr::HamtMap (io_ansi's capability map).
   Verified by hand under a pty: prompt, edlin editing with ANSI
   redraws, multi-expression eval, q(). halts with exit 0. No
   committed pty smoke yet (pre_exec is unsafe; the workspace
   forbids it) -- candidates: a python-driven CI harness or a
   rustix-pty fork helper.
3. **erl-shim interactive default: DONE.** `run_as_erl` now decides
   via `erl_shim_wants_shell`, a faithful model of OTP's
   `user_sup:check_flags/3` fold (last-match-wins, arity-gated
   clauses, `-extra` terminator, plus the erlexec-injected
   suppressors), verified empirically against OTP 29 edge cases.
   Elixir flows unaffected (`bin/elixir` always injects `-noshell`;
   `iex`'s explicit `-user elixir` wins over the injection). The
   `-extra` reshape bug in `erl_flags_to_vm_args_text` (post-`-extra`
   tokens minted phantom flags) fixed in the same pass. Known
   divergences (erlexec value-arity scan, inline `-args_file`, bare
   direct-`iex` semantics) recorded in `backlog.md` Compat-binary
   tree.
4. **Phase 5 polish: VERIFIED + warts fixed.** Driven under a real
   pty (python harness) against OTP 29 side-by-side: tab completion
   (`erlang:lengt<TAB>` -> `erlang:length(`), in-session up/down
   history, and the plain `1> ` prompt are byte-identical to real
   erl (OTP's default prompt has no ANSI; nothing to add). History
   persistence works end-to-end with `-kernel shell_history enabled`
   (disk_log writes + cross-session recall; OTP's default is
   disabled, matched). Two REPL-blocking bugs found and fixed: (a)
   `q().` printed "halt requested" but never exited -- the
   non-distributed daemon waited on SIGTERM only; now races
   drive_done; (b) the system_info-undef wart -- runtime intercepts
   now reachable through all five dynamic-apply sites, plus the
   apply/2 register-corruption and undef-vs-badfun fixes
   (`erlang_runtime_bifs.rs` has per-site fixtures). Residuals
   (boot-noise DOWN report, missing final `ok` echo on q(),
   apply_fun_inner HO path) are in `backlog.md`.

## Up next

1. **Phase 1b pty test race open question** -- multi_thread runtime
   landed for one path; the second still hangs on the dev-container
   pty's master-to-slave forwarding limit. Documented; un-ignore once
   the substrate change is sound.

2. **`code:atomic_load/1`** -- single-node atomic load BIF. Cluster-meaning
   doc landed; BIF itself queued.

3. **Timer cross-node refs** -- currently `nonode@nohost`; cross-node
   `timer:cancel` broken.

4. **`mix release` embedded mode** -- `VmConfig::boot.boot_mode` stored
   + `Scheduler::run_one` autoload gate wired. Verify with a real
   `mix release --mode embedded` flow once Chain A AC lands.

## Last completed

**Phase 3/4 shell smoke green -- three stacked substrate fixes.**
The `dream erl` restart-loop diagnosis bottomed out in three distinct
bugs, each load-bearing for the REPL: (1) `erlang:is_record/2,3`
missing -- OTP-29 `erl_eval` uses them in guards, so the module failed
IR lowering and the shell died `undef` on every start (user_drv
restart loop); (2) `prim_tty:tty_select/2` was a stub -- no
`{select, ...}` wake-up ever reached the reader; now a one-shot tokio
readability watcher delivers it via `inet_async_inbox`, and `read_nif`
is the C-faithful ONE non-blocking read + re-arm; (3) **group-leader
inheritance was spawn_link-only** -- plain `spawn` dropped the parent,
so every process was its own GL and io_requests routed to the caller
itself; fixed via `ProcessTable::try_spawn_from` (+ the dist
`DOP_SPAWN_REQUEST` handlers now apply the wire-carried GL). Detail in
the git log.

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
