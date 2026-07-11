# Roadmap

The milestone-by-milestone arc. v0.1-v0.6 shipped (v0.6.0 tagged
2026-06-30); v0.7 (performance + native-code) is the current
target; 1.0 follows v0.6 after the API soak.

## The headline

DREAM's purpose is to be a **drop-in replacement for the C BEAM
VM**. The shipped milestones (v0.1-v0.6) built the foundation, the
BEAM-node half, and -- at v0.6 -- the production-grade OTP-fidelity
milestone: full OTP parity with no known incompatibilities,
multi-node Phoenix LiveView with cross-node presence, and an empty
BEAM-shaped parity backlog. Perf was a REPORT for v0.6, not a gate.

**v0.7 is the current target: full OTP parity.** The bar is NO
SURPRISES -- anything a standard OTP 29 build does, DREAM does too (no
`notsup`/`badarg`/stub where the reference succeeds): BEHAVIORAL parity
across the BIF / observability / distribution / NIF surface (complete NIF
coverage + the exotic-crypto / socket / ssh / native-record gaps closed +
real-world NIF-package tests) AND PERFORMANCE parity (parity-or-better --
as fast as C BEAM, or as fast as safe Rust gets, unsafe wins behind feature
gates, ADR 0023, dropping the v0.6 1.5x ceiling). The perf program lives in
`docs/perf/`; the full parity gap list is version-organized in
`docs/process/backlog.md`. 1.0 follows v0.6 after the API soak per ADR 0007.

Out of scope, permanently: multi-tenant primitives, WASM,
embedded microcontroller, DREAM-specific OpenTelemetry stack,
anything that is not BEAM-shaped parity.

## Per-crate at-a-glance

Status legend: `ready` = scope doc at `Status: ready` for this
milestone, release-readiness walk clean per ADR 0005. `new` =
first ships this milestone. `grow` = scope expands. `stable` = no
change. `removed` = crate retired. `(post)` = post-v0.6 north
star, not on the critical path.

| Crate                  | Layer | v0.1   | v0.2   | v0.3   | v0.4   | v0.5   | v0.6   |
| ---------------------- | ----- | ------ | ------ | ------ | ------ | ------ | ------ |
| dreamvm-term           | 4     | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm-loader         | 4     | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm-atom-table     | 5     | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm-error          | 5     | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm-ir             | 6     | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm-bif-erlang     | 6     | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm-interp         | 7     | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm                | 7     | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm-cli            | 8     | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm-test-harness   | n/a   | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm-test-fixtures  | n/a   | ready  | ready  | ready  | ready  | ready  | grow   |
| dreamvm-bif-macro      | n/a   | --     | ready  | ready  | ready  | ready  | ready  |
| dreamvm-bif-traits     | 5     | --     | ready  | ready  | ready  | ready  | grow   |
| dreamvm-mailbox        | 5     | --     | ready  | ready  | ready  | ready  | grow   |
| dreamvm-process        | 6     | --     | ready  | ready  | ready  | ready  | grow   |
| dreamvm-sched          | 7     | --     | ready  | ready  | ready  | ready  | grow   |
| dreamvm-gc             | 6     | --     | ready  | ready  | ready  | ready  | grow   |
| dreamvm-resources      | 5     | --     | ready  | ready  | ready  | ready  | grow   |
| dreamvm-bif-lists      | 6     | --     | --     | ready  | ready  | ready  | grow   |
| dreamvm-bif-maps       | 6     | --     | --     | ready  | ready  | ready  | grow   |
| dreamvm-ets            | 9     | --     | --     | ready  | ready  | ready  | grow   |
| dreamvm-persistent-term| 9     | --     | --     | ready  | ready  | ready  | grow   |
| dreamvm-code-server    | 9     | --     | --     | ready  | ready  | ready  | grow   |
| dreamvm-distribution   | 10    | --     | --     | ready  | ready  | ready  | grow   |
| dreamvm-node           | 10    | --     | --     | ready  | ready  | ready  | grow   |
| dreamvm-port           | 10    | --     | --     | ready  | ready  | ready  | grow   |
| dreamvm-bif-crypto     | 10    | --     | --     | ready  | ready  | ready  | grow   |
| dreamvm-bif-jiffy      | 10    | --     | --     | ready  | ready  | ready  | grow   |
| dreamvm-bif-inet       | 6     | --     | --     | --     | ready  | ready  | grow   |
| dreamvm-bif-ssl        | 10    | --     | --     | --     | ready  | ready  | grow   |
| dreamvm-bif-asn1       | 10    | --     | --     | --     | ready  | ready  | stable |
| dreamvm-bif-pg         | 8     | --     | --     | --     | ready  | ready  | grow   |
| dreamvm-jit-cranelift  | 11    | --     | --     | --     | ready  | ready  | grow*  |
| dreamvm-rust-process   | 7     | --     | --     | --     | ready  | ready  | grow   |
| dreamvm-types          | 6     | --     | --     | --     | ready  | ready  | grow*  |
| dreamvm-application    | 7     | --     | --     | --     | --     | **removed (ADR 0012)** | -- |
| dreamvm-config         | 7     | --     | --     | --     | --     | ready  | grow   |
| dreamvm-logging        | 7     | --     | --     | --     | --     | ready  | grow   |
| dreamvm-host-runtime   | 8     | --     | --     | --     | --     | ready  | grow   |
| dreamvm-bif-file       | 6-7   | --     | --     | --     | --     | ready  | grow   |
| dreamvm-node-substrate | 7+    | --     | --     | --     | --     | (post) | new    |
| dreamvm-acceptance     | n/a   | --     | --     | --     | --     | ready  | grow   |
| dreamvm-bench          | n/a   | --     | --     | --     | --     | ready  | grow   |
| dreamvm-code-server-cluster | 10 | --   | --     | --     | --     | ready  | grow   |
| dreamvm-timer          | 7     | --     | --     | --     | --     | ready  | grow   |

