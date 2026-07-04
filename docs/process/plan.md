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

**v0.6 shipped** (v0.6.0 tagged 2026-06-30, internal milestone gate). Full OTP
parity (no known incompatibilities), multi-node Phoenix LiveView with cross-node
presence (`just acceptance` 23/23), empty BEAM-shaped parity backlog. Perf was a
REPORT, not a gate.

**v0.7 is the current target: the performance + native-code release.** The goal
is parity-or-better (ADR 0023, dropping the 1.5x ceiling). The program -- goal,
meter, experiment lab notebook, deeper-investigation queue -- lives in
`docs/perf/`; the forward backlog is in `docs/process/backlog.md` (now the
v0.7-and-beyond queue). 1.0 follows v0.6 after the API soak per ADR 0007. See
`docs/design/02-roadmap.md` for the milestone arc.

## Now

**The v0.7 native-code half (the NIF track) is COMPLETE** (2026-07-03):
ADR 0025, the boundary + registry unification, typed conversion, resources
round two, the dirty scheduler, and zstd (`compress/1,2` + `decompress/1,2`)
as the first differentially-validated consumer -- all on main. Full record:
*Last completed* + `docs/perf/experiments/nif-abi.md` + git log. (History is
NOT re-listed here per the update protocol.)

**v0.7 = FULL OTP PARITY, "NO SURPRISES" BAR** (Daniel, 2026-07-04): anything a
standard OTP 29 build does, DREAM does too -- no `notsup`/`badarg`/stub where the
reference succeeds. Behavioral parity (the whole BIF / observability / distribution
/ NIF surface) AND performance parity. v0.7 is NOT release-ready; the correctness +
native-code work below was necessary-not-sufficient. (The earlier "release-ready"
framing was premature.)

**The v0.7 OTP-parity FUNCTIONAL gap-closure batch is SHIPPED** to origin/main
`c80501d3..9a2ac67a` (2026-07-04): socket/`net` native esock host, `jiffy` arity-2,
the full `zstd` streaming/dict surface, the crypto sweep (secp256k1, RSA-PSS
distinct-MGF1, RC4, legacy block ciphers, PBES2 PKCS#8, AES unaligned-input, cert
`der_encode` round-trip), TLS `sni_fun` fix + pure-Rust PQ-hybrid `x25519mlkem768`,
native records (`put_record` interp path), observability (break-menu + system_profile),
`{silent,true}` trace fix, `zlib`/`memsup` contracts, `ssh`/`ssh_sftp` (already
delivered via OTP beam -- docs corrected), and `-epmd_module` config-layer parity +
the fabricated-citation cleanup. NIF MFA surface is now at parity (see
`docs/process/nif-gap-inventory.md`).

**REMAINING for v0.7:**
- **Perf-parity half (the co-equal v0.7 gate):** the dispatch cliff via the JIT +
  R6 serving scale-out; the pre-tag JIT-path perf-meter re-run.
- **Native-callback-into-BEAM substrate (TASK #33):** primitive LANDED; consumers
  wired: custom `epmd_module` (MFA), custom `erl_tracer`, dynamic TLS `{sni_fun, F}`
  (closure -- handle relocated to `dreamvm-node-substrate` + `ApplyFunNative`;
  fun runs on the VM per ClientHello, right cert served -- see
  `dreamvm-sched/tests/sni_fun_dynamic.rs`). REMAINING consumers on the same
  primitive: socket `select`/`nowait`, `verify_fun`-across-trap.
- **DANIEL'S DECISION (TASK #36):** the backend-limited exotic tail (brainpool/binary
  EC curves, PQC sig algs, ed448/Ed25519ph, `re` PCRE2-exotic) -- add a C backend
  (OpenSSL/libpcre2) vs documented honest-`notsup`. None hit by standard code.
- **Bounded items:** `-epmd_module` custom-dispatch (config landed), `term_to_binary`
  `[{compressed,zstd}]`, `mnesia_frag` multi-node, cover-compiled modules, records
  residuals (cross-module/ETF/phash2/JIT), `runtime_tools` profilers (erly-owned),
  `~p` wrap. See `# v0.7` in `backlog.md` + the task list.
- **Real-world NIF-package acceptance tests:** bcrypt/argon2/JWT(joken-jose)/TLS
  cert-chain/postgrex+SCRAM/zlib+zstd (run on a quiet host -- daemon-spawn flakes
  under parallel load). cowboy is pure Erlang -- no NIF.
