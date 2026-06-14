# Gate-3 completeness verdict (2026-06-14)

An evidence-based answer to the v0.6 Gate-3 question: **is there any
ACTIONABLE BEAM-shaped work left in `backlog.md`, or is the remaining
backlog entirely principled-deferred / out-of-scope / perf-contingent /
promote-per-consumer / ERLY-owned?**

Authority for the categories: `docs/stewardship/scope-and-completeness.md`
(out-of-scope is principled, not a soft "later"; "no internal consumer
yet" and "we will get to it later" are NOT valid deferral reasons for
BEAM-compat behaviour). Cross-checked against the code in this worktree
and `docs/process/v0.6-readiness-audit.md` (the broad gate assessment;
this doc is the narrow Gate-3 entry-by-entry tally).

## Verdict, up front

**Gate-3 is substantially MET.** The BEAM-shaped backlog has drained to
its principled floor. After this audit's grooming pass (stale-resolved
entries removed per the delete-on-completion rule), every remaining
v0.6-IN entry falls into a principled-not-actionable category: ERLY-owned,
2-daemon-harness-gated, perf-contingent, promote-per-consumer,
layer-blocked (cross-process execution state / caller-pid threading), or
a genuinely-deferred multi-crate refactor whose risk exceeds its pre-1.0
value.

**The honest count of ACTIONABLE-now BEAM-compat gaps is small: 3**, all
narrow (no wide-surface holes), and each already filed precisely in the
backlog with its OTP citation and fix location. They are listed below. (The
prior count of 4 included the seq_trace token desync on selective receive,
which this wave FIXED -- `op_remove_message` now consumes the matched message
+ its token in lockstep via `Process::consume_current_message_token`; the
failing-first test `selective_receive_installs_matched_message_seq_trace_token`
is active + passing. It is no longer actionable-open.)

The single remaining STRUCTURAL wall to v0.6 is NOT a Gate-3 backlog
item -- it is the Gate-2 dispatch/codegen perf cliff (fib/sieve/gen_server
above 1.5x; compat-tool boot path perf-blocked). That is perf engineering,
tracked under Gate 2 / ADR 0018, not a "fresh BEAM-shaped feature."

## The 4 ACTIONABLE-now BEAM-compat gaps (the real remaining Gate-3 work)

These are genuine OTP-compatibility gaps a real `.beam` consumer can hit,
with a real engineering path, NOT blocked on an external trigger. Each is
narrow.

1. **Dynamic-apply `ProcessBifCtx` gap on the external-fun arm**
   (`dreamvm-interp::apply_fun_inner`). A `.beam` `fun erlang:erase/1` /
   `fun erlang:get/1` (etc.) handed to a *native* higher-order BIF
   (`lists:filtermap/2`, `lists:foreach/2`, ...) routes the static-BIF /
   external-fun arm into the `.beam` `nif_error` stub instead of the
   pdict / runtime-state intercept the direct-call path uses. The
   `ProcessBifCtx` threading that fixes it is already in place for the
   in-process-BIF arm (`interp_intercepts_via_higher_order_bif_apply_fun`
   passes); the remaining work is sweeping the same intercept arms onto
   the external-fun arm + the non-runtime intercept families (code / init
   / file / port / persistent_term CallExt intercepts) at the
   apply/2,3 + Apply-opcode + call_fun + apply_fun_inner sites. Pinned by
   the `#[ignore]`'d `pdict_via_higher_order_bif_apply_fun` /
   `erlang_runtime_bifs.rs`. **Gate-1 divergence.** Why real: erl_eval /
   ExUnit / meck routinely apply funs of erlang BIFs through HO BIFs.

2. **`BangOpResult::Badsig` silent-drop on a bad port send**
   (`dreamvm-interp` / port send path). A `Port ! BadMessage` that OTP
   rejects with a signal-level `badsig` is silently dropped by DREAM
   instead of producing the OTP-observable outcome. **Gate-1 divergence**
   (a known silent divergence the BEAM-compat discipline must surface).
   Why real: any `.beam` doing raw port sends with a malformed term.

3. **Top-level bare tail-call into a trapping BIF ->
   `UnsupportedInstruction`** (`dreamvm-interp`). OTP rewrites heavy
   tail-BIF sites into a resumable `i_call_ext + deallocate_return` frame;
   DREAM's `Deallocate + CallExtOnly` with an empty stack has no frame to
   resume into and raises `UnsupportedInstruction`. Fix: synthesize a
   top-level resume frame (interp substrate). **Gate-1 divergence.** Why
   real: a `.beam` whose last expression is a trapping BIF tail-call.