`grow*` for jit-cranelift + types: contingent on the v0.6 perf
bar. Tier 2 JIT + the dreamvm-types lattice consumer land only if
Tier 1 + LatencyPolicy + multi-scheduler does not meet the gate.

The `xtask layer_map` is the authoritative source for layer
numbers; the column above is informational.

## v0.1 -- bootstrap (factorial runs)

Shipped. Loader + IR + interpreter + ~10 BIFs. `dreamvm-cli run
factorial.beam fact 20` prints `2432902008176640000` matching
C BEAM. The 11-crate v0.1 set (8 lib + 2 test infra + 1 binary)
is the foundation that everything else built on.

## v0.2 -- process model + #[bif] macro

Shipped. Spawn / send / receive / link / monitor. Generational
copying GC. The `#[bif]` proc-macro lands; `dreamvm-bif-erlang`
rewritten on top of it. `dreamvm-process`, `dreamvm-sched`,
`dreamvm-gc`, `dreamvm-resources`, `dreamvm-mailbox`,
`dreamvm-bif-macro` ship at v0.2.

## v0.3 -- stdlib, distribution begins, OTP behaviours

Shipped. OTP behaviours (gen_server, supervisor, gen_statem,
application) work via the standard OTP modules running in the
interpreter. Distribution initiator-client. First curated NIFs
(`crypto`, `jiffy`). ETS + module loading + persistent_term.

## v0.4 -- JIT, ETS robust, :ssl, pg, hot reload polish

Shipped. Cranelift JIT (Tier 1, non-specialized). TLS dist.
Phoenix can serve HTTPS at the substrate level. pg cross-node
groups. ETS production-robust. Hot reload cluster-wide.

`dreamvm-jit-cranelift`, `dreamvm-rust-process`, `dreamvm-types`,
`dreamvm-bif-ssl`, `dreamvm-bif-asn1`, `dreamvm-bif-pg`,
`dreamvm-bif-inet` ship at v0.4.

## v0.5 -- Phoenix LiveView clustered (the acceptance gate)

Shipped. A 3-node DREAM cluster runs Phoenix LiveView with
PubSub + Presence across nodes, TLS, hot code reload, the major
BEAM strengths intact (supervisors, processes, preemption,
distribution).

The work landed via a prereqs-first boot-substrate program
(Phases 0-7): dispatch foundation, file I/O (erly-first), OTP
`.boot` executor, OTP / Elixir / Phoenix empirical boot loop,
G1a cluster acceptance, G1b LiveView assertions, close-out.

`dreamvm-config`, `dreamvm-logging`, `dreamvm-host-runtime`,
`dreamvm-bif-file`, `dreamvm-acceptance`, `dreamvm-bench`,
`dreamvm-code-server-cluster`, `dreamvm-timer` ship at v0.5.
`dreamvm-application` was removed by ADR 0012 (the OTP-faithful
application controller is the canonical and only path on `main`).

