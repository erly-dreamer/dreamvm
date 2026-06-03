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
substrate program).** Seven iters landed this session. The in-process
probe at `crates/dreamvm/tests/phase6_3_liveview_mount.rs` returns a
real 200 OK with the rendered Phoenix LiveView HTML
(`<div id="counter">0</div>` + increment button + present-list) after
all seven. The 3-daemon cluster path still has one open blocker
(below). Each iter unblocked the next stop on Bandit's HTTP/1.1
request-handler path:

- iter 1: `ssl:peername/1` + `ssl:negotiated_protocol/1` native
  shims. Bandit's `DelegatingHandler:init/1` calls peername
  immediately; the initial-handler's ALPN dispatch calls
  negotiated_protocol. Both OTP impls route through
  `ssl_gen_statem`, which DREAM's Resource-backed socket cannot
  match. `TlsSocketState` now captures the ALPN bytes at
  handshake-complete time.
- iter 2: `erlang:decode_packet/3` for `:http_bin` + `:httph_bin`.
  Bandit's HTTP/1.1 socket reader uses these packet types to parse
  the request line and each header. OTP exposes only a NIF; the
  autoloaded body raises `nif_error`. DREAM ships a native parser
  covering the four return shapes (`{ok, packet, rest}`,
  `{more, undefined}`, `{error, invalid}`, `{ok, :http_eoh, rest}`).
- iter 3 + 4 + 5: `bs_match_string/4` end to end --
  `BinaryMatchContext::match_bytes` + IR `Instruction::BsMatchString`
  + the interp dispatch arm. Phoenix.Controller's Accept-header
  parser uses bit-string matching; without this opcode the entire
  `Phoenix.Controller` module failed to lower at autoload and any
  router that dispatched through it crashed.
- iter 6: wire `Plug.Session` + `:fetch_session` into the acceptance
  app's `:browser` pipeline so the LiveView static-render path's
  `get_session/1` does not raise `ArgumentError`.
- iter 7: `crypto:pbkdf2_hmac/5` natively (RFC 8018 §5.2 over the
  same 14 HMAC digests as `crypto:mac/4`). Plug.Crypto.KeyGenerator
  derives the LiveView mount-token signing key via this BIF;
  without it Phoenix.LiveView.Static crashes when signing the mount
  payload.

The probe is also instrumented with autoload entry/exit + per-load
parse+lower timings (`dreamvm-autoload-entry`,
`dreamvm-autoload-exit`, `dreamvm-load`) so the next iter has a
durable diagnostic surface for any autoload-park or slow-lowering
question.

**Cluster path still ignored.** Bisection finding (this session):
the cluster G1b failure is NOT cluster contention. A new
single-daemon variant `g1b_single_daemon_get_returns_liveview_html`
(at `crates/dreamvm-acceptance/tests/cluster.rs`) reproduces the
same failure mode -- the daemon-vs-in-process-probe gap is the
substrate issue, regardless of clustering.

Empirical findings from instrumenting the daemon path:
- TLS handshake completes in microseconds when polled (timestamp
  trace shows `starting TLS handshake` -> `TLS handshake OK` span
  ~916 microseconds wall-clock).
- The trap_io spawned future runs OK on a worker; tx.send returns
  Ok (verified by per-trap diagnostic prints).
