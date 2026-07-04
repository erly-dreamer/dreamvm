# DREAM backlog

The durable v0.7-and-beyond queue. The rolling plan -- *Now* plus the
immediately-next item -- lives in `plan.md`; this doc holds everything queued
behind it. Forward-looking only: no tombstones, no "done"/"CLOSED" records --
git history + the design/ADR docs carry the past (the milestone arc lives in
`docs/design/02-roadmap.md`; current release state in `docs/perf/status.md`).

This queue holds: the v0.7 OTP-parity residuals (behavioral parity + performance
parity + NIFs -- everything that makes DREAM a full drop-in OTP replacement), the
v0.8 Rust<->BEAM interop + test-suite work, the v0.9 DREAM-only + pre-1.0-polish
work, the trigger-gated CONTINGENT items (narrowed to non-surprises -- see the
Classification), and the permanent OUT-of-scope record. The BEAM-compat parity
backlog proper is empty -- a NEW divergence surfaced by differential testing is a
bug to fix now, not a queued item.

> **RULE -- delete-on-completion (no tombstones).** When a chunk
> LANDS, its backlog entry is **REMOVED** from this file. The durable
> record is the git commit plus the design / scope / crate doc -- never
> a "-> LANDED" / "DONE" / "CLOSED" / "RESOLVED" / "(done)" marker left
> in place here. Marking an entry done instead of deleting it is a
> process error; this file is forward-looking only and carries no
> history. A forward entry MAY name a landed prerequisite when it
> genuinely sharpens the remaining work (e.g. "build X on the now-landed
> Y seam"), but a past-tense done-record is not a forward entry.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
  This doc carries a one-line pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*;
  this doc is decided-not-done only.
- **Out of scope** items are named explicitly so a cold reader
  sees what we declined.

**Grooming** rides chunk boundaries: close done (delete the entry
per the rule above), reclassify stale, promote ripe. This doc is
forward-looking; tombstones belong in git.

## Classification

Per `docs/stewardship/scope-and-completeness.md` + `docs/design/02-roadmap.md`
(the milestone arc). Every live entry is one of:

- **v0.7 / OTP parity.** EVERYTHING that makes DREAM a full drop-in OTP
  replacement -- with the **no-surprises rule**: ZERO functional gap vs a
  standard / mise-pinned OTP 29 build, i.e. no `notsup`/`badarg`/stub/wrong-output
  anywhere the reference OTP 29 SUCCEEDS. Two co-equal halves: (a) BEHAVIORAL
  parity -- BIF/semantics, observability, distribution, multi-scheduler
  correctness; and (b) PERFORMANCE parity -- the dispatch cliff, the JIT, R6
  scheduler scaling, the GC perf levers, io_uring, the perf rigs, cold-start.
  PLUS NIFs (native reimpl of OTP's NIF surface, incl. the OpenSSL-backed crypto
  completeness). OTP-feature parity delivered by CONSUMING an erly crate
  (hot-upgrade/`release_handler`, the trace/`fprof`/`eprof`/crashdump tools,
  dist-pool/reconnect, `net_kernel`, code-host, `.boot` `$ROOT`, `+pc unicode`)
  is OTP parity and lands HERE -- erly-consumption is the MECHANISM, not a
  separate bucket. v0.7 is SUPPOSED to be large; do not try to shrink it. (The
  BEAM-compat parity backlog proper is empty; a NEW divergence found by
  differential testing is a bug to fix now, not a queued item.)

- **v0.8 / Rust<->BEAM interop + test-suite work.** Two homes: (a) Rust-side
  interop quality-of-life -- the ergonomics and the "runs on DREAM but not BEAM"
  novel surface (the owner's large out-of-backlog design set folds in here
  later); and (b) ALL test-suite work -- test-suite improvements, test
  performance / parallelism, fuzzing, flake-gating, the loom harnesses, proptest
  / property-oracle expansion, the high-N scheduler sweep, and the test-support
  migration. Named so a cold reader does not mistake it for near-term product
  parity.

- **v0.9+ / DREAM-only high-value + pre-1.0 polish.** DREAM doing what BEAM
  cannot while staying BEAM-compatible, plus the behavior-neutral road to 1.0:
  refactoring, crate-splitting, cleanup -- `dreamvm-sched` decomposition, the
  `dreamvm-etf`/`erly-etf` dedup, the design-debt refactoring notes
  (dependency-DAG, the `apply_fun`/`BifReturn` substrate redesign) -- and the
  beyond-BEAM deployment targets (WASM/embedded/unikernel). Speculative +
  structural; future-valuable, so NOT permanent-OUT.

- **CONTINGENT -- fix-on-trigger, NARROWED by the no-surprises rule.** Because
  v0.7 OTP parity means ZERO functional gap vs the pinned OTP 29, CONTINGENT NO
  LONGER holds "OTP does it, DREAM `notsup`/`badarg`/stubs, fix-on-trigger" items
  -- those are surprise-generators and moved to v0.7. CONTINGENT keeps ONLY: (a)
  capabilities the pinned OTP 29 ALSO lacks (DREAM matching `notsup` = parity,
  e.g. a NIF-absent optional build mode); (b) external-dependency-blocked work
  (Rust `alloc_error_hook` #51245 stabilization); (c) genuinely non-OTP-parity
  behaviour (multi-tenant primitives, single-tenant adversarial-bytecode
  hardening, atom-GC -- OTP does not do these either); (d) DORMANT perf levers
  that are "could-be-faster," not "broken" (JIT y_stack, IR instruction-count,
  X-register scale, CATree ETS, lock-free atom read-path, TLS session resumption,
  acceptor-pool single-mutex, `unsafe-*` gates, streaming/mmap `.beam` load, DT-6
  dialyzer-perf). Plus the acceptable NON-functional divergences that are not
  gaps at all: where OTP is itself non-portable or the value is VM-internal
  (map / atom-index iteration order, `erts_debug` heap estimates), degenerate
  failure-mode races, and ops/packaging tooling on a separate axis (install
  layout, `erl_call`/`heart`/`run_erl`). Read CONTINGENT as "not a surprise for
  standard OTP code," not "owed."

- **NORTHSTAR (1.x / 2.0).** ONLY the pure-Rust / erly-`NodeSubstrate`
  convergence (ADR 0011) -- DREAM's VM substrate meeting erly's OTP-service hosts
  on the `NodeSubstrate` seam. A separate post-1.0 program. (The crate-splitting
  / structural cleanups that used to sit here moved to v0.9.)

- **OUT.** Principled PERMANENT non-goals -- antithetical to DREAM's
  design/strategy, so no milestone brings them IN absent a fresh ADR with a real
  trigger (contrast CONTINGENT, which already has a path in): DREAM-specific
  OpenTelemetry surfaces, the C NIF ABI, reimplementing every OTP module from
  scratch, wxErlang (headless-only), proprietary `mFn` VM hooks. NB multi-tenant
  primitives + `gen_sctp` are CONTINGENT (named triggers), NOT OUT; Rust-native
  gen_server hosting is NORTHSTAR, not OUT; and WASM/embedded/unikernel targets
  are v0.9 beyond-BEAM (parked, not declined).

## Grooming disciplines

Rules that govern classification + grooming; apply when promoting or demoting any
entry.

1. **Perf root-cause rule.** A perf deferral must NAME its cause. "Slow, we never
   pinned why" is not a deferral -- it is investigation work until the cause is
   known (typically the interpreter dispatch cliff -> the JIT, or multi-scheduler
   migration). Any easy + SAFE win, take it; only systematically-hard /
   larger-design / JIT-dependent residuals defer, each with an explicit root-cause
   attribution. An entry that cannot name its cause is mis-filed.

2. **"Can't byte-match" is not a deferral.** For a FUNCTIONAL surface, "we can't
   reproduce C BEAM's exact bytes" is never a reason to leave it unimplemented. A
   dead-or-wrong-output feature is a worse divergence than a faithful
   implementation whose absolute VM-internal values (heap words, `code_size`,
   table bytes, GC/io counts) differ. Implement the behaviour + shape; document the
   VM-internal values as such -- the posture taken for `statistics(io)` /
   `statistics(garbage_collection)`.

3. **100% BIF coverage bar.** Target 100% of the BIF surface a STANDARD OTP 29
   build exposes. Where OTP only provides a BIF through an OPTIONAL NIF that can be
   absent (socket_nif, exotic-curve crypto), DREAM matching the NIF-absent OTP
   behaviour -- honest `notsup` with the exact error shape -- COUNTS as covered (a
   real OTP build mode). The number driven to ZERO: any BIF where DREAM
   `notsup`/`badarg`s but a standard build SUCCEEDS. Tooling: `cargo xtask
   bif-gap-sweep` + the stdlib-coverage sweep. (Coverage != byte-match on
   VM-internal values.)

## Milestone shape

The live shape is the groomed sections below (the source of truth; specific counts
rot after each sweep). The arc: v0.6 shipped the parity gate; **v0.7 is OTP
parity** under the no-surprises rule -- the full drop-in surface (behavioral
parity + performance parity + NIFs, incl. crypto completeness), large by design
and absorbing the erly-consumption OTP-feature work (hot-upgrade, the
trace/profiling tools, `net_kernel`, code-host, `.boot` `$ROOT`, `+pc unicode`);
**v0.8 is Rust<->BEAM interop + ALL test-suite work**; **v0.9 is DREAM-only
high-value + pre-1.0 polish** (crate-splitting, refactoring, beyond-BEAM targets);
CONTINGENT is now NARROWED to non-surprises (OTP-also-lacks / external-dep /
non-OTP / dormant-perf -- the crypto/`public_key` exotic-curve + PQC tail, ssh,
socket/esock, native-records, and the jiffy/re/mnesia/output residuals moved into
v0.7); NORTHSTAR is the erly-`NodeSubstrate` convergence (1.x). See
`docs/design/02-roadmap.md`.

---

# v0.7 -- OTP parity (current release line)

**OTP parity = the full drop-in surface: behavioral parity + performance parity +
NIFs. Large by design. NO-SURPRISES RULE: no `notsup`/`badarg`/stub/wrong-output
anywhere a standard / mise-pinned OTP 29 build SUCCEEDS.**

- **[NIF]** NIF coverage completeness -- audit OTP 29's NIF surface vs DREAM's native reimpl; close any gap (v0.7 = OTP parity incl. NIFs).
- **[NIF]** Common-package NIF test coverage -- add acceptance/differential tests for widely-used real-world (esp. NIF-using) packages: cowboy + the crypto/hashing + JSON NIF families, to prove real-world NIF code runs.
- **[App-latency]** Meter-fix residuals: (a) switch attribution sampling from the standalone-aligned-node form to in-daemon `-eval`/cluster-rpc sampling into the live node; (b) an acceptance-tier N>1 WS-serving test so "0 errors at +S32" is CI-asserted, not just documented. See `docs/perf/experiments/meter-fix.md`.
- **[App-latency]** R6 serving half: connection handlers are socket-pinned (`[[scheduler-socket-pin]]`) so serving does not yet core-scale; the compute steal-on-idle half is default-on. See `docs/perf/status.md`.
- **[Substrate]** Cross-table process migration mid-flight: the serving daemon keeps static placement (a process stays where it spawned), concentrating +S N serving work on the boot scheduler. Sched-level `steal_enabled` defaults ON and the decoupled per-process delivery infra landed (`dreamvm-resources/src/decoupled_inbox.rs`, loom harness `tests/loom_decoupled_inbox.rs`), but the daemon serving path still forces `steal_on=false` (`daemon_cmd.rs:6986`) pending the serving-stall fix. Remaining blockers: preserve a `TrapWaiting` process's in-flight trap future across a move (ADR 0014 invariant #5), the spawn-time migration-race fix, and the migration-FIFO-flush loom harness; H6 port-migration follow-on. Mechanism intact + harnessed (`steal_on_idle`, `migration_handoff`, `fairness_redistribution_oracle`). See `docs/design/multi-scheduler-runtime.md` "After R6" + `decoupled-delivery-plan.md`.
- **[Substrate]** Mid-run preemption (JIT only): the interpreter preempts at function boundaries (`LatencyPolicy::should_yield(fcalls <= 0)` -> `InterpError::Yielded`); JIT Tier 1 does not yet generate yield-safe suspension points. Slots into the same `Yielded` machinery when the JIT becomes a headline execution path (ADR 0014, does not block multi-scheduler).
- **[Substrate]** ring / gen_server Gate-2 residual = the dispatch loop (`dreamvm-interp`, ADR-0018 dispatch-encoding/IR-count) + per-message `Term::copy_into` (`dreamvm-gc`/`-term`). Two follow-ups: per-slot `RwLock` reads are a real N>1 contention point (revisit with a multi-scheduler contention measurement); `Mailbox` remove-on-match is `VecDeque::remove(i)` = O(n) for a mid-queue match vs OTP's O(1) `erts_msgq_unlink_msg_set_save_first` (bites deep-prefix selective receive).
- **[Substrate]** Time-warp `+C` mode selection: DREAM classifies `+C` as `RaiseNotYet` (`daemon_cmd.rs:781`) and always reports `multi_time_warp`; OTP honours `+C no_time_warp`/`single_time_warp` (switches the reported mode + tightens the monotonic-time/offset guarantees). Every other observable time surface byte-matches OTP 29.0.1. Small: either honour the requested mode in `time_warp_mode`/`time_offset`/`tolerant_timeofday` reads, or document DREAM as a no-warp-behaviour node reporting the OTP-default label + decide whether `+C <non-multi>` should error loudly. Low priority. (`runtime_system_info.rs:794`)
- **[GC]** Old-heap-discard-on-major: OTP discards the old heap on every fullsweep (`erl_gc.c:2020-2025`, `OLD_HEAP=OLD_HTOP=OLD_HEND=NULL`) so `garbage_collection_info`'s `old_heap_block_size` returns to 0; DREAM compacts survivors into a fresh old gen + floors `old_limit` at `INITIAL_HEAP_SIZE`, so it stays non-zero -- a real `process_info`/`gc_info` differential after any fullsweep. RED repro committed (`gc_major_discards_old_heap_like_otp`, `#[ignore]`d). Fix touches 4 paths (`gc_major_refs`, the `unsafe` `gc_major_arena` region path, `hibernate`/`hibernate_roots`) + must size `young_limit` with `old_limit=0` and flip ~10 tests in both feature configs; land as a dedicated `gc/old-heap-discard` pass validated under default + `unsafe-arena` + the `DREAMVM_GC_VERIFY` tripwires. Owner `dreamvm-gc`; scoping in `c4-copying-collector.md`.
- **[GC]** Live-tagged x_reg root subset: both flip states root the full X register file; OTP narrows to the `live` operand, so DREAM over-conserves binaries in dead registers. ~19% sieve N=5000 lever; reinstate only behind a sound, independently-verified live-X source (the C12 `resume_live_x_extent` narrowing caused the GAP-9 UAF). See `c4-copying-collector.md` 9.11.15.
- **[GC]** Dispatch lever (interpreter) structural gap: the dispatch `match` tax + genuine-move clones (`op_move`, `gc_bif2` owned args). Stable-Rust encoding/IR levers exhausted; per ADR 0018 the structural residual is the JIT (`dreamvm-jit-cranelift`). See `docs/perf/status.md`.
- **[Term]** Refc-binary B-2: offset-sharing byte-aligned sub-binaries (`binary:part`/`split_binary` still copy the slice; the match context is already `Arc<[u8]>`-ready). Perf follow-on, behind a bench. See `experiments/arc-b-refc-binaries.md`.
- **[Process]** `message_queue_data => off_heap` fragment storage: store each message in a per-message heap fragment not scanned by the receiver GC. Path coded behind `#[cfg(feature="unsafe-arena")]` (`copy_message_home -> Arena::off_heap`), dead until the C4 copying collector is live-wired (S3). See `docs/design/process-flag-priority-and-offheap.md`.
- **[Process]** EEP-76 priority messages (OTP 28): a real parity gap on pinned OTP 29.0.1. Reception is enabled per-relationship via a priority alias/link/monitor; a message is sent as priority via `erlang:send(Dest,Msg,[priority])`/`exit_signal/3`. Open work: a priority lane in the mailbox scanned before the ordinary queue on every receive; enable-state tracking surfaced through `process_info(priority_messages)` (currently hardcoded `{_,false}`, `process.rs:5632`); `parse_send_opts` (`process.rs:1152`, currently badargs `[priority]`) + `exit_signal/3` (`process.rs:9763`, currently no option validation) plumbing to route `[priority]`; add `exit/3` (currently undef); priority-alias exit-signal routing; a dist hopefull-encoded priority marker follow-on. Medium; niche per OTP docs. Full divergence inventory -> `dreamvm-bif-erlang.md`.
- **[Process]** Signal-ordering chunk 4-5 residual (optional): chunk 4 -- a criterion A/B re-confirmation of the message hot path (`dreamvm-process/benches/inbox_recv.rs`); chunk 5 -- optional `.beam`-fixture breadth for arrival-order edge cases. See `docs/design/signal-message-arrival-ordering.md`.
- **[Process]** Newly-spawned process scheduling-latency tail: load-dependent + architectural (bounded park intervals + the 3-hop async steal/migration handoff stacking under core oversubscription). Re-measure on a clean/CI host before investing; the bounded ms-scale tail may already be acceptable. See `docs/design/multi-scheduler-runtime.md` (proactive wakeup-other poking).
- **[Process/peer]** `port_close` seq_trace-faithful exit signal: a trapping port owner under an active seq_trace token gets its send-serial bumped via the `deliver_send` path; a faithful version needs a `deliver_port_exit` sibling reusing `deliver_port_badsig`'s direct `push_with_token` in the reserved `dreamvm-process` table. Fold into the decoupled-delivery build.
- **[BIF-erlang]** `erlang:system_flag(schedulers_online, N)` -- the N>1 online-count adjustment tied to the multi-scheduler runtime (the single-scheduler contract is handled). Substrate item.
- **[Dist]** Group-leader remsh TARGET fidelity: the `user` process + synchronous io_request round-trip + `io:get_line`/`get_chars` routing are all wired; what is NOT yet proven end-to-end is a real interactive remsh session over a pty (line editing / history / completion on the remsh'd shell) -- a pty-harness check is owed. Forward constraint (CB-6): `erl_call` ships no io-server, so a remote `io:format` whose group_leader is the erl_call client blocks (OTP-faithful); erl_call must ship its own io-server. See `user-drv-remsh-investigation.md`.
- **[Stdlib]** `dreamvm-cli run` does not auto-discover the OTP stdlib `ebin` on the default code path, so a module calling a pure-Erlang stdlib fn (`lists:map/2`/`foldl/3` -- not native HO BIFs; the native HO set is only sort/2,usort/2,merge/3,umerge/3,filtermap/2,zipwith/3,zipwith3/4) returns `undef` unless `--pa <stdlib>/ebin`. daemon / `erl` / acceptance paths resolve it. Low-priority CLI default-codepath polish.
- **[Stdlib]** `meck`/`proper`/`triq` verification: `code:load_binary/3` (`dreamvm-interp/src/lib.rs:5142`) + `function_exported/3` (`stdlib.rs:1671`) already landed; re-gate on the remaining `apply_fun` trap+resume leg.
- **[Stdlib]** `rebar3 ct` failure noise: under `rebar3 ct` a failed CT test prints an extra `test_server:ts_tc` separator block OTP suppresses. Root: `ct_framework.erl:1004` `io:format(?def_gl, ...)` where `ct_default_gl` routes to CT's HTML log under a rebar3 port ancestor but to stdout under DREAM's headless `user`. Fix (a) a `ct_default_gl` parent-resolution heuristic for headless mode, or (b) drop `ct_error_notify`-class output when no port ancestor is available. Cosmetic (results + exit code correct). See `dreamvm-sched.md`.
- **[Observability]** `system_information:load_report/0` crashes the boot-driver watchdog: `erl_parse:parse_term/1` on the ~158K-token dump ~14s vs OTP ~34ms (the Gate-2 dispatch wall on `erl_scan`/`erl_parse`). The gen_server `load_report/2` path works. Tracks the dispatch lever.
- **[Network/TLS]** Verify OTP 29 default-on PQ-hybrid TLS group: confirm the pinned rustls provider negotiates `x25519mlkem768` as a default-offered group for dist-over-TLS / `ssl:*` against a default-config OTP 29 peer, or document the classical-group fallback loudly. Differential: TLS dist handshake vs a default-config OTP 29 node. (The SSH `mlkem768x25519-sha256` kex side is already proven.)
- **[Network/TLS]** ssh DREAM-client vs FOREIGN (OTP/OpenSSH) daemon: the residual is the single-scheduler reader-starvation / dispatch-cliff -- an idle stall to `{error,timeout}` and, only under heavy long-lived-daemon contention, an occasional strict-kex send/recv desync (the same delivery-timing race, not a framing/crypto fault). Tracked with the Gate-2 dispatch-cliff, NOT a crypto/negotiation bug (`dream_ssh_client_handshakes_against_otp_daemon` stays `#[ignore]`d). The active-mode reader-waker seam itself is verified (`tcp_active_idle_park_liveness.rs`).
- **[File I/O]** Async file I/O off the scheduler thread (currently blocks). Trigger: profiler shows file I/O blocking a scheduler thread. (Long-running I/O inside the host task already offloads to the tokio blocking pool via `BifReturn::Trap`.)
- **[App/OTP]** KA-4 -- native `file_server_2` as the SOLE file front door: retire OTP's `kernel_sup` `{file_server, start_link, []}` boot child + the interp `dispatch_file_bif` whole-file intercept together (sub-flips KA-4a/KA-4b). No correctness gap today (the native host installs only when `file_server_2` is unbound); gated on the perf bar measuring the double-path cost. High risk / low value. See `ka3-ka4-native-file-front-door.md`.
- **[App/OTP]** `sys` module: verified loadable via gen_server system-message dispatch; watch for `format_status/2` callback edge cases. Verify-item.
- **[Compat-tree]** Dispatch-loop perf wall (whole compat-tool tier): rebar3, Elixir/iex, typer/dialyzer boot through the same interpreter dispatch path; the usability floor is met, remaining is the Gate-2 ratio (~4.4-6.4x wall, ~2.6-5x RSS). Lever: the dispatch `match` tax + move/store/construct clones (`op_move`, `put_list`, `put_tuple`); hot workload `erl_scan`/`erl_parse`. Closing it un-ignores `dream_elixir_io_puts_matches_system` and unblocks `iex -S mix` / `mix test` / `mix release`. See `rebar3-empirical-investigation.md`.
- **[Compat-tree]** `.erlang` in the interactive REPL: `user_drv` starts consuming input concurrently with boot, so erlangrc's in-VM effects (`code:add_pathz`/`persistent_term:put`) are not reliably in place before the first evaluated line (visible to `dream erl -noshell`, not the piped interactive REPL). Fix: gate the interactive shell's first input-eval on erlangrc completion. OTP src `c.erl::erlangrc/0`. (The `-noshell` path is already pinned by `dream_dot_erlang_startup_diff`.)
- **[Observability]** Statistics key-parity: `statistics(io)` counts port-driver + console bytes but still not file/socket bytes via the `file`/`inet` BIFs (they bypass both chokepoints); remaining keys `run_queue_lengths`/`active_tasks_all`/`microstate_accounting` defer to multi-scheduler. See `coverage-status.md` + ADR 0016 section 4.
- **[Observability]** Trace-tool attach roadmap (ADR 0016 / observability design, O1-O8): `:dbg`/`:recon`/`observer_cli`/`etop` are IN, gated on match-spec evaluation + the IP-tracer port + cross-process `process_info`; the profiling collectors are ERLY-OWNED (future `dreamvm-bif-runtime-tools`); `:lcnt` is OUT (no OTP-shaped locks to count).
- **[Observability]** Trace match-spec actions that reshape the CURRENT triggering event take effect from the NEXT event: one follow-on spanning `{silent,_}` + `{enable_trace,_}` + `{disable_trace,_}` (OTP re-reads flags post-PAM, `erl_trace.c:1280`). Low priority (the next-event observable is correct).
- **[Observability]** SASL / `error_logger` multi-node report routing: single-node fidelity is in place; the remaining surface is multi-node / Phoenix-handler-install report routing (acceptance-class).
- **[Observability]** ERTS break-menu residuals: (1) `k` (process killer) renders the listing but is READ-ONLY -- the interactive `(k)ill (n)ext (r)eturn` sub-loop needs a multi-key read/dispatch protocol threaded through the break handler; (2) `d` renders the local sysname + dist verdict but not the connected-node/dist-entry enumeration (owned by the `DreamNode` task, not the scheduler this seam reaches); (3) `o` renders the live port COUNT, not per-port `=port:` blocks (no per-port snapshot). Honest partial renders. (`dreamvm-sched::break_info`)
- **[Observability]** `+stbt` scheduler bind type -- NUMA-aware CPU affinity via the `core_affinity` crate + tokio's `on_thread_start` hook. Multi-socket L3-miss lever; requires the multi-scheduler substrate.
- **[Monitor hooks]** `{busy_port,true}` / `{busy_dist_port,true}` live trigger. Option round-trips; the OTP-29 message shape is pinned (bare-port 4-tuple, `build_busy_port_monitor_msg` in `dreamvm-sched/.../helpers.rs`). Needs the missing substrate: sized port output-queue + watermark hysteresis + busy-flag/per-port suspend list + suspend-sender-on-busy/resume-on-drain (`port_command` writes host fd synchronously today; `busy_limits_*` parsed-then-discarded). 5-chunk plan: port queue+watermark -> busy flag+suspend/resume -> busy_port trigger+diff -> dist qsize back-pressure -> busy_dist_port trigger+diff. OTP refs: `erl_port_task.c`, `io.c`, `dist.c` (`+zdbbl`).
- **[Monitor hooks]** `system_profile` residual emitters + async dispatch (`runnable_procs` already correct/OTP-29-matching). OPEN: (1) `scheduler` must emit on scheduler-thread sleep/wake, not per reduction-slot -- needs the daemon park/wake seam + N=CPU active-scheduler count; (2) `runnable_ports`+`exclusive` have no analogue in DREAM's host-driven port model; (3) profile/system messages deliver SYNCHRONOUSLY (`deliver_external` inline) vs OTP's async `enqueue_sys_msg_unlocked`/`SYS_MSG_TYPE_SYSPROF` -- route through an OTP-style async system-message dispatcher.
- **[Resilience]** `cancel_timer` thread-safety under multi-scheduler. `dreamvm_timer` wheel has no documented thread-safety contract; verify/harden now that N=CPU shipped.
- **[Resilience]** Native panic contract P3-P7 (P1/P2 in plan.md Now). P3 poisoned `Resource<T>` = force-close/"already closed" + P7 `catch_unwind` around resource `T::drop` (land with NIF-3 resources); P4 `{rust_panic, TruncatedMsg}` ~256 B (native-process tier); P5 crash-path-only backtrace capture; P6 gate the daemon panic hook so isolated-dispatch CAUGHT catches don't overwrite the crashdump / spam stderr.
- **[Resilience]** Proactive sweep: raw process-heap `Term`s in Rust `static`s (arc-A class, third-strike prevention). Sweep every `static`-stored `Term` against "off-heap-detach + atomic" (candidates: `SYSTEM_LOGGER`/`ERROR_LOGGER`/`CPU_TOPOLOGY` `OnceLock<Mutex<Term>>`). Add a monitor/profile/logger-ENABLED slice to the periodic arc-A ASan matrix permanently (compute/serving rigs never set one -- how the last one hid).
- **[Resilience]** The four event inboxes are unbounded, no backpressure (per-socket delivery mpsc, inet-async inbox, dist inbox, connect queue). Under flood each grows until next drain; add boundedness or at least a depth metric.
- **[Cold-start]** Gleam DIV-2: `erl -noshell -eval` short-lived evals ~1.2s DREAM vs ~0.1s OTP (Gleam CLI spawns 20+/build for toolchain discovery). Root: DREAM's boot-script executor runs the full `no_dot_erlang.boot` (21 instrs) where OTP's ERTS runs it natively ~100ms. Not correctness; folds into the cold-start / dispatch-ratio arc. Owner: `docs/perf/`.
- **[Design-debt]** Opcode coverage 91.7% (132 active; 11 unsupported -- `set_tuple_element/3` pre-OTP-29 only, `executable_line/2`+`debug_line/4` coverage-instrumentation, native-record 187/188/190/191 stubbed always-branch, `put_record/6` now v0.7). Full audit `docs/process/coverage-status.md`.
- **[Docs]** Migration docs (pre-1.0 pass): `mix test` complex-suite residuals (`meck`/`code:load_binary/3` mocking + `telemetry`-instrumented tests, both need hex deps; first-day + multi-module OTP-behaviour suites green via `dream_elixir_mix_project_diff`); `tprof` end-to-end (fold into `docs/profilers-guide.md` when closed).
- **[Perf/JIT]** JIT reduction accounting (Tier 1) -- correctness. Self-tail-loop backedge check landed (S3b, `compiler.rs:812`); remaining gap is non-leaf/general per-shim `fcalls` charging (`lib.rs:14` -- `fcalls` reserved, not decremented per call). Owner `dreamvm-jit-cranelift.md`.
- **[Perf/JIT]** JIT `BifReturn::Trap` shim correctness -- correctness item. Owner `dreamvm-jit-cranelift.md`.
- **[Perf/JIT]** JIT Tier 2 (type-specializing) ACTIVE: fixnum `+`/`-`/`*` + `<`/`>=` guards specialize over the tagged word (compute 1.63x on parscale). Forward remainder for the `unsafe-jit` default-on decision: a quiet-host net-win A/B (`jit-net-win.md`) + the recursion correctness cliff (`jit-recursion-deopt.md`). Live program in `docs/perf/experiments/`; scope in `dreamvm-jit-cranelift.md`.
- **[Perf/JIT]** JIT readiness increments 1-2 (cheap, no scheduler wiring): remaining leaf type-test cohorts (`IsReference`/`IsPort`/`IsFunction`/`IsBitstring`/`IsBoolean`, then arity-shaped `IsTaggedTuple`/`TestArity`/`SelectTupleArity`) as shim+arm+equivalence-test each; data-access `Get*`/`Put*` need GC-touching alloc shims. Steps 3-6 (GC safepoints, calls, scheduler hot-loop) are large + trigger-gated. Ordered list in `dreamvm-jit-cranelift.md` "Current state -> Gate-2".
- **[Perf]** `compile_pattern/1` (Aho-Corasick, implemented) -- measure against the bar when the perf sweep runs.
- **[Perf-rig]** Dist-throughput large leg vs live C BEAM: run `scripts/perf-dist-throughput.sh` with `PAYLOAD_LARGE >= 65536` against a live peer to confirm the rig completes across the fragmentation boundary (wire-format already proven by `dist_fragmentation_wire_format.rs`).
- **[Perf-rig]** Phoenix-under-load rig (Class-1, `scripts/perf-phoenix-liveview-load.sh`, 4 modes) -- owed quiet-host re-runs; blocks HAMT large-map + X-register-scale + Class-1-bar triggers. Design `docs/design/remaining-perf-rigs.md` §2 (MANDATORY `systemd-run MemoryMax` + bounded counts, dispatch cliff makes heavy runs a box-killer).
- **[Perf-rig]** Class-1 saturation is the dominant application-throughput gap: DREAM ~52-70x slower than C BEAM on saturated pipeline throughput (~1870 vs ~98k-131k rt/s), same order as fib/sieve -- the dispatch cliff DOES carry into throughput-bound app paths (synchronous `pingpong` passes ~1.0x, RTT-bound). Fan-out mode ~2-3x is the within-reach part. Lever = dispatch-encoding/IR-count + mailbox/copy, NOT the JIT. Detail `docs/perf/status.md`.
- **[Perf-rig]** Class-1 fan-out residual is DISPATCH-bound not copy-bound (re-measured: fan-out+saturation moved ZERO after the large-binary copy fast path; payload is sub-64-B on-heap). Closing it needs the dispatch-encoding/IR-count + scheduler/mailbox lever. Follow-up: add a `--payload-size` knob to `ws-load-client` to exercise the share-eligible LARGE-payload fan-out shape (crate-source). Remaining measurement gaps (rig-extensions, not levers): headless-browser render, cross-node fan-out/presence measured single-node only.
- **[Multi-sched/R6]** io-strand / reader-starvation dispatch cliff under heavy N>1: the io-reply migration-strand leg can lose a trailing `io:format` line. Likely the same root as the +S>1 serving stall (steal migration corrupts cross-scheduler reply delivery); mitigated for serving via steal-off, but the migration-delivery seam is the ADR 0022 follow-up. `docs/perf/experiments/serving-multisched-stall.md`.
- **[Multi-sched/R6]** Serving does not core-scale: serving runs deliberately STEAL-OFF (correct, at S1 dispatch floor) after R6 #32 unmasked a stolen-connection-handler misroute (severed scheduler-pinned socket I/O misroutes gen_call replies) + an ETS `tid_term` UAF (both fixed). Core-scaling returns only when ADR 0022 FIFO-safe migration + socket-follow repairs the delivery seam (the remaining R6 half).
- **[Multi-sched/R6]** `suspend_process`/`resume_process` of a SIBLING-owned pid unbuilt at N>1 (debugger-only). The cross-scheduler request/reply resume primitive exists (built for process_info); needs its own `Suspend`/`Resume` signal+ack on it. Small follow-up.

## v0.7 OTP-feature parity via erly-crate consumption

erly-consumption is the MECHANISM; each item lands OTP parity -> v0.7. **CRITICAL:
all erly-side work happens in an isolated erly git WORKTREE** (`git worktree add`
off erly main), built + tested green there, and merged to erly main ONLY when
verified non-breaking -- dreamvm consumes erly, so a half-broken erly main breaks
dreamvm builds. After an erly merge, update + rebuild dreamvm against it. Push erly
FIRST when authorized.

- **[Code loading]** `.boot` `$ROOT` / `$<Var>` placeholder resolution -- ERLY-OWNED on the `erly-boot-script` side; DREAM consumes.
- **[Stdlib-coverage]** `net_kernel:dflag_unicode_io/1` -- ERLY-OWNED (route to `erly-net-kernel-tokio`) if a distribution consumer surfaces it.
- **[Hot-upgrade]** Release-handler dependencies + cluster semantics (gated on erly-owned `release_handler` / Chain A): add `file:rename/2`+`file:make_link/2` to the release-handler smoke list; document `code:atomic_load/1` cluster meaning (single-node atomic; cross-node needs `sync_nodes` or the DREAM 2PC path) and the DREAM-2PC-vs-`release_handler` division of labour (`docs/design/atomic_load-cluster-semantics.md`); `restart_emulator` in relup = clean shutdown in DREAM (fail loud on `restart_new_emulator` with `{error, no_erts_upgrade_path}`; no in-process restart loop -- rely on systemd/Docker).
- **[Erly-consume]** Net-new erly crates to consume (each names its wire-up location): `erly-dist-pool-tokio` (async multi-peer pool+reconnect+fan-out -> `dreamvm-node`, solves auto-reconnect + `DistInboxRouter`); `erly-trace-events`+`erly-tracer-client` -> new `dreamvm-trace`; `erly-fprof/eprof/msacc/cprof/cover` async clients -> new `dreamvm-bif-runtime-tools`; `erly-crashdump` (already wired as `dreamvm-logging::emit_text` round-trip oracle -- forward step is the `emit_text` -> `erly-crashdump-encode` swap, see below); `erly-process-info-tokio`+`erly-system-info-tokio`+`erly-persistent-term-tokio`+`erly-global-tokio` -> `dreamvm-host-runtime`; `erly-anchor-tokio` (peer cleanup-on-disconnect, tracing teardown); `erly-net-kernel-tokio` -> `dreamvm-node`; `erly-code-host-core` -> `dreamvm-host-runtime`/new `dreamvm-bif-code-host`.
- **[Erly-consume]** Erly-side roadmap to track: `erly-io-lib` broken intra-doc links fail erly's `doc` preflight (`write.rs:36`, pre-existing) -- fix next erly session; `erly-etf` is erly's leading 1.0 candidate (`dreamvm-etf`+`-distribution`+`-bif-erlang`+`-loader` depend -- clean the thin wrappers before Hyrum's Law); `erly-sys` is the last unfinished ADR-0008 oracle (`sys:get_state`/`replace_state`/`get_status` depend); pick up `erly-code-blocking`/`erly-port-info-blocking` triplets when erly ships them rather than reinventing the codec.
- **[Erly-consume]** NOT-to-consume guard (preempt future questions): `erly-*-blocking` variants (DREAM is tokio); `erly-genserver-*`/`erly-supervisor-host-*` (would bypass interp + break BEAM-compat); `erly-erl-ast`/`-rewrite`/`-core-erlang`/`-spec*`/`-types*` (static-analysis; only if Tier 2 JIT triggers); `erly-cluster*` full surface (control-plane, DREAM is a participant); `erly-mnesia`/`-dets`/`-disk-log`/`-ets-snapshot` (offline file readers).
- **[Erly-frontier]** Wave 1: DREAM-side `.boot` `$ROOT`/`$<Var>` consume -- erly `resolve_paths` exists; gated on the daemon populating `CodePathSources::boot_paths` (today empty, `dreamvm-code-server/src/boot.rs::path_dirs`). Wave 2: `+pc unicode` `~p` printable-range wiring -- thread a `PrintableRange::Unicode` selector from a DREAM `+pc unicode` flag into `print_single_line` (erly path exists, unreached). Wave 3: `erly-crashdump` public `CrashDump` builder (owned/builder ctor; today reader-only `from_bytes`), then swap `dreamvm-logging::emit_text` -> `erly-crashdump-encode` behind a non-regression fence (1.0 candidate).
- **[Erly-frontier]** OTP-feature -> erly-crate routing map (route newly-surfaced OTP gaps here as worktree chunks): `:erpc`/`rpc:call/4` -> `erly-rpc-tokio`; dist small-msg RTT lever -> `erly-rpc-tokio`/`erly-erldist-tokio` (bound by async round-trip machinery not encode); `.boot $ROOT` -> `erly-boot-script`; `:fprof`/`:eprof`/`:msacc` -> respective erly crates; `erl_crash.dump` gen -> `erly-crashdump`; `release_handler` -> `erly-release`; cluster ops -> `erly-cluster*`; `system_info`/`process_info`/`port_info`/`sys`/`net_kernel`/`global`/`persistent_term` cross-node -> respective `erly-*` crates; NodeSubstrate convergence -> `erly-node-substrate*`/`erly-supervisor*`/`erly-genserver*`/`erly-app-runtime*`; `erly_symbols::Pid` atomicity -> `erly-symbols`.
- **[Perf-rig]** Dist small-msg throughput lever is ERLY-OWNED: small leg on the bar boundary (median ~1.45-1.47x, host-noise-dominated). DREAM-side per-message encode/copy measured + REJECTED (no movement); the 8-byte RTT is dominated by the async round-trip (oneshot channel-hop + `select!` loop + syscalls, p50 ~16us). Lever lives on the erly async RTT path; the wire-identical zero-copy `send_into`+reused-read-buffer cleanup is on erly branch `perf-dist-small-msg-zerocopy` (merge on efficiency merits, not as the small-msg fix). `docs/perf/status.md` §4.

## v0.7 Crypto / PKI completeness (reclaimed from CONTINGENT under no-surprises)

The OpenSSL-backed OTP 29 crypto/`public_key` surface -- COMMITTED v0.7 work, not
fix-on-trigger. These are honest `notsup` today where a standard OTP 29 build
SUCCEEDS. (Part of the NIF crypto surface -- see the `[NIF]` completeness item.)

- **[Crypto/TLS]** OCSP stapling (single-tenant): `[tls] stapling=true` + `{stapling,...}` parse; requested -> warn-once + proceed. Impl path (rustls): custom `ResolvesServerCert` attaching cached `OcspResponse` DER per `CertifiedKey`, background AIA-fetch before `nextUpdate`, `with_cert_resolver`, client-side via custom `ServerCertVerifier`, wire `TlsConfig::stapling`.
- **[Crypto]** Password-hashing strategy (Crypto cluster).
- **[Crypto/PKI]** `public_key` `'Certificate'`/`'OTPCertificate'` re-encode: `der_encode`/`pem_encode`/`sign` land byte-exact for RSA/EC/SPKI; re-encode raises honest `notsup` (decode side lossily renders validity times + extension values -- needs a non-lossy cert decoder first).
- **[Crypto/PKI]** `pkix_path_validation/3` leaf: covers RSA+ECDSA+Ed25519; residual loud `notsup` for DSS/ed448/Ed25519ph/ML-DSA leaf sig algs (need prehash/PQC backends) + RSASSA-PSS with distinct MGF1 md (`rsa` crate ties MGF1 to signing digest).
- **[Crypto]** ECDSA exotic-curve backend gap (real backend gap, not class bug): P-256/384/521 correct; Koblitz/brainpool/binary families (secp256k1, brainpoolP*, sect*/c2*) raise honest `error:notsup`. `unwired_ecdsa_curve_error` already classifies; `k256` backs secp256k1.
- **[Crypto/PKI]** PKCS#8 der_decode residuals: legacy PBES1/DES-EDE3/AES-192 honest-`notsup`; SPKI deep-decode covers RSA+EC, residual DSA/ML-DSA/ML-KEM/SLH-DSA raise `notsup`.
- **[Crypto/PKI]** PKCS#12 (`.p12`/`.pfx`) cert-bundle loading (#75).
- **[Crypto]** RSA-PSS gaps (`dreamvm-bif-crypto`): distinct `{rsa_mgf1_md,X}` where X != signing digest -> `notsup`; a true RFC-8017 MAX-salt (`-2`) verifier. Doc'd in the crypto scope doc.

## v0.7 other OTP-parity gaps reclaimed from CONTINGENT (no-surprises)

COMMITTED v0.7 work -- standard/pinned OTP 29 SUCCEEDS here, so the old
"fix-on-trigger / promote-per-consumer" framing is dropped. Two carry an
engineering-decision flag (not a defer): `re` PCRE2 residue needs a libpcre2
C-FFI ADR (ADR 0009); native-record `put_record` is an XL `Repr::NativeRecord`.

Networking / distribution (OTP 29 esock is default-on; OTP ships ssh) -- `[Network]`:

- **[Network/TLS]** `socket`/`prim_socket`/`net` NIF host: DREAM loads the real `socket.beam`/`prim_socket.beam` whose `nif_*` bodies hit `nif_error(notsup)` (degrading like an esock-disabled OTP build; `gen_tcp`/`gen_udp` with `{inet_backend, socket}` work via shadowing BIFs). Build a real `socket_nif` host for the `socket:*`/`net:*` API directly (`dream_socket_module_diff.rs`).
- **[SSH]** `:ssh` + `:ssh_sftp` (OTP ships them). Open residual: the ssh reader-starvation blocker (`probe/ssh-handshake-blockers`).
- **[Network/TLS]** SNI server-side `{sni_fun, F}` callback -- rejected at `ssl:listen` with an honest error today; wire the tokio/rustls boundary into the Erlang fun.
- **[App/OTP]** `ERL_DIST_PORT` inbound EPMD bypass (`-start_epmd false`; the outbound bypass works) -- wire zero-EPMD inbound operation.

Native records (OTP 29 compiles native records; a module using them breaks in DREAM):

- **[Opcode]** `put_record/6` (opcode 189, OTP-29 native records): stub loads clean, stale call raises `error:{badrecord,Id}`. **Engineering-decision flag:** full impl is XL (`Repr::NativeRecord` + GC integration + per-VM `ErtsRecordEntry` table + module-load registration). `docs/process/coverage-status.md`.
- **[Term]** Native-record "always false" site inventory: the stance is encoded in 4 sites that flip together with `put_record` -- `erlang:is_record/1,2,3` (`type_tests.rs`) + the `is_any_native_record`/`is_native_record`/`get_record_elements`/`is_record_accessible` opcode arms (`dreamvm-interp`).

Stdlib / output fidelity (OTP succeeds; DREAM notsup/badarg or wrong output) -- `[Stdlib]`:

- **[Stdlib]** `re:` exotic-PCRE2 residue (engine is `fancy-regex`): PCRE2 recursion / DEFINE subroutines, `\R`/`\X`, possessive-quantifier edge cases, and PCRE2-only compile options (`dupnames`/`dollar_endonly`/`bsr_*`/`ucp`, accepted-and-discarded). None exercised by OTP stdlib / Elixir / Phoenix. **Engineering-decision flag:** close with a fresh C-FFI/libpcre2 ADR (ADR 0009). See `dreamvm-bif-erlang.md`.
- **[Stdlib]** `re` `{newline, cr|any}`: `lf`/`anycrlf`/`crlf` implemented; the `crlf` strictness residual (bare `\r`/`\n` still anchor, `.` excludes both) + `cr`/`any` are honest `notsup`. Needs a different engine or a full pattern-rewrite pass (same libpcre2 ADR).
- **[jiffy]** DREAM has only `jiffy:encode/1`+`decode/1`; land the arity-2 option matrix (`return_maps`/`uescape`/`pretty`/`force_utf8`/`use_nil`/`dedupe_keys`/`copy_strings`/`escape_forward_slashes`/`return_trailer`) + the documented divergences (EJSON-tuple decode default, lenient integer-key/improper-list/bigint encode, `invalid_json` vs `invalid_literal`).
- **[CLI]** `dream run` `~p` pretty-print wrap (NOT BEAM-compat): DREAM renders the `~p` grammar byte-for-byte but flat on one line where OTP's `io_lib_pretty` line-wraps past the print width -- values+grammar identical, print framing only. `dream run` stdout not byte-comparable to bare `erl` without whitespace canonicalisation (soak harnesses strip it). Wire `io_lib_pretty` line-wrapping. `crates/dreamvm-cli` run-path term printer.
- **[BEAM-compat]** `+fnl`/`+fnu`/`+fna` warning-mode honoring end-to-end (suffix parse landed as `VmFlags::filename_warning_mode`): remaining is the wrongly-coded-name channel in `list_dir` rendering (DREAM renders undecodable names via per-byte latin-1 fallback). Spans `dreamvm-cli`+`dreamvm-bif-file`+erly `fs_ops`. (Unobservable on the UTF-8 target -- the carried config field is the handoff -- but committed for the non-UTF-8 target.)
- **[mnesia]** Fragmented-table `mnesia_frag` deep API beyond basic frag access -- land the full frag-access API (the parallel-load flake is harness contention, not a gap). Surface + residuals in `docs/design/mnesia.md`. (The env-specific loopback-heal TEST blocker is split out to CONTINGENT -- it is a test-env issue, not a parity gap.)
- **[Stdlib-coverage]** `zlib:set_controlling_process/2` -- needs scheduler pid context (BIFs do not receive pid); wire the pid context through.
- **[Observability]** `memsup:get_memory_data/0`: returns `{Total, Alloc, undefined}` (system-only) vs OTP's `{Total, Alloc, {WorstPid, Bytes}}` from a live process scan -- add the worst-process scan. `dreamvm-bif-os-mon.md`.
- **[Code loading]** Cover-compiled module support -- load OTP cover-compiled modules.

Debugger / coverage completeness:

- **[BIF-erlang]** `kernel:erl_debugger` full attach (live breakpoint suspension + resume) on the existing `erts_internal:breakpoint/4` / `notify_breakpoint_hit/3` stubs.
- **[Stdlib]** `kernel:erl_debugger` (OTP 28+ process debugger) -- gated on the `erts_internal:breakpoint/4` BIFs above.
- **[BIF-coverage]** Drive the DREAM-notsup-but-standard-OTP-succeeds count to (and keep at) ZERO -- and the no-surprises bar is RUNTIME success, not just BIF-surface presence, so this drives BACKEND completeness too. Surface via `cargo xtask bif-gap-sweep` (interp-aware via `INTERP_DISPATCH_BIFS`; the sole surface residual `wxe_util:queue_cmd/16` is out-of-domain wx-GUI); implement-or-classify whatever the crypto/`public_key` exotic-curve+PQC tail, `jiffy` arity-2, `re` PCRE2 residue + `{newline,cr|any}`, and stdlib per-module residuals surface; rerun on OTP bump (update `INTERP_DISPATCH_BIFS` if an intercept changes).

# v0.8 -- Rust<->BEAM interop + test-suite work

> **Interop QoL placeholder.** The Rust-side interop ergonomics and the "runs on
> DREAM but not BEAM" novel surface fold in here later from the owner's large
> out-of-backlog design set. No concrete bullets yet; the live v0.8 content below
> is the test-suite work moved out of v0.7.

## TOP: test-suite parallelism / developer velocity

**Problem.** Integration validation (`cargo test --workspace` + `just
acceptance`) leaves most cores idle -- observed 2026-07-03: a single core at
~20% through the whole acceptance phase on a many-core box. The acceptance
suite is largely SEQUENTIAL and latency-bound (daemon boots, OTP-oracle `erl`
subprocesses, epmd/TLS handshakes, fixed retry/backoff sleeps), and several
diffs (the DETS oracle tests) are pinned `--test-threads=1`. Every integration
validation pays this wall-clock, so it compounds. This is a developer-velocity
lever (not a v0.6/v0.7 product gate), but it taxes every merge.

**Levers, cheapest first:**

1. **Run `cargo test --workspace` and `just acceptance` CONCURRENTLY in the
   validation flow.** They are independent and their resource profiles are
   complementary -- workspace is CPU-bound, acceptance is I/O/latency-bound --
   so overlapping them hides the acceptance idle time behind workspace
   compute. Orchestration change only (two background jobs, gate the merge on
   BOTH), no code. Do this immediately for the next integration.
2. **Parallelize the acceptance suite itself.** Most acceptance tests are
   independent daemon scenarios serialized only by RESOURCE COLLISION (fixed
   epmd ports, node names, TCP ports, tmp dirs, a shared OTP-oracle), NOT by
   inherent dependency. Give each test isolated ports + node-names + epmd
   instance + tmp dir so `cargo test` can fan them across cores. The
   `--test-threads=1` pin on the DETS/OTP-oracle diffs exists because they
   "flake under parallel cargo load" -- that is a resource-isolation bug to
   fix, not an inherent serialization.
3. **Adopt `cargo-nextest`** for workspace + acceptance: per-test process
   isolation, better parallel scheduling, and per-test timeouts (which would
   also have surfaced the DETS 610s hang as a timeout, not a wall-clock
   mystery). Evaluate against the OTP-oracle subprocess tests.
4. **Audit the `#[ignore]`d OTP-oracle-subprocess tests** (`just acceptance`
   runs them serially) for which can parallelize once (2) lands.

Owner: test-infra. Gate for any change: the differential/oracle tests must stay
deterministic under the new parallelism (isolation is the whole point -- a flake
means isolation is incomplete).

## Test-suite work (moved from v0.7)

- **[Observability]** Fixture-shape audit sweep for case-identity folding: OTP 29 erlc folds `case Call of V -> V end` into a tail call + known-fun invocations into direct calls; sweep other fixture-based tests using the case-identity trick to claim non-tail position (`erlang_runtime_bifs.rs` already uses arithmetic pins; the rest of the tree is unaudited).
- **[Test-infra]** Embedded-OTP subprocess diff tests flake under heavy parallel `cargo test` load (~379 MB cold-boot per subprocess exceeds the ~30s harness timeout -> empty DREAM output -> "all keys DREAM-missing"). Fix: serialize the subprocess-heavy diff tests (or raise timeout / speed embedded boot). Acceptance/liveview gate itself is green on a clean env; validate daemon/acceptance changes serialized, not under parallel load.
- **[Test-infra]** Daemon-spawn / OTP-oracle contention flakes (consolidated). ~20+ `#[ignore]`d tests that boot a real `dreamvm-cli daemon` or spawn a live OTP escript/erl oracle flake under parallel `cargo test --workspace` but pass deterministically in isolation -- INCLUDES the `ct_run_*_matches_c_beam_oracle` set (6 in `dreamvm-cli/tests/integration.rs`) and `dream_profiler_trace_diff` empty-stdout flakes (~10% even at `--test-threads=1`; a `dream escript` boot/exit flush race, NOT a profiler-correctness bug). Run via `cargo test -- --ignored` / `just acceptance`. Proper fix: serialize OTP-oracle subprocess invocations (per-binary `--test-threads=1` or a `serial_test` mutex), or adaptive daemon-boot timeout under detected load. Periodically re-verify each gated test is a true contention flake, not a masked deterministic bug (the logger episode proved a gated "flake" masked a real N>1 `is_process_alive` crash).
- **[Test-infra]** loom concurrency harnesses -- DoD on every multi-scheduler substrate chunk (ADR 0014 / `multi-scheduler-runtime.md`): cross-scheduler MPSC inbox, work-stealing deque, `DistInboxRouter` sharding, `PortTable` notify race, `AsyncBifVmState` isolation, migration-FIFO flush. `SocketDeliveryRegistry` harness is the template.
- **[Test-infra]** Property differential oracle xtask (property module vs pinned OTP + DREAM); Rust proptest expansion to `dreamvm-interp` (load+call soundness), `dreamvm-ets` (match-spec purity), `dreamvm-gc` (reachability), `dreamvm-distribution` (ETF round-trip); `proper_statem`/`proper_fsm` stateful unlock (needs `erlang:trace/3` [landed] + `apply_fun` trap+resume).
- **[Test-infra]** `two_sessions_with_different_patterns_each_receive_own_events` flaky under parallel exec (trace-registry global-state contention; passes isolated). Root fix: stop sharing `VmRegistries` across tests; workaround `--test-threads=1` for trace tests.
- **[BEAM-compat]** `dreamvm-cli/tests/support` migration (item 47, started). ~114 of ~120 files hand-roll `mise_otp_root()`/`dream_bin()`/`tempdir()` instead of the shared `tests/support/mod.rs` (which adds `normalize_escript_module_names`). Mechanical, low-risk-per-file; do opportunistically when touching a test file, NOT a bulk sweep.
- **[Multi-sched]** Test suite runs at N=2 (`DEBUG_TEST_PIN=2`), never high-N; a bug that only manifests at 16/32 schedulers wouldn't be caught. Worth a periodic `+S {8,16,32}` sweep of the key suites.
- **[Multi-sched]** Flake-gate accumulation audit: periodically re-verify each `#[ignore]`d daemon-spawn/cluster test is a true contention flake, not a masked deterministic bug. Root fix = acceptance inter-test resource cleanup (under Test-infra).

# v0.9 -- DREAM-only high-value + pre-1.0 polish

- **[Deployment]** WASM / embedded / unikernel deployment targets -- a Rust BEAM VM could target these in the beyond-BEAM era; parked, not declined.
- **[Stdlib]** Collapse the duplicated dist-leg sequence: `serve_on_demand_dist_step` (`daemon_cmd.rs`) inlines the same accept/flush/poll/disconnect legs as `run_until_signal`; extract a shared `serve_dist_step(node, scheduler)` when a clean acceptance gate (liveview + multi-node Phoenix) is available to re-validate the daemon loop. See `b1-net-kernel-start-on-demand-dist.md`.
- **[Substrate]** Boot-driver "retry on Drained" special-case accretion: the synchronous boot driver (`boot_executor`/`drive_until_exit`) answers "quiescent vs waiting on external IO/timers" with an ad-hoc, growing retry-on-`Drained` list (trap futures, sockets, ports, receive-timer); a unified "any process parked on an unresolved external condition -> not done" predicate is cleaner. Cleanliness-only (not a bug). See `design-review-2026-06-15.md` #2.
- **[Crate-org]** `dreamvm-sched` god-object decomposition -> `dreamvm-sched` (run loop) + `dreamvm-env` (code/atoms/modules/ets) + `dreamvm-controllers` (AC/boot). Pre-1.0 structural cleanup.
- **[Crate-org]** `dreamvm-etf` vs `erly-etf` overlap -- walk `dreamvm-etf` exports, decide per-symbol (upstream / DREAM-side / merge into `dreamvm-distribution`). Pre-1.0 cleanup pass when other distribution work touches it.
- **[Design-debt]** Build a dependency DAG before the next big substrate chunk (multi-scheduler gates K3 reduction / GC root-narrowing / signal MPSC / per-VM isolation; term-repr blocks `bs_*`; `apply_fun` external-fun trap unblocks telemetry-intercept removal) if sequencing becomes the bottleneck.
- **[Design-debt]** `apply_fun` trap+resume substrate: fitting BEAM process-yield into Rust async is lossy -- design review at the next substantial substrate touch. `BifReturn` (`Term`/`Trap`/`ApplyFunCall` x `Result` = 4 shapes) fragility -- reassess whether the trap + apply-fun paths should surface differently (the NativeOutcome fold is the live vehicle).

# CONTINGENT -- fix-on-trigger (NARROWED: non-surprises only)

Only the four keep-categories (see Classification): (a) OTP-29-also-lacks =
parity-match `notsup`; (b) external-dep-blocked; (c) genuinely non-OTP-parity;
(d) dormant "could-be-faster" perf levers. Plus acceptable NON-functional
divergences (OTP itself non-portable / VM-internal values, degenerate races,
ops/packaging tooling). Everything that was "OTP succeeds, DREAM notsup/badarg/
stub" moved to v0.7 under the no-surprises rule.

- **[Term]** Narrow-`Term` N4 (bignum/float boxing perf guard, ADR 0013) -- gate on the perf bar. Plus the N5 residual: a `term_to_binary` round-trip demotes a magic ref to a program-less ordinary ref (OTP rehydrates via custom ETF) -- promote if a real consumer serializes a compiled pattern across the wire and re-runs it. Read ADR 0013 + `narrow-term-n3-playbook.md` before any Term-rep change (they serialize).
- **[Term]** `erts_debug:flat_size/1` large-map (>32-key): atom-keyed HAMT geometry is non-reproducible (OTP hashes the raw tagged Eterm = an atom-table index, which differs from DREAM's). Returns a faithful flatmap-shaped lower-bound; documented limitation in `erts_debug.rs`. If a consumer ever needs closer values, OTP's own `HASHMAP_ESTIMATED_HEAP_SIZE` (~3.8*N) is the approximation; value-typed-key maps ARE reproducible but only via a ~500-line `make_internal_hash` port -- disproportionate for a debug BIF.
- **[Dist]** `erts_link_dist_insert` failure window: OTP sends `link_exit_noconnection` if the dist-link insert fails on a mid-spawn disconnect; DREAM's `dist_links.insert` cannot fail. Degenerate race, note-only.
- **[Dist]** Cross-node creation tracking across reconnects: a remote node restarting while a peer holds its pids (dist connection never fully drops) needs per-peer-node creation history. Promote when a real consumer hits it.
- **[Dist]** `TimerWheel::set_node` (`dreamvm-timer/src/lib.rs:245`) has no production caller. B1 on-demand distribution (`net_kernel:start/1,2`) landed but does NOT call `set_node`, so a node that mints timers pre-dist and then brings distribution up would epoch-split its sentinel-keyed timer refs where OTP's internal refs survive `setnode`. Promote if a boot-eval `net_kernel:start` on a timer-active node becomes a real scenario.
- **[GC]** Per-BIF allocation budget: OTP-faithful as-is -- a single mega-allocating BIF (`lists:seq/2`) is not interrupted, mirroring OTP where the BIF's own `HAlloc` is the only in-BIF GC point. An additive-beyond-OTP single-tenant-resilience feature; promote only with a real driver. See `reduction-cost-model.md`.
- **[BIF-erlang]** `phash2` for Resources (DREAM-additive; stable zero hash preserved) -- promote when a consumer observes a collision gap.
- **[Stdlib]** json atom-keyed map encode order follows DREAM's term order, not OTP's non-portable atom-table-index order (pinned `known_divergence`; binary- and integer-keyed maps match byte-for-byte). Promote per consumer.
- **[Stdlib]** `maps:filter/2` iterator arg -- native fast paths for `map/2`/`filter/2`/`fold/3`/`foreach/2`/`filtermap/2` were dropped (auto-load through `maps.beam` works). Promote when the perf bar measures it.
- **[Stdlib]** `OTP_VERSION` file at install root for release tooling (`mix`/`kerl`/`mise`/`asdf`) -- folded into the CB-4b install layout (`compat-binary-install-and-arity.md` section 2.2). Packaging.
- **[Stdlib]** Native coverage COLLECTION (OTP 27+ coverage BIFs): `coverage_support/0 -> true` + load-time instrumentation + per-line/function counters. The BIF-surface parity already byte-matches the pinned OTP 29.0.1 oracle; this needs a substrate feature. No consumer (cover works via the form-patch fallback).
- **[Stdlib-datastruct]** `rand:` handler-map closures + `max` key: the handler map omits the `next`/`uniform`/`uniform_n`/`jump` fun values (cannot mint callable funs from the BIF surface) + adds a `max` key to the 58-bit algs. Data fields match; unrepresentable until the BIF surface can mint fun values. The seeded-reproducibility spine is faithful.
- **[App/OTP]** `global:trans`-serialised concurrent multi-app takeover races: a rolling upgrade across 3 nodes + net partition + heal needs cluster-wide `global:trans` serialisation. A future `global`-host (C10) conformance item, not a NodeSubstrate seam gap. See `release-handling-and-dist-applications.md`.
- **[pg]** Formalized dist-acceptor-wire oracle for the native `PgHost` dist acceptor (Z3 scope boundary, `dreamvm-bif-pg.md:209-213`), deferred behind C5 (TLS dist) + D3 (canary/rollback). Real cross-node pg wire behaviour is already covered without it, and the native `PgHostBifDispatch` is deliberately unwired (wiring would shadow working `pg.beam`). Promote only if the native substrate path is revived; else retire with it.
- **[mnesia/test-env]** `mnesia_frag` env-specific loopback-heal TEST blocker (NOT a parity gap; the `mnesia_frag` deep API itself moved to v0.7): `two_node_mnesia_add_table_copy_set_master_partition_matching_otp` (`mnesia_dist`, `#[ignore]`d) times out at the kill9->restart->rejoin HEAL on this box's partially-capable loopback. Fix-on-trigger: investigate loopback epmd-pinned-rejoin timing or tighten the self-skip. `docs/design/mnesia.md`.
- **[Compat-tree]** CB-4b (FHS/`$ROOT` install layout, de-emphasised -- a test PATH dir suffices; a real installer is packaging) + CB-4d (`erts-<vsn>` shim) + CB-6 (`erl_call` subcommand over `erly-rpc-tokio`, ERLY-owned; ships no io-server per the remsh forward-constraint above). Benign residual: the `+s*/+h*/+r*/+z* <val>` / `+pc`/`+pad`/`+c true` families consume a token in `erlexec` but the shim's positional scan treats them as arity-0 (shell-decision + classifier neutral; VM-flag application is delegated to `dreamvm_config::parse_vm_flags`) -- widen the `+` table only if a consumer needs it.
- **[Compat-tree]** P2 own-sub-design tail: CB-7 `heart` native helper, CB-8 `run_erl`/`to_erl`, CB-11 asdf/mise plugin (`gleam` is external -- DREAM provides the targets, smoke after the launcher seams). NB the v0.7 slices of this cluster are CB-9 DT-6 full-PLT *perf* (erts build ~525x C BEAM on the interpreter, `dialyzer-typer-compat.md`) + CB-10 ct_run's active DT-CT-2..5 differential sequence (`ct-run-compat.md`, gate B-CT-IOFMT section 10).
- **[Compat-tree]** VM flag wiring from `vm.args`: `+Bd`/`+Bi`/`+Bc` (break mode), `+K`, `+M*` -- accepted + logged, explicitly not wired (break mode needs a SIGINT handler install at daemon startup, observable only via a live pty; do not destabilise the v0.5 handler).
- **[Observability]** Crash-report term-print depth (`error_logger_format_depth`): boot-time only. `error_logger:get_format_depth/0` reads a Rust-side singleton seeded once from `sys.config`, not live `application:get_env(kernel, error_logger_format_depth, _)`; `error_logger:limit_term/1` is unconditional identity (never truncates), so a configured-depth report prints LONGER (never wrong, never shorter) than OTP. (`dreamvm-logging/src/bifs.rs`) Promote when a consumer configures the depth and observes an untruncated report. (NB actual stacktrace depth via `system_flag(backtrace_depth, N)` is clean, incl. the N=0 floor.)
- **[Observability]** `return_to` trace stacked-tail-call follow-on: a chain of multiple stacked locally-traced tail calls each emits its own `return_to` for the shared target where OTP's `i_return_to_trace` collapses the walk. Single-traced-frame tail chains match. Revisit only if a stacked-tail oracle demands it.
- **[Observability]** `prim_tty:wcswidth/1` arg-shape (NIF-surface sweep residual): OTP's C NIF takes a binary of 4-byte-LE wchar_t; DREAM takes a codepoint-integer list. Off all boot paths (internal uses go through wcwidth); fixing it would break DREAM's own callers -- coordinate if ever wired.
- **[OOM]** `std::alloc::set_alloc_error_hook` (`oom-hook` infra in place) -- stabilise when Rust `alloc_error_hook` (#51245) ships stable.
- **[Crate-org]** `dreamvm-oracle-format` leaf split -- split the `dreamvm-test` committed-TOML oracle parser/assert core (`load_oracle`/`parse_term_notation`/`assert_matches_oracle`/`CallResult`) into a tiny leaf crate so out-of-tree consumers don't drag the full fixture set. Promote when the first out-of-tree consumer exists. `docs/crates/dreamvm-test.md`.
- **[Crate-org]** `dreamvm-types` (84-line scope doc) -> `tier2-prep` branch, remove from `main`, re-pull when the perf bar triggers JIT Tier 2. Needs an ADR.
- **[Perf/JIT]** JIT y_stack model port -- only if the JIT grows cross-catch unwinding.
- **[Perf]** IR instruction-count lever (Move elim / operand pre-resolution) -- ASSESSED, NO SAFE WORK (ADR 0018): erlc's SSA pipeline pre-coalesces (full-corpus scan found 0 safe moves; locked as regression test `safe_move_elimination_opportunities_are_zero_on_the_real_corpus`); operand pre-resolution already exploited. Reactivates only if a loader/erlc change makes the regression test go non-zero. `docs/crates/dreamvm-ir.md`.
- **[Perf]** Interpreter dispatch encoding axis -- CLOSED, do NOT re-attempt: superinstruction fusion cut fib dispatch-count 9.1% but REGRESSED wall-clock +8..19.5% (codegen fragility); switch->threaded dispatch NO-GO (nightly-only, compiler-crash, ~1.4-1.8x slower). Guard only. `docs/crates/dreamvm-interp.md` + `docs/design/threaded-dispatch-feasibility.md`.
- **[Perf]** X-register file scale -- DE-TRIGGERED on memory (per-proc RSS ~4.0 kB, ~1.7x C BEAM, below the 32 kB floor; `docs/perf/status.md`). Heavier levers stay AVAILABLE (scheduler-shared X-reg array save/restored at park/resume, OTP's `x_reg_array`; narrow-`Term` NaN-boxing) but the trigger is now the spawn-TIME axis (ring), not memory.
- **[Perf/ETS]** CATree ETS backend (trigger: concurrent ETS contention under multi-scheduler); `decentralized_counters` for ETS (trigger: counter contention).
- **[Perf/atom]** Lock-free atom-table read path (hazard-pointer). Trigger: atom-intern throughput in profiles.
- **[Perf/TLS]** TLS session resumption -- correctness-acceptable; trigger: high-connection-rate deployment.
- **[Perf/sched]** Acceptor-pool single-mutex scale-out (Phase 6.2 fixed the deadlock). Trigger: load characterisation. Per-pool GC variation -- trigger: pool-policy diversity in scheduler design.
- **[Perf/unsafe]** `unsafe-gc` arena, `unsafe-threaded-dispatch`, `unsafe-mailbox-linked-list` -- ADR 0009: feature-gated, default off, criterion evidence >=20% on a realistic workload.
- **[Perf/load]** Streaming/mmap `.beam` load path (trigger: load time in benchmarks); `SelectVal Box<[...]>` vs Vec (trigger: criterion data).
- **[Test-infra]** Opt-in `cargo xtask verify-fixtures-deep` (byte-for-byte recompile-and-compare of every committed `.beam`, ~288 erlc, too slow for `just gate`). Revisit only if a real same-config byte drift is observed.
- **[Single-binary]** Gleam embedding declined (no system-installed runtime stdlib; a compiled Gleam program vendors `gleam_stdlib` as plain `.beam` that DREAM already runs). Revisit only if a concrete "run a Gleam build with zero on-disk deps" need appears. Tiny-exec-wrapper fallback for symlink-less filesystems (the `dream link` alternative) -- documented, not implemented; trigger: such a filesystem.
- **[Perf/dialyzer]** DT-6 full-PLT perf: erts PLT build ~525x C BEAM on the interpreter -- rides the dispatch lever, not a dialyzer-specific fix.
- **[Design-debt]** Per-surface key parity (process_info/statistics/port_info/system_info) re-verifies on every OTP bump (`bif-gap-sweep` catches new MFAs but not new keys). Checklist `docs/process/otp-bump-procedure.md`. Trigger: OTP bump.
- **[Multi-tenant]** Multi-tenant primitives (per-tenant atom partitioning, ETS quotas, reduction budgets, sandbox, audit log) -- CONTINGENT (trigger: a multi-tenant deployment target; re-pulled from external sources then). Design is single-tenant-FIRST.
- **[Network]** `gen_sctp:*` -- CONTINGENT, parity-match (RESOLVED 2026-07-04): the mise-pinned OTP 29 itself returns `{error,eprotonosupport}` for `gen_sctp:open()` (no SCTP in the build/kernel), so DREAM matching `notsup` IS parity, not a surprise. Only residual: ensure DREAM returns the SAME error shape (`{error,eprotonosupport}`). Move to v0.7 only if the reference OTP ever ships SCTP.
- **[Atom]** Atom GC -- CONTINGENT (trigger: long-running adversarial input; default `+t 1048576` is real + breachable).
- **[Resilience]** Adversarial bytecode hardening (single-tenant resilience) -- CONTINGENT (trigger: production loading bytecode from non-trusted sources). Multi-tenant isolation is out; basic resilience against a misbehaving `.beam` is not (`resilience.md`).

# NORTHSTAR -- erly-NodeSubstrate convergence (1.x / 2.0)

- **[North-star]** Pure-Rust single-binary DREAM = erly's OTP-service hosts (on the `NodeSubstrate` seam) + DREAM's VM substrate. ADR 0011, `docs/stewardship/erly-boundary.md`, `docs/crates/dreamvm-node-substrate.md`.

# OUT -- permanent non-goals

- **[Stdlib]** Map iteration order in `~p`/`maps:to_list`/`maps:keys` -- no portable oracle (small flatmaps sort by `erts_cmp_flatmap_keys` = atom-table index; large maps walk HAMT hash order for every key type). DREAM's stable term-sorted order is acceptable; test oracles must normalise atom-keyed small maps + all >32 maps. Do-not-chase; detail belongs in the crate/design doc.
- **[Stdlib]** ETS `set`/`bag` iteration order -- same class; OTP documents `set` order as undefined and matching `erl_db_hash.c`'s bucket layout is a costume. Surfaces via `digraph` vertex/edge order (topsort validated as a partial order, not an exact list); `sofs` + every `digraph` algorithm result is byte-identical (`dream_digraph_sofs_diff` normalises). Do-not-chase.
- **[Dist]** DREAM-as-remsh-CLIENT (`dream erl -remsh n@host`) -- principled OUT; needs the full local `user_drv`/`prim_tty`/`group` TTY stack a headless VM lacks.
- **[Telemetry]** DREAM-specific OpenTelemetry stack -- handlers fire per BEAM contract; new DREAM-shaped surfaces are out.
- **[NIF]** C NIF ABI compatibility -- curated Rust reimplementation is the strategy (ADR 0025).
- **[Scope]** Reimplementing every OTP module from scratch -- DREAM consumes OTP `.beam` where possible; native fast paths only where measured.
- **[GUI]** wxErlang GUI bindings -- headless only.
- **[VM-ext]** `mFn:M:F/A` proprietary VM extension hooks.
- **[Crate-org]** `dreamvm-compat-bins` umbrella crate DECLINED -- single multi-call `dream` binary + basename symlinks (busybox pattern) chosen instead. `docs/design/compat-binary-tree.md`.

# Reference -- recurring research leads + standing methodology

- **[Research-lead]** Standing research threads (dispatch when `plan.md` Now/Up-next + backlog thin): (1) stdlib coverage sweep vs OTP 29.0.1 `erts/preloaded`+`lib/stdlib`+`lib/kernel` (cumulative); (2) tooling-persona first-day flow `mix new`/`deps.get`/`iex`/`test`/`release`; (3) observability smoke `observer_cli`/`:dbg`/`:recon`/`:fprof`; (4) Phoenix-feature loop channels/sessions/ecto/presence-churn (`docs/process/phoenix-feature-investigation.md`); (5) OTP-version-bump dry run; (6 = perf-workload measurement sweep, now the `docs/perf/` program); (7) cluster-ops smoke -- rolling upgrade / partition-heal / drain / add-remove (`docs/process/cluster-ops-smoke-plan.md`, gated on Chain A); (8) rebar3/hex loop -- `shell`/`eunit`/`ct`/`release` not yet exercised (`docs/process/rebar3-empirical-investigation.md`, `REBAR_OFFLINE=1`); (9) dialyzer/typer (`docs/design/dialyzer-typer-compat.md`); (10) Common Test via `ct_run` (`docs/design/ct-run-compat.md`); (11) stress/soak S1 1h/S2 8h/S3 24h (`docs/process/stress-soak-plan.md`) + fast VM-core companion `scripts/soak.sh` (`SCALE=quick|full`) + `scripts/soak-dist.sh` (2-daemon cluster churn, `ROUNDS=N`) + `scripts/soak-gc-dialyzer.sh` (GAP-9/11/14 rootset ladder); (12) migration-doc smoke (pre-1.0).
- **[Methodology]** Standing design lessons (bias future decisions): smoke-test-discipline pulls UX concerns earlier than the empirical loop; multi-scheduler-readiness audit on each substrate change; minimal-daemon rigs catch substrate bugs in minutes; intercept fewer things (each ssl/gen_tcp/logger/io intercept is a future divergence + can mask a missing fixture -- try removal against a VM with the OTP modules preloaded; each intercept declares its trigger-to-remove); "no internal consumer yet" is not a valid deferral for BEAM-compat behaviour (audience is real `.erl`/`.ex`/Gleam `.beam`); sync `Handle::block_on` in a BIF body freezes every process (std::net for sync, trap_io for async); wholesale rewrites must grep-forward existing fixes + the fix should pin a unit test; a bad BIF in a supervised process cascades as "WS silent 60s" (match-spec gap -> badarg -> rate-limited restart loop, looks like a flake); test-fixture identity must be cluster-unique (`node()`/`system_time`, not per-VM `unique_integer`); LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses the channel auto-forward (assert on rendered diff, not the broadcast shape); any "X diverges from OTP" observation must cite the OTP source line before opening a fix chunk (several prior ones were misdiagnosed).
- **[Standing]** Erly drift watch: `../erly` changes under us; accommodate minimally DREAM-side, route genuine erly concerns to the erly workspace.

---

# Standing disciplines -- PULLED FROM THE QUEUE (place in stewardship / crate docs)

These are coding invariants, not versioned work. Each has left the milestone
queue; the one-liner + original text is preserved here only so the destination
can be chosen. Once placed, delete from this file.

- **(standing discipline -> place in `docs/stewardship/` [determinism/simulation-readiness invariant] or `docs/crates/dreamvm-sched.md`)** Protect the accidental-determinism property: shipped substrate is near simulation-ready (clock-free timer wheel, one time epoch, per-scheduler ownership, explicit cross-scheduler channels). Standing invariant for new substrate code: take `now` as a param or route through `dreamvm_timer`'s clock; effects via named channels; no ambient randomness in scheduler-owned state.
- **(standing discipline -> place in `docs/stewardship/beam-compatibility.md` / `test-discipline.md` or the BIF crate docs)** "Stub returns wrong value silently" discipline: when adding/auditing a BIF the choice is (a) real semantics, (b) honest error (`badarg`/`not_implemented`), or (c) documented stub + sweep entry -- never silently lie.
- **(standing discipline -> place in `docs/stewardship/trust-model.md` [single-tenant] + `docs/crates/dreamvm-config.md`/`dreamvm-term.md` [argv precedence / two-Pid-types])** Sweep `// single-tenant is fine` comments + reclassify under per-VM isolation (may not hold under multi-VM tests). Document the daemon argv precedence table (vm.args + CLI flags + `--` passthrough + `--sys-config` + `dream.toml` + env) before the next knob set. Document the two-`Pid`-types convention (`dreamvm_term::Pid` packed vs `erly_symbols::Pid` raw) at the `wants_process` macro + add a compile-time param-type check. Audit any new interp intercept for a corresponding BIF-layer stub (`#[interp_override_ok]`).