Owed: gen_sctp SCTP probe (RESOLVED -- pinned OTP 29 also lacks it, parity); whether
the OTP tools (erl_call/heart/run_erl) join v0.7.

**SHIPPED so far (necessary, not sufficient):** native-code half (NIF track / ADR
0025 + zstd; `unsafe-jit` DEFAULT-ON + native recursion + PGO), R6 compute half
(steal-on-idle default ON), and the correctness completion batch (main ffa3b547):
arc-A UAF third strike fixed + ASan-guarded; R6 cross-scheduler FIFO closed for
message + signal delivery (ADR-0014 loom DoD) -- so the shipped-default (moving
collector + `unsafe-jit` + N=CPU) is memory-safe + FIFO-correct. Backlog reframed
version-organized + no-tombstones (main 285f9d4b + the OTP-parity re-bucket).
Genuinely-deferred (NOT parity gaps): R6 serving THROUGHPUT scale-out (env-blocked
rig), old-heap-discard-on-major GC (post-cut pass, repro committed live), the
dormant perf levers in `docs/perf/investigate-later.md`.

**v0.7 state (compact).** `unsafe-jit` is DEFAULT-ON (ADR 0024): self +
mutual recursion native, Tier-2 fixnum arith/comparison/Y-operand fast
paths, PGO release recipe (`just release-pgo`, ~11-22% on top); fib
70x -> 19.3x, sieve ~8.1x vs OTP; the PGO'd JIT binary beats the old
interpreter build on pure message-passing (carrying cost erased). R6 compute
half landed (steal-on-idle default ON; the +S8 regression was the trace-gate
Arc RMW, fixed); serving runs steal-OFF pending ADR 0022 FIFO-safe migration
(the 10.8k rt/s curve rode unsafe migration and is VOID -- real serving
scale-out is the parked R6 work). Two shipped correctness bugs found by the
first +S serving curve, both fixed + acceptance-validated (steal-leak
serving stall; ETS tid_term UAF). Full detail: `docs/perf/status.md`, ADR
0023/0024, and `docs/perf/experiments/{jit-recursion-deopt,jit-net-win,
pgo-release-build,serving-multisched-stall}.md`. Remaining v0.7 behind the
NIF track: R6 serving scale-out, cross-node dist ASan (cluster-gated),
fun-closure lazy-detach (meter landed), BOLT (env-blocked), the zeek MAYBE
tail, and `docs/perf/investigate-later.md`'s attributed levers.

---

**v0.6 keystone history** (C4 copying collector, Chain-A `file_server_2`
boot, the R1-R7 release-handling series) is durable in the design docs:
`docs/design/c4-copying-collector.md` (S0-S5 + C2-C15),
`docs/design/release-handling-and-dist-applications.md` (R-series), and the
probe/test files they cite. Pruned from this doc per the update protocol
(2026-07-03); git history carries the full arc.


## Remaining / next (forward-looking)

The forward queue behind *Now* is `backlog.md` (the v0.7-and-beyond queue)
plus `docs/perf/investigate-later.md` (unmeasured perf levers). The
v0.7 differential-tail worklist below is the parallel-fan-out INDEX into
backlog anchors; it fills sessions the NIF track cannot parallelize into.

## v0.7 differential-tail worklist -- CLEARED (2026-07-04)

The ranked parity-tail worklist is RETIRED. The verify-first sweeps proved the
"mostly-stale" hypothesis to completion: every ranked item is now real-fix-landed,
stale-retired (already-satisfied on main), or deferred-with-reason. Full
disposition: `docs/perf/status.md` "v0.7 completion / release-readiness"
(RETIRED-STALE + DEFERRED sections). Retired-stale this cycle: pg #6/#19, fprof
`return_to` #22, system_profile #23, Tracker-shard #2, seq_trace_token #48,
reconnect backoff #50. Real-fix-landed: coverage BIFs #25, error_handler
module-not-found + backtrace_depth=0 (#39/#42).

Residual items that remain genuinely OPEN but are NOT v0.7 blockers (all
deferred-with-reason, in `backlog.md` at their anchors):
- **#1 Chain A `file_server_2` sole front door** (erly `get_until`) -- KA-4
  architectural-purity cleanup; KA-3 already closed the functional gap. Erly-dep.
- **#5 rpc/erpc GL I/O** -- differential test committed (proves the already-4/4
  redirection); the `-remsh` pty leg is a separate small verify.
- **#8 native-record repr** -- trigger-gated (XL); serializes around the C4 flag-day.
- **#30 mix test meck / telemetry** -- needs hex deps; pre-release docs pass.
- **#49 SASL / error_logger MULTI-NODE report routing** -- likely
  satisfied-by-composition (single-node byte-exact; OTP does not cross-route
  reports); ACC-verify only.