- The scheduler's `resume_completed_traps` IS being called
  repeatedly (sched-resume "has_pending after retain, calling
  drain" fires continuously while traps are queued).
- BUT after the daemon's TLS handshake completes, the BEAM-side
  bandit handler never starts. The acceptor process's trap result
  is sent but appears not picked up by drain within the test
  budget. The test process eventually times out and SIGTERMs the
  daemon; the listener begins terminating; pid_x's trap fires
  *during* shutdown so its result is dropped (process already
  reaped by retain).

The G1b cluster test body is fully wired for when this closes:
- `get_with_retry` helper (settle + bounded retry; tuned to avoid
  pounding the daemon's acceptor pool past max_restarts);
- `extract_phx_id` + `extract_phx_attr` helpers to pull the
  LiveView mount credentials (id, session, static) from the
  rendered HTML;
- the `phx_join` message interpolates the extracted topic and
  signed tokens so the LiveView channel mount can verify them.

**Definition of done (Phase 6.3):** the 4 G1b tests flip from
`#[ignore]` to passing under `just acceptance`. The in-process probe
proves the substrate; the cluster path is the next-iter target.

## Up next

**This session's substrate progress:** the daemon's `io:put_chars`
badarg cascade was the root cause that took the boot tree down
before the test client connected. Fixed by native shims for
`io:put_chars/{1,2,3}` (write directly to host stdio, mirroring the
existing `io:format` intercept). Plus three more NIF-stub BIFs the
boot path hits: `erlang:posixtime_to_universaltime/1` (Howard
Hinnant's days-from-civil algorithm), `erlang:
universaltime_to_localtime/1` (identity at v0.5; single-tenant has
no user timezone), `erlang:ref_to_list/1` (charlist of
`Ref::Display`), `io:printable_range/0` (returns `unicode`).
After these, the dist-less daemon trace shows:

```
13:13:43.613 [info] Running DreamAcceptanceWeb.Endpoint with Bandit at 0.0.0.0:NNNNN (https)
dreamvm daemon: started application dream_acceptance
13:13:43.617 [info] Access DreamAcceptanceWeb.Endpoint at https://localhost:NNNNN
```

The Phoenix + Bandit endpoint binds, the daemon prints the URL.
The test client's TLS handshake completes:
`dreamvm-tls-accept tcp ok` + `dreamvm-tls-accept tls ok` for the
acceptor pid, then `dreamvm-trap-drain owner=... -> ok` resumes
that pid with the real `{ok, sslsocket}`. **But the GET still
times out**: the acceptor resumes but the response never reaches
the test client. The 4 sibling acceptor traps go to DISCONNECTED
in the same drain (the listener is being torn down at the same
time), which suggests an internal cascade is still in flight when
the connection arrives.

**Remaining failure path (smaller now):** seven
`logger_config:get/2 badarg` exceptions per boot, originating from
`logger_server` (pid 3 in the trace) exiting `Exit normal` mid-boot
-- which destroys the named `logger` ETS table it owns, then every
process that subsequently logs hits `ets:lookup(logger, _) ->
badarg`. Why logger_server exits normally during DREAM's daemon
boot (it should live the whole VM lifetime in OTP) is the open
question; needs registered-name labeling in the exception trace to
confirm the supervisor that's sending the stop signal.

**One substrate root cause closed this session.** `EtsRegistry::
handle_owner_exit` (`crates/dreamvm-ets/src/registry.rs`) was fully
implemented but never invoked. Wiring it into the scheduler's
process-exit path (`Scheduler::cleanup_owned_ets_tables`) collapsed
the secondary cascade: before the fix, `Phoenix.Tracker:init/1` ran
**7 times** in the dispatch trace as the parent supervisor kept
restarting it (each retry's `:ets.new(name, [:set, :named_table,
...])` raised `:badarg` because the prior pid's table still lived).
After the fix, `Tracker:init/1` runs once. The Shard-broadcast crash
is the same one without an ETS leak repeating it.

**Next-iter targets** (ordered by leverage):

1. **Diagnose why `logger_server` exits "normal" during boot.** Pid
   3 in the dispatch trace is logger_server; it runs init/1
   successfully, then later `Apply logger_server:terminate/2 ->
   user_module` followed by `Exit normal`. Something is sending it
   a `{system, _, stop}` (or its supervisor is shutting it down).
   Trace its mailbox or the supervisor's `which_children/1`
   immediately before. Could be a misfire in DREAM's
   `application_controller` intercept tearing down kernel mid-
   boot, or an OTP-side cascade we haven't surfaced yet.
2. **Add registered-name labeling to the exception trace** so we
   don't have to grep dispatch lines to identify which pid is
   logger_server / dream_acceptance_sup / etc. The trace's pid is
   numeric; adding the registered name (where set) would make the
   exception trace self-describing for future iters.
3. **Map the GET request handler dispatch.** Even with the residual
   logger badarg, the Bandit acceptor pid is resuming with a real
   TLS socket; the request handling SHOULD work for that one
   connection. Add `DREAMVM_TRACE_DISPATCH=1` to a GET-only run
   and follow the resumed acceptor pid past the trap-resume point
   to see exactly what it dispatches next (or where it parks).

The trap-substrate diagnostics (`DREAMVM_TRACE_TRAPS`,
`dreamvm-tls-accept`, `dreamvm-trap-drain ... -> DISCONNECTED`,
`dreamvm-trap-resume pid=... -> wake|drop`,
`DREAMVM_TRACE_EXCEPTIONS=1 -> dreamvm-exception pid=... class=...
reason=... frame0=...`) + the dist-less single-daemon variant +
`drive_scheduler_until_signal` + `cleanup_owned_ets_tables` are
durable infra; they stay on `main` to keep the next iter cheap.
The `g1b_single_daemon_no_dist_get_returns_liveview_html` test is
the focused empirical-loop probe.

When the daemon GET returns 200, drop the `#[ignore]` from both
`g1b_single_daemon_get_returns_liveview_html` and
`g1b_liveview_mounts_over_https`. Then move on to
`g1b_pubsub_broadcast_crosses_nodes`,
`g1b_presence_diff_crosses_nodes`, and
`g1b_rolling_reload_keeps_sessions`.

## Last completed

**Phase 6.3 ETS owner-exit cleanup + diff-based root-cause naming.**
`EtsRegistry::handle_owner_exit` was wired into the scheduler's
process-exit path via `cleanup_owned_ets_tables`, mirroring
`close_owned_ports`. Without it, a supervisor that creates a named
ETS table in `init/1` and later dies leaks the table; the parent
supervisor's restart re-runs `init/1`, which raises `:badarg` on
`:ets.new(name, [:named_table, ...])` because the prior table is
still live. Phoenix.Tracker is the load-bearing case: this fix
collapsed `Tracker:init/1` retries from 7 to 1 on the dist-less
daemon trace. (The Shard-broadcast crash that triggers the FIRST
Tracker death is the still-open primary gap; see *Up next*.)

Two trace-substrate diagnostics also landed:

- `dreamvm-trap-resume pid=... -> wake|drop` on the scheduler's
  resume_completed_traps path (gated on `DREAMVM_TRACE_TRAPS`).
- `dreamvm-trap-drain owner=... -> DISCONNECTED` on the drain's
  `TryRecvError::Disconnected` branch (a tokio driver task that
  dropped its sender without producing a result; surfaces
  daemon-shutdown-induced trap cancellation that would otherwise be
  silent).

**Phase 6.3 substrate-gap re-diagnosis (prior round).** Two rounds
of diagnostic work this session; the second round inverted findings
from the first. End state of the prior round:

- The trap drain works (`dreamvm-trap-drain owner=... -> ok`
  proven for pid 119 end to end).
- Dist is NOT the cause (a new dist-less single-daemon variant,
  `g1b_single_daemon_no_dist_get_returns_liveview_html`, hits the
  same hang).
- The actual gap is between the acceptor's resume from
  `ssl:transport_accept/1` and the synchronous `gen_server.call`
  chain `Connection.start` issues
  (`DynamicSupervisor.start_child` -> `:ssl.controlling_process/2`
  -> `send/2`). Pid 119 disappears from the trace at that boundary.
- The harness's `tcp_connectable` pre-flight probe permanently
  removed ThousandIsland acceptors (their `:transient` restart +
  `{:error, :closed}` normal-exit branch) -- removed it from the
  single-daemon GET tests so the pool isn't drained out from under
  the test.
- The dist-less daemon `run_node` no-node-name path now drives the
  scheduler on a dedicated `std::thread::spawn` thread (mirroring
  the working in-process probe), `drive_scheduler_until_signal`.
  Previously it just parked on `wait_for_shutdown()` with the
  scheduler never advanced.
- `op_raise` no longer panics in debug builds on non-class X[0]
  (it now silently coerces to `error`, matching OTP's
  `erts_sanitize_freason`); the in-process probe
  `phase6_3_liveview_mount.rs` now returns 200 OK in release.
- New durable instrumentation: `DREAMVM_TRACE_TRAPS=1` emits
  `dreamvm-trap-{arm,future,drain,retain}` on the trap substrate
  and `dreamvm-tls-accept` on TLS handshake completion. The
  daemon's batch driver was rewritten with `block_in_place` +
  larger batches; the dist-enabled path retains `tokio::task::
  block_in_place` over the batches (no longer relevant for the
  no-dist path which uses the std::thread split).

The four G1b tests stay `#[ignore]`d; the new
`g1b_single_daemon_no_dist_*` variant is **not** `#[ignore]`d but
fails -- it is the focused empirical-loop probe for the substrate
gap; *Up next* names the next-iter targets.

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

This session's diff (probe vs dist-less daemon
`DREAMVM_TRACE_DISPATCH` streams) named the root cause as the
`io:put_chars` badarg cascade -- `whereis(standard_io)` /
`whereis(standard_error)` returned undefined (DREAM has no
io_server at v0.5), OTP turned that into `badarg`, every log line
killed the calling process, the whole supervision tree unwound
before the test client connected. Closed by native shims for
`io:put_chars/{1,2,3}` plus four other NIF-stub BIFs the boot path
hits (`erlang:posixtime_to_universaltime/1`,
`erlang:universaltime_to_localtime/1`, `erlang:ref_to_list/1`,
`erlang:pid_to_list/1`, `erlang:port_to_list/1`,
`io:printable_range/0`). After these the dist-less daemon trace
shows the Bandit endpoint print its URL and the TLS handshake
complete cleanly.

Two earlier hypotheses inverted along the way: the trap drain is
fine; dist is not the cause; the "Phoenix.Tracker.Shard broadcast
crash" we thought was the root cause was actually a downstream
effect of the io:put_chars cascade collapsing the logger surface.

Substrate housekeeping that landed alongside:

- `EtsRegistry::handle_owner_exit` wired into the scheduler's
  process-exit path (`cleanup_owned_ets_tables`); supervisor-
  restart loops no longer leak named ETS tables. Phoenix.Tracker:
  init/1 retries dropped from 7 to 1.
- ETS BIF dispatch now emits `dreamvm-dispatch` lines (the
  `module_name == "ets"` arm bypassed the trace previously; the
  silent calls were a diagnostic gap that burned cycles this
  session).
- New env-gated diagnostics: `DREAMVM_TRACE_EXCEPTIONS=1` emits
  class + reason + first stack frame at every uncaught
  exception; `DREAMVM_TRACE_TRAPS=1` already emitted arm/future/
  drain; this session added `dreamvm-trap-resume` (pid wake/drop)
  and `dreamvm-trap-drain owner=... -> DISCONNECTED` (silent
  task abortion).
- The `phase6_endpoint_bind{,_https}.rs` tests run BootExecutor
  on a 32 MiB scoped thread to avoid the debug-build stack
  exhaustion from OTP-side Inspect.Algebra recursion through
  apply_fun (substrate gap per CLAUDE.md). Future Phase 6.x
  in-process tests need the same workaround until the apply_fun
  trap+resume substrate lands.

Implications for the architectural-debt list in `backlog.md`:

- The "Move trap state onto Process" cleanup (backlog cleanups #2)
  remains demoted -- no primary justification.
- The "telemetry:* no-op intercepts" landmine is NOT the G1b
  blocker; demote back to its original substrate-cleanup tier.
- The ETS owner-exit wire-up (this session) is one of the v0.3
  post-mortem latent bugs cleared; the matching `port owner-EOL`
  is now in `close_owned_ports` (confirmed wired); the
  `ResourceDropHook always None` (v0.3 post-mortem) is the
  remaining one in this class.
- New backlog *Known issues (latent)* entries: ETS dispatch trace
  gap (fixed), pid_to_list/port_to_list missing (fixed),
  trap-driver task abortion silent on listener close,
  logger_server exits "normal" mid-boot (open), Inspect.Algebra
  debug-stack workaround in tests.

The other top cleanups (eliminate sync `block_on` in BIFs,
event-queue dist→scheduler, sunset Rust-AC) remain valid
substrate-hardening chunks but are NO LONGER on the critical path
to closing 6.3. They land as separate, dispatchable cleanups
behind the empirical loop.

ADR 0012 (Rust-AC sunset) was attempted at session start; the
actual scope turned out substantially larger than the ADR's
"purely subtractive" framing. The Rust `ApplicationController` is
plumbed unconditionally into `ProcessBifCtx::application`
(`sched/lib.rs:875`) and `dispatch_application_controller`
intercepts `application_controller:*` regardless of the OTP/Rust
selector. A real sunset needs to: remove the intercept, repoint
`seed_sys_config` / `seed_app_env` to write into OTP's `ac_tab`
via `ets:*` directly, and ensure `application_controller.beam` end-
to-end owns the gen_server protocol. Park ADR 0012 implementation
until the work is sequenced behind closing G1b.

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
