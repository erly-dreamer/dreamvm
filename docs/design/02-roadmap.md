# Roadmap

The milestone-by-milestone arc. v0.1-v0.5 shipped; v0.6 is the
current target; 1.0 follows v0.6.

## The headline

DREAM's purpose is to be a **drop-in replacement for the C BEAM
VM**. The shipped milestones (v0.1-v0.5) built the foundation and
the BEAM-node half. **v0.6 is the production-grade milestone:**
full OTP parity with no known incompatibilities, comparable-or-
better performance vs C BEAM on the named workloads, and an empty
backlog of items that are BEAM-shaped. 1.0 follows v0.6 after the
API soak per ADR 0007.

Out of v0.6 scope, permanently: multi-tenant primitives, WASM,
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

## v0.6 -- production-grade BEAM replacement (current target)

The 1.0-eligible milestone. Three gates, all hard:

1. **No known incompatibilities.** Every observable divergence
   from C BEAM on a `.beam` input is surfaced and closed. Format
   gaps, semantic gaps, error-shape gaps, error-message phrasing
   that real BEAM tooling consumes. The latent "happens to work
   on ASCII," "Phoenix doesn't hit this path," "single-tenant is
   fine" items become real backlog entries and grind to zero.
2. **Comparable-or-better performance vs C BEAM.** On the named
   workloads in `docs/stewardship/performance-bar.md`: LiveView
   IO, compute-bound microbenchmarks (ring, factorial, primes),
   distribution throughput, process spawn / exit rate, cold-start
   latency. No workload more than 1.5x slower than C BEAM; ideally
   all comparable or better. **"C BEAM" here means BeamAsm-enabled
   C BEAM** (the perf harness oracle is the default JIT build). The
   path to the bar is the **interpreter** -- narrow `Term` (ADR 0013)
   + the dispatch-loop wins + multi-scheduler (ADR 0014). JIT Tier 2
   is a contingent *amplifier*, not the mechanism: BeamAsm is a ~2x
   template JIT over the OTP interpreter, while DREAM's current gap is
   17x-1500x (a boxed-`Term` representation cost), so the bar is
   reached by fixing the interpreter, not by adding a JIT. JIT Tier 2
   go/no-go is DECIDED (DEFER, substrate-first) in ADR 0017, with the
   trigger refined post-re-measurement in ADR 0018. **One named
   exception (ADR 0018):** `fibonacci` is a near-pure-dispatch microbench;
   after the narrow-`Term` flip its residual is the structural cost a
   safe-Rust *switch* interpreter pays vs C BEAM's threaded-code
   interpreter. ~1.5x on fib is not reachable by any v0.6-scoped lever
   (the interpreter dispatch levers take it toward ~15x-30x, the JIT's
   ~2x-4x cannot close the rest), so fib is gated at
   best-achievable-by-the-interpreter, not 1.5x. The aggregate bar across
   the application + compute-mix workloads is unchanged; the perf risk
   lives in the GC/messaging/scheduling substrate levers, not the JIT.
3. **Empty BEAM-shaped backlog.** When v0.6 ships, every
   BEAM-shaped item in `docs/process/backlog.md` is closed.
   Remaining entries are DREAM-extension (typed mailboxes, native
   Rust processes), CONTINGENT (gated by perf measurement), or
   out-of-scope (multi-tenant, WASM, embedded -- documented as
   such, not as deferred).

### Substrate-buildout progress (against the perf bar)

The substrate-buildout session landed the four programs the perf
numbers pointed at. Status against the v0.6 perf gate:

- **Narrow-`Term` (ADR 0013).** N0-N3 step 3 LANDED (shrink-the-enum,
  constructor-wrapping pre-pass, dense node-index table + immediate
  pid/port packing, golden-vector oracle + `ReprView` projection +
  match-site migration). **N3 step 4 -- the tagged-word flip taking
  `Term` 56 -> 8 bytes -- is the single biggest remaining perf lever**
  (the boxed `Term` is the measured root cause of the 17x-1500x
  throughput gap and the 248 kB/proc memory floor). N4/N5 follow.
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

After N3 step 4 lands, the bar is RE-MEASURED under the multi-scheduler
daemon; only then does any JIT Tier 2 trigger get evaluated (ADR 0017).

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
- **Term representation.** Bit-level binary / sub-binary
  representation LANDED (chunks 1-5); the narrow-`Term` tagged-word
  flip (ADR 0013 N3 step 4) is the headline remaining lever; Map HAMT
  for >32 entries with OTP-faithful sorted-key comparison and X-register
  file scale are perf-bar CONTINGENT.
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
  real `[compressed]`, `binary_to_term [safe]` enforcement, ETF
  Port encoding, `phash2` for Funs / Resources / Refs.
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