- **#4 user_drv** -- stack SHIPPED; residual coverage only, not gating.

## Last completed

**v0.7 completion batch (2026-07-04).** A 4-lane parallel close that made v0.7
release-ready. The two remaining correctness blockers CLOSED: (1) the arc-A UAF
class THIRD STRIKE -- three `system_flag` trace-config statics (cpu_topology /
error_logger / system_logger) stored raw process-heap boxes; fixed by off-heap
detach, ASan-validated RED->clean (heap-UAF at `term.rs` raw_word reached through
the read-back compare), plus a PERMANENT monitor/profile/logger-enabled slice
added to the arc-A ASan matrix (`trace_config_uaf.escript`) -- the slice that
would have caught all three of this class; (2) the R6 cross-scheduler FIFO seam
(ADR 0022) closed for BOTH message and signal delivery (ingest-before-push,
N>1-gated, +S1 byte-identical), with the ADR-0014 loom DoD green (7 scenarios
incl. mixed message+signal). Plus real parity fixes: `code:coverage_*` -> OTP
badarg (#25), custom `error_handler` on module-not-found (#39), `backtrace_depth=0`
stacktrace floor (#42); and verify-first proof that the parity-tail remainder
(pg #6/#19, fprof #22, system_profile #23, Tracker #2, seq_trace #48, reconnect
#50) is already-satisfied on main. Gc old-heap-discard divergence CONFIRMED REAL
with a committed failing-first repro (fix deferred post-cut -- UAF-prone
generational change). Gates: `just gate`, full workspace, `just acceptance`.
Release-readiness record: `docs/perf/status.md` "v0.7 completion".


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

- **Bit-syntax non-ASCII correctness sweep.** The `Inspect.Reference`
  non-ASCII codepath + `json:decode` non-ASCII still want a bit-syntax
  correctness sweep against the `Repr::BitBinary` interpreter (probed
  clean in isolation; see backlog).
- **C4 collector flag-day is the `Term`-rep exclusion window.** No other
  `Term`-touching chunk may run concurrent with the C4 cons-variant
  ownership flip (the RAII-cons -> GC-owned young-heap flag-day). The
  remaining Term-rep work (N4 bignum/float guard, native-record)
  serializes around it (ADR 0013 / the N3 playbook).
- **`apply_fun` external-fun trap path -- DONE.** Multi-item
  `ets:foldl/foldr` (and the native lists/maps HO BIFs) now trap+resume
  across every item: `ApplyFunContinuation::EtsFold` carries the
  iteration state, `resume_ets_fold` re-`setup_closure_entry`s the next
  item, and a `.beam` callback that parks on a `receive` parks+resumes
  per item. Proven by `dreamvm/tests/ets_foldl_receive_park.rs`
  (5 items, 5 park+resume cycles) and `ho_bif_preempt.rs`. The sync
  fallback remains only for callbacks `setup_closure_entry` cannot lay
  out (native-BIF MFAs run inline / unloadable modules), which cannot
  park anyway.
- **Multi-scheduler residuals.** Cross-table process migration
  mid-flight is NOT wired (the `Stealer` seam is in place; the
  migration-FIFO-flush loom harness is owed), and the per-seam loom
  harnesses named in ADR 0014's DoD still owe coverage. Ports pin to
  their owner scheduler until migration lands. See
  `docs/design/multi-scheduler-runtime.md`.
- **Phase 1b pty test race.** One path hangs on the dev-container pty's
  master-to-slave forwarding limit. `#[ignore]`'d; un-ignore once the
  substrate change is confirmed sound under the multi_thread runtime.
- **`Inspect.Reference` non-ASCII node-name residual.** The production
  `ref_to_list` divergence is fixed (numeric channel_no); the remaining
  low-priority residual is non-ASCII node names hitting ArgumentError via
  Elixir's `IO.iodata_to_binary`.
- **CLI panic on user-supplied input** -- UX failure; partially
  addressed (too-long app name now returns usage error).

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done is
`backlog.md`; per-crate questions live in each crate's scope-doc
*Open questions* section. Resolved questions are removed -- the
decision's durable home is its ADR + the design / scope doc, not a
"DECIDED" record left in place here.

(None open. The recent narrow-`Term`, JIT-Tier-2, NodeSubstrate-seam,
multi-scheduler, and observability decisions are settled in ADRs
0013-0017 and the design docs they cite.)

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