**Honest scope assessment.** v0.5 cleared the Phoenix-LiveView-
clustered acceptance gate, but real production-grade work was
deferred to make the tag. The known-but-deferred items become the
v0.6 backlog. Performance bars (cold-start, throughput vs
C BEAM) re-baselined to v0.6.

## v0.6 -- "give it a try; it should feel basically the same" (shipped 2026-06-30, internal milestone gate)

**Shipped as an internal milestone gate (2026-06-30) -- not a public
release.** The five gates below are met: the BEAM-shaped parity backlog is
empty, the symlinked compat-binary tree is drop-in, the multi-node Phoenix
LiveView cross-node-presence acceptance is green (`just acceptance` 23/23),
and there are no open fidelity regressions. **Honest scope assessment:** v0.6
deliberately defers PERFORMANCE to v0.7. The Application-latency aggregate perf rig was
run (2026-06-30) and FAILS at +S1 as ADR 0019 predicted -- the real-app
latency classes sit at a coherent 2.9-3.9x isolated interpreter-dispatch
floor; the dispatch-ratio close (the type-specializing JIT) and the
parallel-scaling close (R6 scheduler / process migration) are v0.7. Per ADR
0020 perf is a REPORT, not a gate, so this does not hold the milestone. The
standing differential-testing tail is likewise v0.7.

