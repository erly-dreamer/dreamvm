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
| 5 -- Phoenix + bandit boot | DONE | the acceptance app at `acceptance/phoenix_app/` boots; the (plain HTTP) endpoint listens on the per-node port; PubSub + Presence are registered cross-node. Iter-8 commit drops `#[ignore]` from `phase5_phoenix_boot.rs`. HTTPS deferred to 6.2 pending crypto-BIF surface. | the acceptance app source + `acceptance/phoenix_app/lib/` |
| 6.1 -- daemon endpoint bind | DONE | each daemon's `--start dream_acceptance` boot binds the Phoenix endpoint on the per-node port; `g1a_endpoint_listens_on_each_node` in `crates/dreamvm-acceptance/tests/cluster.rs` passes against three real daemons | `phase6_endpoint_bind.rs` + harness `start_cluster_with_acceptance_app` |
| 6.2 -- HTTPS endpoint bind | DONE | each daemon's endpoint binds HTTPS on a per-node port; `g1a_endpoint_listens_on_each_node` drives a TLS handshake via `tls_client::https_connect` and passes against three real daemons | `phase6_endpoint_bind_https.rs` + `dreamvm-bif-crypto::supports` + `dreamvm-bif-ssl::tls::bif_sockname_1_inner` |
| 6.3 -- G1b assertions | gate | the 4 G1b tests in `crates/dreamvm-acceptance/tests/cluster.rs` (`g1b_liveview_mounts_over_https`, `g1b_pubsub_broadcast_crosses_nodes`, `g1b_presence_diff_crosses_nodes`, `g1b_rolling_reload_keeps_sessions`) flip from `#[ignore]`-d to passing (task #25) | `crates/dreamvm-acceptance/tests/cluster.rs` |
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

**Phase 6.3 -- G1b LiveView mount over HTTPS (request-handling
substrate program).** Both single-daemon variants
(`g1b_single_daemon_no_dist_get_returns_liveview_html` -- dist-less,
runs on the regular gate -- and `g1b_single_daemon_get_returns_liveview_html`
-- dist-enabled) return real 200 OK responses with the rendered
LiveView mount markup (`<div id="counter">0</div>` + increment
button + present-list).

The in-process probe at `crates/dreamvm/tests/phase6_3_liveview_mount.rs`
also returns a real 200 with the LiveView markup; flaky (empty
response on some runs) but reliably-correct when it returns.

**3-daemon cluster path is flaky.** `g1b_liveview_mounts_over_https`
(the headline G1b test) reaches GET success roughly 1-in-3 runs.
When GET succeeds, the next leg (WS upgrade + phx_join) fails with
"early eof" (separate substrate gap). When GET fails it returns
0 bytes -- the TLS handshake completes but no response is produced.
Multi-daemon CPU contention timing is the open hypothesis; the
substrate gap is real but does not reproduce reliably enough for
a tight empirical loop on the daemon trace alone. Single-daemon
(with dist enabled) consistently succeeds, so the gap is in the
3-daemon contention pattern, not in dist itself. Tracked at task
#16 (GET flakiness investigation) + task #17 (WS phx_reply gap).

**Definition of done (Phase 6.3):** the 4 G1b tests flip from
`#[ignore]` to passing under `just acceptance`. The single-daemon
variants prove the substrate works end-to-end; the 3-daemon path
is the remaining work.

## Up next

**This session's substrate progress:** the daemon's `logger_server`
exit-normal mystery is **closed**. Root cause: `dreamvm_boot_driver.erl`
was missing the `unlink(Pid)` step that OTP's `init.erl::
start_in_kernel/5` runs after each kernelProcess starts. Without
it, every kernelProcess gen_server (logger, application_controller,
...) stayed linked to the boot driver. When the driver finished
its script and exited NORMALLY, the link propagated `{'EXIT',
Driver, normal}` into each gen_server's mailbox. gen_server's
`decode_msg` (`stdlib/gen_server.erl:2378`) explicitly matches that
shape and calls `terminate/2` with Reason=normal. logger_server's
named ETS table `logger` was freed when the process exited -- and
every subsequent `logger_config:get/2` call raised `badarg`
(`ets:lookup(logger, _) -> badarg`), cascading every Phoenix +
Presence supervisor under it. Single-line `.erl` fix; `.beam`
fixture regenerated.

Confirmed empirically via a new env-gated trace,
`DREAMVM_TRACE_EXIT_TO=name`, at `ProcessTable::exit_process`'s
link-iteration site -- one diff:

```
BEFORE:
  dreamvm-exit-to from=Pid(2) to=Pid(3):logger reason=Normal is_normal=true
  dreamvm-exception pid=Pid(3):logger class=Exit reason=Atom("normal") frame0=none
AFTER (post-fix):
  (no exit-to-logger line; logger_server runs the full VM lifetime)
```

After the unlink fix, the in-process probe reaches "Running
DreamAcceptanceWeb.Endpoint with Bandit at 0.0.0.0:N (https)"
cleanly, then a GET / returns 200 with the rendered LiveView mount
HTML. Both single-daemon cluster variants now pass.

**Substrate-fix outcrops** (each landed this session):

- **Ghost-pid skip in `Scheduler::run_one`.** A pid that ends up
  in the run queue with no backing Task (signal-wake races a
  concurrent exit at multi-daemon scale) used to panic with the
  "scheduler invariant" message. Convert to a skip-and-redequeue
  loop -- OTP-faithful no-op for a dead pid in the queue.
- **32 MiB stack on the daemon's scheduler-drive threads.** Both
  `drive_scheduler_until_signal` (no-dist path) and the tokio
  multi-thread runtime workers (dist-enabled path) now run with
  a 32 MiB stack so the apply_fun-on-Rust-stack recursion through
  Phoenix.Logger / Inspect.Algebra does not overflow. Apply_fun
  trap+resume is the proper fix; this is the working margin.
  Same workaround as the phase6_endpoint_bind* probes.
- **Registered-name labels in traces.** `Scheduler::fmt_pid`
  renders `Pid(N):name` for any process holding a registered
  name; used by `dreamvm-exception` and `dreamvm-trap-resume`
  trace lines so logger_server / application_controller / etc.
  are self-identifying. (Anonymous pids stay anonymous.)

**Next-iter targets** (ordered by leverage):

1. **Diagnose the 3-daemon GET flakiness (task #16).** The GET
   sometimes returns 0 bytes on the 3-daemon path; single-daemon
   (with and without dist) consistently succeeds. Run the trace
   under multi-daemon contention and find what the slow daemon
   is doing when its acceptor never produces a response. Likely
   candidates: supervisor cascade tearing down the listener,
   trap-resume race under CPU contention, acceptor-pool exhaustion.
2. **Map the WS phx_reply path (task #17).** When the GET does
   succeed on the 3-daemon test, the WS upgrade returns "ws read
   header: early eof". Need a focused WS-only trace once the GET
   leg is stable.
3. **`g1b_pubsub_broadcast_crosses_nodes` + Presence + rolling
   reload** -- the three remaining G1b assertions; gated on the
   WS leg.

The trap-substrate diagnostics (`DREAMVM_TRACE_TRAPS`,
`DREAMVM_TRACE_EXCEPTIONS`, `DREAMVM_TRACE_EXIT_TO=name`,
`dreamvm-tls-accept`, `dreamvm-trap-drain ... -> DISCONNECTED`,
`dreamvm-trap-resume pid=... -> wake|drop`) + the single-daemon
no-dist variant + `cleanup_owned_ets_tables` are durable infra;
they stay on `main` to keep the next iter cheap.

When the 3-daemon GET is reliable, drop the `#[ignore]` from
`g1b_liveview_mounts_over_https`. Then PubSub broadcast, Presence
diff, rolling reload.

## Last completed

**Phase 6.3 boot-driver unlink + single-daemon GET green.** The
single root cause behind logger_server's "Exit normal" mid-boot
was `dreamvm_boot_driver.erl` missing the `unlink(Pid)` that OTP's
`init.erl::start_in_kernel/5` runs after each kernelProcess starts.
With the unlink in place, every kernelProcess gen_server (logger,
application_controller, ...) is no longer linked to the boot
driver, so its eventual normal exit no longer cascades into a
gen_server `{'EXIT', Parent, normal}` -> terminate -> named ETS
drop -> system-wide logger_config badarg storm. The `.erl` change
is one line per success arm of `handle_kernel_process`; the `.beam`
was regenerated against the pinned OTP. Confirmed via the new
`DREAMVM_TRACE_EXIT_TO=name` trace at `ProcessTable::exit_process`
showing the link-propagated exit AND showing the absence post-fix.

Substrate outcrops landed alongside:

- **Scheduler ghost-pid skip.** A pid in the run queue with no
  backing Task used to panic with `scheduler invariant: pid X in
  run queue but not in task map`. Convert to skip-and-redequeue:
  a dead pid in the queue is an OTP-faithful no-op.
- **32 MiB stack on daemon scheduler threads.** Both `drive_
  scheduler_until_signal` (no-dist) and the tokio multi-thread
  runtime workers (dist-enabled) now run with 32 MiB so the
  apply_fun-on-Rust-stack recursion through Phoenix.Logger /
  Inspect.Algebra does not overflow. Mirrors the workaround the
  in-process probes already use.
- **Registered-name labels in env-gated traces.** `Scheduler::
  fmt_pid` renders `Pid(N):registered_name` when set; used by
  `dreamvm-exception` and `dreamvm-trap-resume` so logger_server
  / application_controller / etc. are self-identifying in trace
  output.
- **32 MiB stack on the in-process `phase6_3_liveview_mount.rs`
  probe** (both the BootExecutor and the driver threads), since
  the test's GET path also recurses through Inspect.Algebra.

Net result: `g1b_single_daemon_no_dist_get_returns_liveview_html`
(dist-less daemon, regular gate) and `g1b_single_daemon_get_returns
_liveview_html` (dist-enabled, acceptance gate) both pass with a
real 200 LiveView response. The in-process probe is reliably
correct when it returns; flaky on empty-response runs (substrate
race in trap-resume window). The 3-daemon `g1b_liveview_mounts_
over_https` is the remaining work -- it passes GET ~1-in-3 runs
and the WS upgrade is the next blocker after GET stabilises.

**Phase 6.2 -- HTTPS endpoint bind + G1a TLS handshake.** Phase 6.1
closed the plain-HTTP daemon endpoint bind; Phase 6.2 lifts the
crypto + ssl surface so the same daemon binds HTTPS and a real TLS
handshake completes against the bound port. Four commits:

- **`bif-crypto`: `crypto:supports/{0,1}` for TLS-1.3 discovery.**
  Bandit's HTTPS path invokes `ssl:versions/0` during endpoint
  setup; without `crypto:supports/*` the OTP `tls_record:
  sufficient_crypto_support/'tlsv1.3'` returns `false` and the
  listener refuses to bind. The advertisement is the TLS-1.3
  minimum (aes_gcm; ecdh/ecdsa/rsa; sha256; secp256r1;
  rsa_pkcs1_{padding,pss_padding}) plus the hash+mac surface DREAM
  actually implements -- not a fabrication.
- **`bif-ssl`: `ssl:sockname/1` + nested-block_on fix + accept
  deadlock fix.** OTP's `ssl:sockname/1` clause-matches on
  `#sslsocket{}`; DREAM returns a `Resource` so the OTP dispatch
  never matches -- shimmed natively to read `local_addr()` off the
  state. `bif_listen_2_inner` switched to sync
  `std::net::TcpListener::bind` + `from_std` (same fix as Phase 6.1
  for `bif-inet`) so the daemon's `runtime.block_on(run_node)`
  doesn't trip nested-block_on. The lock-and-handshake deadlock in
  `tls_listener_accept` (each acceptor cloned the acceptor under a
  second lock acquisition; under load N>=2 parked acceptors
  deadlocked) is fixed by cloning the acceptor under the same lock
  as the accept.
- **`dreamvm`: Phase 6.2 HTTPS endpoint-bind probe.** New
  `phase6_endpoint_bind_https.rs` mints a self-signed cert via
  `rcgen`, overrides the endpoint env to `server: true, http:
  false, https: [...]`, drives
  `application:ensure_all_started(dream_acceptance)`, and asserts a
  rustls TLS handshake against the bound port completes. The
  handshake is the load-bearing assertion.
- **`acceptance`: G1a endpoint-listens drives TLS handshake.** The
  per-node `sys.config` now writes the `https:` block with the
  shared cluster HTTPS leaf cert/key (`cluster.https_cert()`);
  `g1a_endpoint_listens_on_each_node` first checks TCP-connectable
  (sharper failure for a missing bind) then drives
  `tls_client::https_connect` for each daemon.

`just preflight` green; `just acceptance` green (5 passed / 4 G1b
ignored). G1a now proves cluster formation + TLS dist + Phoenix
HTTPS endpoint end-to-end across three real daemon processes.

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

## Known landmines

Surface when a phase reaches them. Full detail in `backlog.md`
*BEAM-compat bugs (substantial substrate)*:

- `apply_fun` cannot park on closure-side receive. All
  iterator-shaped `lists:*` + `maps:*` HO intercepts have been
  dropped this round (their `.beam` user-module bodies use the
  regular CallFun path, no apply_fun barrier). The substrate fix
  remains needed for `maps:update_with/{3,4}`, `ets:foldl/foldr`,
  and the telemetry intercept removal.
- `bs_get_integer2` Unaligned deferral on sub-byte boundaries.
- `telemetry:*` no-op intercepts -- Phoenix handlers silently never
  fire. Blocked on `apply_fun` trap+resume.

Phase 7 prep (no blocker, just sequencing): cold-start benchmark
harness for Z4, perf workload definition.

## Task-list reconciliation (the #1-72 map)

The open tasks map onto the phases as follows; closed tasks built the
foundation ("what already works" above).

| Phase | Open tasks |
| ----- | ---------- |
| 0 -- Dispatch foundation | (done; #71 closed) |
| 1 -- File I/O | (done; #70 closed via 1A+1B+1C+1E+1F) |
| 2 -- Dual-impl + gap-fill | (done; setup + batches 1-5) |
| 3 -- OTP boot | (done; empirical loop, OTP leg) |
| 4 -- Elixir/:logger boot | (done; empirical loop, Elixir leg) |
| 5 -- Phoenix/bandit boot | (done; empirical loop, Phoenix leg) |
| 6.1 -- daemon endpoint bind | (done; g1a_endpoint_listens_on_each_node) |
| 6.2 -- HTTPS endpoint bind | (done; G1a TLS handshake green) |
| 6.3 -- G1b assertions | #25 (Phoenix-boot acceptance) |
| 7 -- close-out | #26, #31, #32, #33 + quality tail in `backlog.md` |

**#72** ("boot the Elixir + logger + Phoenix OTP application tree") is
the empirical loop itself; it spans Phases 3-5 and is not a single
chunk.

## Recent discoveries

Distilled to the durable points; older arcs pruned (the git log is
the canonical narrative).

- **logger_server "Exit normal" mystery closed.** Root cause was
  `dreamvm_boot_driver.erl` missing `unlink(Pid)` after each
  kernelProcess `start_link` -- the OTP `init.erl::start_in_kernel/5`
  shape DREAM hadn't fully copied. The link stayed live, the driver's
  eventual normal exit propagated `{'EXIT', Driver, normal}` into
  every gen_server-kernelProcess's mailbox, gen_server's `decode_msg`
  matched the parent-exit shape and ran terminate -> the named
  `logger` ETS table was freed -> every `logger_config:get/2` after
  raised badarg. One `.erl` line per success arm; `.beam` fixture
  regenerated. The trace `DREAMVM_TRACE_EXIT_TO=name` (added this
  session) was the diff-isolation tool.

- **Single-daemon variants are now green.** Both
  `g1b_single_daemon_no_dist_get_returns_liveview_html` (regular
  gate, dist-less) and `g1b_single_daemon_get_returns_liveview_html`
  (acceptance gate, dist-enabled) return real 200 OK with the
  LiveView mount markup. The substrate works for one daemon end to
  end -- request handling, autoload, IR lowering, Plug pipeline,
  Phoenix.LiveView.Static render. The remaining gap is multi-daemon
  contention; see *Now* + task #16.

- **Scheduler ghost-pid skip.** Defensive panic at
  `Scheduler::run_one`'s "pid in run queue, no Task" path converted
  to a skip-and-redequeue loop. Hit at multi-daemon scale when a
  signal-wake races a concurrent exit; OTP-faithful to no-op a dead
  pid in the queue. Scrubbing the queue at `remove_task` time would
  be O(n) per exit; the skip is O(1).

- **Daemon scheduler threads now run with 32 MiB stacks.** Both the
  no-dist path (`drive_scheduler_until_signal`) and the dist-enabled
  path (tokio multi-thread runtime workers) hit apply_fun-on-Rust-
  stack recursion through Phoenix.Logger / Inspect.Algebra; the
  default 2 MiB tokio worker stack overflows in debug builds.
  Working margin until `apply_fun` trap+resume substrate lands.
  Mirrors the in-process probe workaround.

Implications for the architectural-debt list in `backlog.md`:

- The "Move trap state onto Process" cleanup (backlog cleanups #2)
  remains demoted -- no primary justification.
- The "telemetry:* no-op intercepts" landmine is NOT a critical-path
  blocker for G1b; demote back to its original substrate-cleanup tier.
- New *Known issues (latent)* entry: 3-daemon GET flakiness (#16) +
  WS phx_reply early EOF (#17).

ADR 0012 (Rust-AC sunset) remains parked; the original "purely
subtractive" framing was too optimistic because the Rust
`ApplicationController` is plumbed unconditionally into
`ProcessBifCtx::application` and `dispatch_application_controller`
intercepts `application_controller:*` regardless of the OTP/Rust
selector. A real sunset needs to remove the intercept, repoint
`seed_sys_config` / `seed_app_env` to write into OTP's `ac_tab`
via `ets:*` directly, and ensure `application_controller.beam`
end-to-end owns the gen_server protocol. Sequence behind closing
G1b.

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