A near-fifth, deliberately NOT counted as actionable-now because it is a
DECIDED three-crate refactor whose risk exceeds its pre-1.0 value (a
principled deferral, not incompleteness): **hoist the tuple-record
predicate into `dreamvm-term`** to drop the heavy `dreamvm-ets` ->
`dreamvm-bif-erlang` dep edge. Behaviour is already correct; this is a
build-hygiene cleanup.

Also adjacent: the **`spawn_request` arity-vs-arglist badarg residual**
and **`function_exported/3` export dual-source-of-truth** both carry an
explicit "REPRODUCE / probe against OTP first" instruction in the backlog
-- they are investigate-first, not yet proven divergences (the backlog's
own discipline: verify against OTP source before opening a fix chunk). Not
counted until the OTP-29 behaviour is confirmed a real gap.

## Remaining backlog by category (the principled tail)

Counts are of distinct backlog *entries* after grooming, classified by
the scope-and-completeness taxonomy. The point is the SHAPE, not a
to-the-unit census (entries vary in granularity).

### Perf-contingent (land only if the bar measures the cost; Gate 2, not Gate 3)
~14 entries. JIT Tier 2 + `dreamvm-types` (ADR 0017 DEFER, substrate-first);
the IR instruction-count lever (ASSESSED no-safe-work on the real corpus);
the superinstruction encoding lever (ATTEMPTED, REVERTED, codegen-bound
no-win); switch->threaded dispatch (NO-GO -- nightly-only + measured slower on
DREAM's shape, `docs/design/threaded-dispatch-feasibility.md`); the JIT
readiness sequencing increments; HAMT-for-large-maps; CATree ETS backend;
lock-free atom-table read path; `decentralized_counters`; TLS session
resumption; acceptor-pool single-mutex; CompiledPattern perf measurement;
streaming/mmap `.beam` load; `SelectVal Box<[..]>`;
`unsafe-gc`/`unsafe-threaded-dispatch`/`unsafe-mailbox-linked-list` (all
ADR-0009 feature-gated, default-off, need >=20% evidence). The named
compute-microbench dispatch cliff is now a Gate-2 DESIGN DECISION (reframe vs
re-architect -- every v0.6-scoped lever exhausted; see the v0.6-readiness-audit
ESCALATION box), NOT a fresh BEAM-shaped feature.

### ERLY-owned (route to erly agent-pool; DREAM consumes via thin wrapper)
~25 entries. `erly-rpc-tokio` (`rpc:call/4`), `erly-io-host-core`,
`erly-erpc-host-tokio`, `erly-dist-pool-tokio`, the trace/profiling client
set, `erly-crashdump-encode` (the `emit_text` swap, BLOCKED on an erly
public `CrashDump` builder), the cross-node introspection client set,
`erly-net-kernel-tokio`, `erly-code-host-core`, the dist small-msg RTT
lever, the `.boot` `$ROOT` resolver, the legacy-`Atom`-chunk loader
rejection, the `[safe]` COMPRESSED_EXT decompress helper, and the erly
`file_io_server` `get_until` device (the Chain-A remainder chunk 1). These
are correctly out of DREAM's home crate per the erly-boundary doctrine.

### 2-daemon-harness-gated (need a second live daemon in the acceptance harness)
~6 entries. DREAM-as-INITIATOR + true two-DREAM-daemon spawn_request;
cross-node `{alias, demonitor}` 2-node differential; cross-node
exit/link/unlink live 2-daemon differential (the unit + wire-codec legs
already pinned); the distributed-spawn name/alias exit 2-node
differential; cross-node timer-ref normalization 2-node leg;
`peer:start_link/1` end-to-end. R5b/R6 already prove the harness CAN host
two daemons (dist-app placement/failover/takeover run there), so these are
harness-extension work, not capability gaps. Legitimately gated: the
single-daemon legs are pinned; a second daemon only re-tests composition.

### Promote-per-consumer (niche surface, honest notsup/stub, no internal consumer)
~18 entries. Exotic ECDSA curves (Koblitz/brainpool/binary families; loud
`notsup`, RustCrypto `k256` ready for secp256k1); ed448 / Ed25519ph /
ML-DSA / DSS leaf cert algorithms; RSASSA-PSS distinct-MGF1; PKCS#12
parsing; legacy PBES1/DES-EDE3/AES-192; `binary_to_term/2 [safe]` atom
restriction; the exotic-PCRE2 residue (recursion/DEFINE/`\R`/`\X`);
`maps:filter/2` iterator fast path; `prim_tty:isatty/1` real check;
`zlib:set_controlling_process/2` + `deflateParams/3` mid-stream;
`phash2` for Resources; `prim_tty:wcswidth/1` arg-shape; the
`erl_debugger` full attach; `zstd`; cover-compiled module support;
`erts_internal:spawn_request/4` deferred surface; the IP-tracer port
wiring + `call_time` accumulator. Each raises honest `notsup`/`badarg` or
is path-ready -- never a silent wrong answer.

### Layer-blocked / cross-cutting-substrate (real reason, sequenced)
~7 entries. The live 5-tuple `sequential_trace_token` cross-process
reconstruction (needs layer-7 sender-Pid state reachable at layer 6); the
scheduler mailbox-manipulation capability (unblocks pg `demonitor/2` flush
+ `controlling_process/2` flush -- design once, touches `dreamvm-sched`);
the ETS-compiled-MS magic-ref (governed by ADR 0013 chunk N5, sequenced
after the boxed-ref variant lands); the native-record repr (FOUR-site
flip, gated on a real OTP-29 native-record consumer; `is_native_record`
always branches away in current stdlib); `put_record/6` opcode 189 full
impl (same trigger); `inet:controlling_process/2` not-owner check (needs
caller-pid threading into every BIF crate's `BifFn` type); `code_change/3`
+ `Config.Provider` (Chain-A AC-boot-gated).

### Out-of-domain / out-of-scope (permanent v0.6-OUT, principled cut)
The v0.6-OUT section + the OUT->CONTINGENT reclassifications. Multi-tenant
primitives, WASM/embedded/unikernel, DREAM-specific OTel, C NIF ABI,
wholesale OTP reimplementation, `gen_sctp`, wxErlang GUI, `mFn:M:F/A`.
Reclassified to CONTINGENT: `:mnesia`, `:ssh`+`:ssh_sftp`, atom GC,
adversarial-bytecode hardening. All correctly principled.

### By-design non-deterministic (oracle spot-checks; the ADR-0008 carve-out)
2 entries: the **pg** and **logger** spot-check oracle generators. The
entire oracle-regenerator arc (exception, bif, interp, crypto, lists,
maps, process, mailbox, gc, zlib, counters, code_server, application,
jiffy) is now FULL or PARTIAL regenerators; only pg + logger remain
spot-checks by design, entanglement reasons documented in
`crates/xtask/src/oracle/mod.rs`. This is the principled floor for the
oracle discipline, not an open gap.

### Research-thread anti-coast sweeps (the convergence proof, not entries)
The 12 research threads (stdlib parity, persona empirical loops,
observability smoke, Phoenix feature loop, OTP-bump dry run, perf sweep,
cluster-ops smoke, rebar3/hex, dialyzer/typer, common_test, stress/soak,
migration docs) have NOT been run to convergence. These are the discipline
that proves the backlog is *genuinely* empty rather than merely
structurally drained -- several are gated on the Chain-A remainder or the
dispatch perf cliff. Running them is the final Gate-3 close-out step; they
surface net-new entries by design, so "Gate-3 met" is provisional until
they converge.

## Conclusion

Gate-3 is at its principled floor for the actionable-NEW tier. The
remaining backlog is overwhelmingly principled-deferred / out-of-scope /
perf-contingent / ERLY-owned / promote-per-consumer / harness-gated /
layer-blocked. The honest residual of ACTIONABLE-now BEAM-compat gaps is
**3 narrow Gate-1 divergences** (the dynamic-apply external-fun
`ProcessBifCtx` gap, the `Badsig` bad-port-send silent drop, and the
top-level trapping-tail-call resume frame), each filed precisely with an OTP
citation and a fix location. (The prior 4th -- the seq_trace token desync on
selective receive -- was FIXED this wave.)

The dominant blocker to v0.6 shipping is the Gate-2 dispatch/codegen perf
cliff, which is now a DANIEL-LEVEL DESIGN DECISION (reframe vs re-architect;
every v0.6-scoped dispatch lever is exhausted) tracked under ADR 0018 + the
v0.6-readiness-audit ESCALATION box -- not a BEAM-shaped backlog hole. The
final Gate-3 close-out remains the
research-thread anti-coast sweeps to convergence.

Confidence: **high** on the categorization and the 3-item actionable
count (each verified against the backlog text + spot-checked against the
code/tests this session). Medium on completeness of the actionable count
itself, bounded by the un-run research sweeps -- those exist precisely to
surface what a static backlog read cannot.
