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

**In flight:** Chain B keystone -- `erlang:trace/3` substrate. Landing in this
session; see `docs/crates/dreamvm-bif-erlang.md` Chain B section for what
landed and what remains deferred.

**Immediately next:** to be selected from `backlog.md` v0.6-IN
clusters. The agent picking up should:

1. Read `backlog.md` end-to-end.
2. Read `docs/process/v0.6-sequencing.md` -- the dependency map
   that names which chunks unblock the most downstream work.
3. Read `docs/process/loop.md` step 9 (anti-coast rule): when
   regular backlog entries are exhausted, dispatch a research
   thread BEFORE declaring done.
4. Pick a chunk per the sequencing doc's *High-leverage cheap
   chunks* list (Chain A infrastructure landed; move to the next):
   - **`~/.erlang.cookie` auto-read** (tiny chunk; closes a real
     distributed-cluster blocker; ~5-8 lines).
   - **`erlang:halt/{0,1,2}`** (tiny chunk; unblocks escript +
     -eval + release shutdown).
   - **`code:root_dir/0` BIF** (tiny chunk; unblocks rebar3 +
     mix + dialyzer paths).
   - **`-mode` flag value live** (tiny chunk; removes a silent
     lie in `init:get_argument`).
   - Or a substantial chunk per the sequencing doc's substantial
     work blocks (Chain S, T, B, C, D).
5. Open the chunk: name the work, sketch the DoD, identify the
   scope docs that need updates.

## Up next

The Phase 8 brainstorm ("what's missing -- unknown unknowns") is
scheduled after the cleanup phase concludes (this iteration).
That brainstorm thickens the backlog with the compat-binary tree
detail, observability surface audit, stdlib-coverage sweep, and
related categories that the structured audit may have missed.

## Last completed

**Port BIF interpreter dispatch + peer substrate (v0.6 chunk).** Wired
`open_port/2`, `port_command/2`, `port_close/1`, `port_connect/2`,
`port_info/1,2` through the interpreter dispatch loop (`try_intercept_port`
in `dreamvm-interp`; `ProcessBifCtx::port_table` field mirrors the ETS
registry pattern). Previously these were BIF table stubs returning badarg;
now they reach `dreamvm_port::ops::*` via the scheduler's `PortTable`.
Fixed charlist path in `term_to_string` (OTP's `os:find_executable` returns
charlists; critical for `peer.erl`'s exec path). Added `erlang:crc32/{1,2}`
+ `crc32_combine/3` (used by peer.erl's encode_port_data framing; reference
value 907060870 verified against OTP 29.0.1). Added `init:notify_when_started/1`
intercept (returns `started`; triggers peer's `{started, Node}` notification
path immediately). Added `init:stop/{0,1}` stub. Fixed two pre-existing
post-reframe breakages: bif-maps oracle tests used `.0` on a BifReturn enum;
dreamvm-cli guarded `-s`/`-run` dispatch behind an undeclared
`otp-interp-boot` Cargo feature. 4 smoke tests in `port_bif_wiring.rs`.
preflight green. Remaining peer gaps documented in backlog.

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

- **No active landmines at this moment** -- preflight is green
  after closing two pre-existing JIT regressions surfaced by the
  post-reframe reflection (see *Last completed*).

- **Bit-level binary repr** is a substrate prerequisite for
  `bs_get_integer2` unaligned + several `bs_*` opcode arms +
  `Inspect.Reference` non-ASCII codepath. Multiple v0.6 items
  block on it.
- **`apply_fun` external-fun trap path** still falls back to
  synchronous in `maps:update_with/{3,4}` and `ets:foldl/foldr`.
  Required for `telemetry:*` intercept removal.
- **Chain A remainder** (full OTP `application_controller.beam`
  gen_server as canonical AC, removing Rust-AC intercept): the
  fixture infrastructure landed; the gen_server boot wiring
  remains.
- **Multi-scheduler substrate** is the load-bearing v0.6 item:
  fcalls carry-forward + multi-pool + work-stealing + per-VM
  isolation of global state + signal queue MPSC + `PortTable`
  Send+Sync all converge here.
- **CWD drift silent merge failure** (memory entry): after
  worktree-agent runs, `git merge --ff-only` from a worktree
  dir returns "Already up to date" silently. Use `git cherry-
  pick <sha>` after `cd /home/devuser/projects/dreamvm` and
  verify with `pwd && git log` before each batch.

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done is
`backlog.md`; per-crate questions live in each crate's scope-doc
*Open questions* section.

- **pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28)
  wire-form compat.** Forcing function: OTP 28 -> 29 bump (likely
  Phoenix-dep driven).
- **OTP 28.3 -> 29.0.1 coordination with erly.** RESOLVED: bump
  landed (see *Last completed*); erly + DREAM both on OTP 29.0.1 +
  Elixir 1.20.0-rc.6-otp-29.
- **Oracle generators as true regenerators vs spot-checkers** --
  ADR 0008 deferred decision; no forcing function this milestone.
- **`erly-file-host` host-loop shape** (driver-supplied waiting)
  vs DREAM's trap/resume convention -- confirm seam matches the
  K1 async-BIF trap model when a v0.6 chunk drives `file_server_2`.
- **OTP `unlink/1` is async; DREAM is sync.** OTP queues a
  `Signal::Unlink + UnlinkAck` pair; DREAM removes the link
  synchronously. v0.6 decision: align with OTP for BEAM-compat
  (v0.6-IN per the backlog), or document as an explicit
  divergence. The v0.6-IN call has been made; the
  implementation chunk decides the protocol shape.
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