**v0.7 progress (2026-07-02):** the parallel-scaling close LANDED for compute-
bound work -- steal-on-idle migration is now default ON (flat +S curve -> 2.3x at
+S4); the serving half (socket-resource migration) landed too (R6 #32). The
dispatch-ratio close advanced substantially: the JIT S3 program shipped (S3a
inlining + scratch-reuse, 1.6-3.7x over interp at realistic head sizes, behind
`unsafe-jit`, in CI), **Tier-2 arithmetic is COMPLETE** (fixnum add/sub/mul + the
comparison guards specialize to native ops, killing the `shim_bif2` wall S3 flagged),
and the JIT dispatch **net-win** advanced -- the skip-bitmap cut the message-passing
regression from ~5-7% to ~2%, near-neutral. Message-passing itself is 2.75x faster
this cycle (trace-gate + pid-keying + arc-A/B term model). **UPDATE 2026-07-03:
the recursion deopt cliff is CLOSED and `unsafe-jit` is DEFAULT-ON (ADR 0024).**
The JIT now compiles self AND mutual recursion natively (Shape-1 unwind-to-interp
increments 1+2) plus Tier-2 fixnum arithmetic/comparison/Y-operand fast paths, so
recursive code -- most real Erlang -- gets the compute win: `fib` is 70x -> 19.3x
vs OTP. PGO adds another ~11-22%. The shipped binary runs the JIT; the pure
interpreter is the opt-out. Remaining JIT work is residual (young-alloc backedge,
further Tier-2 ops) not a cliff. See `docs/perf/status.md` +
`experiments/jit-recursion-deopt.md` + `experiments/jit-net-win.md`. The other
open v0.7 scheduler item is R6 SERVING scaling, now gated behind ADR 0022
FIFO-safe migration (migrating a connection handler corrupts its socket I/O +
reply delivery -- the +S>1 serving stall + ETS UAF found + fixed 2026-07-03;
serving runs steal-off for correctness until the seam is repaired,
`experiments/serving-multisched-stall.md`).

The usable, OTP-faithful milestone (ADR 0020): *you can use it, we
think it should work, maybe not in production yet, but give it a try
and it should feel basically the same in every way.* "Production-grade"
here means OTP-fidelity + real-application latency parity, NOT
microbenchmark throughput parity -- the literal benchmark-closing is
v0.7 (the JIT). Five gates:

1. **No known incompatibilities.** Every observable divergence
   from C BEAM on a `.beam` input is surfaced and closed. Format
   gaps, semantic gaps, error-shape gaps, error-message phrasing
   that real BEAM tooling consumes. The latent "happens to work
   on ASCII," "Phoenix doesn't hit this path," "single-tenant is
   fine" items become real backlog entries and grind to zero.
2. **Runs basically anything except NIFs, via the same interfaces.**
   The symlinked compat-binary tree (`erl`, `erlc`, `iex`, `elixir`,
   `mix`, ...) is drop-in. NIFs are v0.7.
3. **Multi-node Phoenix LiveView with cross-node presence** is the
   clean headline acceptance.
4. **No fidelity regressions.** Scheduling / ordering /
   latency-CORRECTNESS gaps (the newly-spawned-process starvation
   tail, mailbox ordering, monitor/signal timing, GC-pause latency
   spikes) are v0.6 fidelity -- "DREAM does a thing OTP never does"
   violates "feels the same" regardless of throughput. Throughput
   *ratios* are v0.7 (the perf/JIT release). See ADR 0020 decision 3.
5. **Empty BEAM-shaped backlog.** When v0.6 ships, every
   BEAM-shaped item in `docs/process/backlog.md` is closed.
   Remaining entries are DREAM-extension (typed mailboxes, native
   Rust processes), v0.7+ (JIT/NIFs/perf), or out-of-scope
   (multi-tenant, WASM, embedded -- documented as such, not deferred).

**v0.6 perf posture (ADR 0020, refining 0019).** The v0.6 perf bar is
**perceptible latency on real interactions** -- the p99 of real
request/message round-trips stays in the same order of magnitude as
C BEAM and below human-perception thresholds, measured on the Application-latency
realistic-application rig (run 2026-06-30: the mixed-basket aggregate FAILS
at +S1 as predicted; the real-app latency classes isolate to a coherent
2.9-3.9x dispatch floor -- pingpong 2.94x, http 3.47x, presence 3.70x,
fanout 3.89x -- closed by the v0.7 JIT + R6 levers; see
`docs/perf/status.md`). The
dispatch-isolating synthetic proxies (fib ~45x, sieve ~10x, ring ~54x,
max-rate saturation ~26-56x) are tracked DIAGNOSTICS, NOT gates: the
oracle is BeamAsm (a JIT), so the dispatch-bound bar is interpreter-vs-JIT
and unreachable by any v0.6-scoped interpreter lever. The in-scope
**state-residency dispatch experiment** (gate-5; hot interp state in
loop-locals, register-resident; ADR 0020 decision 4) is RESOLVED -- it
LANDED 2026-06-22 with a quiesced-A/B ~5% win on tight dispatch loops and
no regression elsewhere; x-registers stay pointer-resident as the next
(v0.7) state-residency lever. The real dispatch closer -- the
type-specializing JIT -- is v0.7. Perf is a REPORT for v0.6, not a gate;
the standing differential-parity sweep IS the v0.6 critical path.

### Substrate-buildout progress (against the perf bar)

The substrate-buildout session landed the four programs the perf
numbers pointed at. Status against the v0.6 perf gate:

- **Narrow-`Term` (ADR 0013): N0-N5 LANDED.** The full arc shipped --
  shrink-the-enum, constructor pre-pass, dense node-index table,
  golden-vector oracle + `ReprView` projection + match-site migration,
  **the N3-step-4 tagged-word flip (`Term` 56 -> 8 bytes,
  `size_of::<Term>()==8` compile-asserted)**, and N5 magic refs. This
  closed the per-proc memory floor (~4.0 kB/proc) and banked the
  immediate-small-int win, and it UNBLOCKED the JIT (ADR 0017's
  precondition). The residual narrow-`Term` work (immediate atom/pid/port,
  the boxed *interiors*) is a v0.7 secondary lever, NOT the keystone --
  the post-N3 re-measurement (2026-06-30) shows the dominant remaining
  dispatch lever is the JIT. See `docs/perf/`.
- **Multi-scheduler runtime (ADR 0014): R1-R6 COMPLETE.** The N-thread
  runtime over `Arc<Environment>` with work-stealing + per-scheduler
  MPSC inbox + `fcalls` carry-forward is in.
- **NodeSubstrate-over-ProcessTable (ADR 0015): C1-C8 LANDED.** The
  Chain-A host seam; the file surface is OTP-faithful and closed; code
  + io hosts wired. C9-C12 (cluster hosts) remain.
- **BEAM observability surface (ADR 0016): O1-O4c LANDED.** Trace
  match-spec evaluation, trace timestamps + scheduler/proc events,
  `system_monitor` busy/long_message_queue, and the cross-process
  `process_info` introspection-signal substrate. O4d-O8 remain.

N3 step 4 landed and the bar was RE-MEASURED under the multi-scheduler
daemon (the 2026-06-30 application-latency run, `docs/perf/`); the JIT
Tier 2 trigger (ADR 0017) is now effectively armed for the real-app
classes -- it is the v0.7 dispatch keystone.

### v0.6 work clusters

Detailed entries live in `docs/process/backlog.md`. The clusters:

- **Substrate / scheduler readiness.** Multi-scheduler / threaded
  pool execution, mid-run preemption, `fcalls` carry-forward, idle
  scheduler work-stealing -- the N-thread runtime (ADR 0014 R1-R6) is
  LANDED; the residuals are cross-table process migration mid-flight
  and the remaining per-seam loom harnesses.
- **GC + reduction model (K3 cluster).** The heap-pressure minor-GC
  trigger and the reduction-count differential oracle LANDED;
  remaining: GC reduction-cost charging, the inline allocate-path
  trigger, live-tagged x_reg root subset, per-pool GC variation, and
  the `erlang:garbage_collect/0` deferred-GC bug (gated on preemption
  wiring).
- **Term representation.** Bit-level binary / sub-binary representation
  LANDED (chunks 1-5); the narrow-`Term` tagged-word flip (ADR 0013 N3
  step 4) LANDED + Map HAMT for >32 entries LANDED. The v0.7 residual is
  immediate atom/pid/port packing + the boxed-interior arena work (see
  `docs/perf/`), a secondary lever behind the JIT and R6.
- **Distribution.** `rpc:call/4` end-to-end; fragmentation
  (`DOP_*_FRAG`); group leader and I/O routing; remote spawn
  (`DOP_SPAWN_REQUEST/REPLY`); alias send; OTP-28 unified signal;
  registered-name cross-node monitors; auto-reconnect after
  `net_tick_timeout`; simultaneous-connect arbitration; node-down
  EXIT/DOWN fan-out.
- **Process model + signals.** `Signal::Down` producer through
  the signal queue; signal priority ordering; signal drain at
  non-LoopRec boundaries; `unlink/1` async semantics with
  UnlinkAck; full `process_info(Pid, X)` coverage;
  `erlang:suspend_process/1` and the `Suspended` state.
- **BIF surface gap-fill.** Erlang module: `garbage_collect`,
  `function_exported`, `load_nif` honest error, `error/3` EEP-54,
  `get_stacktrace`, `statistics/1`, `set_cookie` + `get_cookie`,
  `node/0`, `nodes/{0,1}`, `term_to_binary` registered node name +
  real `[compressed]`, `binary_to_term [safe]` enforcement,
  `phash2` for Funs / Resources / Refs.
- **Stdlib BIFs.** `lists:sort/2`, `merge/3`, `umerge/3`,
  `filtermap/2`, `zipwith/{3,4}`; `maps:iterator/{1,2}`,
  `maps:next/1`, `maps:merge_with/3`, `intersect_with/3`,
  `filter/2` iterator argument; `re:` PCRE2 (lookahead /
  lookbehind / backrefs); `rand:` state-passing API + OTP-compat
  sequence; `binary:replace`, real Aho-Corasick for
  `compile_pattern`; `io:format` group-leader routing + `~p` +
  `~g`; real `io_server` protocol replacing the
  `io:format / put_chars / setopts` intercepts.
- **Network / TLS.** `ssl:connect/{3,4}` client side; mutual TLS;
  `ssl:setopts/2` and `inet:setopts/2` real options applied;
  `gen_udp:*`; `prim_inet:open/{3,4}` real; `controlling_process/2`
  BEAM-faithful semantics with mailbox flush.
- **Crypto.** `crypto:public_encrypt`, `private_decrypt`, `sign`,
  `verify` (RSA, ECDSA); `mod_pow/3`; blake2b/2s/md4; cmac /
  poly1305; AES-GCM; PBKDF2; `supports/*` matches backing.
- **File I/O.** Write side of `prim_file`; `file_server_2`
  registered process; streaming `file:open/read/write/close`;
  async file I/O off scheduler thread; real
  `file:native_name_encoding/0`.
- **Code loading.** `on_load` hook actual execution;
  `finish_after_on_load/2`; `code:purge/1`, `code:soft_purge/1`,
  `code:is_loaded/1`, `code:load_binary/3`, `code:atomic_load/1`;
  two-version registry (curr/old); `.boot` `$ROOT` /
  `$<Var>` resolution; full `.boot` instruction set; `.ez`
  archive loading.
- **ETS.** Match-spec `is_function/2` arity-2; `is_map` /
  `is_map_key` / `map_size` guards; `element/2` in guards;
  `orelse` / `andalso`; arithmetic guards; `eval_expr` /
  `eval_guard` correct error model (fail-clause vs nil-substitute);
  `read_concurrency` / `write_concurrency` real sharding;
  `ets:select_count`, `rename`, `setopts`, `safe_fixtable`, `take`,
  `match_spec_run`, `match_spec_compile`, `repair_continuation`.
- **Application / OTP.** OTP `application_controller` proper boot
  (un-ignore phase3/4/5 probes); `release_handler` / `relup` /
  `appup` / rolling upgrade; distributed applications (failover /
  takeover); `shutdown_func` / `shutdown_timeout` kernel hooks;
  live config reload (`config_change/3`); `sys.config` includes
  chaining; `sys` module surface (`sys:get_state`, `replace_state`,
  `get_status`, `format_status`).
- **Port.** Stdin `block_on` removal (scheduler-freezing decline
  rule violation); port owner-exit auto-close; `{Port, eof}` exit
  signal; `port_info/1` `connected` key; `{packet, N}` framing;
  `{connect, Pid}` ownership transfer; `open_port({spawn, Cmd})`
  shell-splitting.
- **Compat-binary tree.** `erl`, `erlc`, `iex`, `elixir`, `mix`,
  `gleam`, `epmd`, `heart`, `run_erl`, `to_erl`, `erl_call`. VM
  startup flags (`+P`, `+Q`, `+S`, `+K`, `+M*`). Boot config
  files (`vm.args`, `.erlang`, `.erlang.cookie`, `-config`).
  FHS layout decision. asdf / mise / kerl plugin.
- **Observability / introspection (ADR 0016, O1-O8 roadmap).** O1-O4c
  LANDED: trace match-spec evaluation, trace timestamps +
  scheduler/proc events, `system_monitor` busy/long_message_queue, the
  cross-process `process_info` introspection-signal substrate.
  Remaining: O4d (`soft_purge`/`check_process_code` frame scan), O5
  (IP-tracer port + `:dbg`), O6 (`seq_trace` cross-node), O7 (trace
  differential oracle), O8 (`dreamvm-trace` extraction). Adjacent
  surfaces still owed: `erl_crash.dump`, SASL error reports,
  `logger_olp` overload protection, logger metadata propagation,
  `:fprof`/`:eprof`/`:msacc` (ERLY-OWNED). `:lcnt` is OUT.
- **Test discipline / oracles.** HO BIF differential oracles
  (lists + maps `fold` / `map` / `filter` / `foreach` and 16
  others are documentation-only today); atom-table oracle;
  exception oracle; jiffy oracle; mailbox-ordering oracle;
  signal-propagation oracle; scheduling-fairness oracle;
  `.provenance.toml` source-file hashes.
- **JIT (perf-bar CONTINGENT -- DECIDED: DEFER, ADR 0017; trigger
  refined ADR 0018).** Tier 2 type-specialized dispatch is DEFERRED out
  of the v0.6 critical path (ADR 0017): the measured root cause of the
  perf FAILs is the boxed `Term`, below the JIT, and BeamAsm-class JITs
  buy only ~2x, far less than DREAM's 17x-1500x gap. The interpreter
  substrate (ADR 0013 N3 + dispatch + ADR 0014 multi-scheduler) lands
  first; the bar is RE-MEASURED; Tier 2 triggers only if a workload still
  misses 1.5x *and* the residual is dispatch-attributable. **ADR 0018**
  re-adjudicated after the re-measurement + A4/A5 dispatch audits: fib's
  now-pure-dispatch residual met the *letter* of the trigger and still
  did NOT arm Tier 2, because (1) the interpreter-side dispatch levers --
  instruction encoding/superinstructions, IR instruction-count reduction,
  switch->threaded dispatch (DREAM dispatches by a `match` over a
  592-variant enum; OTP's interpreter, the layer BeamAsm amplifies, is
  computed-goto threaded code) -- are un-pulled and sit ahead of the JIT,
  and (2) ~2x-4x cannot close fib's ~61x regardless. The refined trigger
  requires those interpreter levers exhausted AND the gap within
  template-JIT reach. JIT reduction accounting and `BifReturn::Trap` shim
  correctness are v0.6-IN regardless (correctness, not perf).

### v0.6 acceptance shape

`just acceptance` extends from "Phoenix boots" (v0.5) to "Phoenix
runs production-grade under load." The extended harness drives
the v0.5 acceptance app under: concurrent sessions, cross-node
Presence churn, rolling reload mid-traffic, partition-and-heal,
the BEAM-developer first-day flow (`mix new` / `mix deps.get` /
`iex -S mix` / `mix test` / `mix release`) via the compat-binary
tree. Perf workloads run alongside and are compared against C
BEAM on the pinned OTP.

### v0.6 anti-coast: the backlog refills itself

The backlog has a *Research threads* section with named research
prompts that fire when the regular backlog thins. The loop
dispatches a thread before declaring done. The threads
(empirical-loop driven, persona-driven, parity sweeps,
OTP-version-bump dry runs, perf bar measurement, observability
audits) keep finding work that the structured audit missed.

## Post-v0.6 milestone arc (v0.7 -> v0.9)

Per ADR 0020. Items may move between *future* releases as we learn; the
invariant is the END STATE each milestone names -- by the time we reach
v0.9, we are where v0.9 says.

- **v0.7 -- full OTP parity (NO-SURPRISES bar).** Anything a standard OTP 29
  build does, DREAM does too -- behavioral parity across the whole BIF / NIF /
  observability / distribution surface (complete NIF coverage + every functional
  gap vs stock OTP 29 closed: exotic crypto, socket/net, ssh, native-records,
  jiffy options, re residue, mnesia_frag; + real-world NIF-package tests) AND
  performance parity. On the perf side: the improved
  (type-specializing) JIT that keeps unboxed values in registers -- the
  real closer for the dispatch-bound ratios v0.6 carries as diagnostics;
  NIFs; larger perf refactorings (e.g. immediate atoms/pids -- the boxed
  ADR-0013 deviation -- if the state-residency experiment did not already
  close enough of the gap); platform-specific perf such as io_uring (the
  named fix for the marginal v0.6 dist-throughput number). **Design note:**
  v0.7's NIF native-call ABI and v0.8's Rust<->BEAM interop are ONE
  native-call + native-process boundary (aligned with the existing "native
  Rust processes" additive seam), built once with the v0.8 ergonomic interop
  as its known consumer -- not two ABIs.
- **v0.8 -- Erlang <-> Rust compatibility.** Rust-side support libraries for
  writing Rust that plays nice with the BEAM: call Elixir from Rust and vice
  versa, with full BEAM-feature support. The ergonomic layer over v0.7's
  native-call boundary. **The full design lives at `docs/rust-interop/`**
  (vision + design law, the four process homes, codec + borrow law,
  messaging, lifecycle, imports, assembly, observability, the
  one-sentence acceptance test, ordered increments) -- scoped as a
  keystone capability, not a minimal QoL layer.
- **v0.9 -- extended functionality beyond the BEAM.** DREAM doing what BEAM
  cannot while staying BEAM-compatible -- e.g. novel deployment targets
  (WASM / embedded / unikernel), speculative and future-valuable (NOT permanent
  non-goals). Items land here as the beyond-BEAM surface takes shape; a
  genuinely far-out item may reach for a theoretical v0.10, but most future work
  is v0.7-v0.9.

## North star -- pure-Rust DREAM (post-v0.6)

The `dreamvm-node-substrate` seam (ADR 0011, the erly-boundary
doctrine) converges DREAM and erly so that erly's OTP-service
hosts (supervisor / gen_server / application_controller /
release-handler) run on a substrate trait DREAM implements. The
result is a pure-Rust single-binary DREAM where the OTP-interp
boot path is one option and a native Rust OTP service tree is
another, both speaking the same scheduler / process / mailbox
substrate.

The erly side of the seam (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight. ADR 0012
preserves the Rust-AC reference shape on the `rust-ac` branch;
a revival needs a fresh ADR with a real trigger (typically: the
erly seam ready + a measured benefit + a consumer).

This is post-v0.6. v0.6 ships on the OTP-faithful path that v0.5
shipped; the seam migration is a 1.x or 2.0 program.

## 1.0 -- stability commitment

Per ADR 0007 (amended). Triggers when:

- v0.6 has shipped (production-grade BEAM replacement gate met).
- At least one external consumer is using DREAM in production
  (or a representative production-shape workload).
- The API has been through at least one "soak period" of ~3
  months with no major restructurings.

The 1.0 sweep walks every public surface for stability, adds
`#[non_exhaustive]` where appropriate, locks the supported OTP
range, and tags. Post-1.0, semver is strict.
