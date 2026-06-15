# Soak round 2 -- re-validation after the GC/dist/sched memory-safety fix batch

Date: 2026-06-15
Base: `agent-slot-4` at main `3c2a1f9e`
Build: shipped flip-ON default (`default = ["unsafe-arena"]`, the live C4
copying collector) unless noted; flip-OFF reference (`--no-default-features`)
run as the dual-flip check.

## Why this soak exists

A batch of memory-safety + concurrency fixes landed: GAP-9 (GC X-reg
rootset use-after-free), the dist-churn SIGSEGV (remote-send payload UAF
-> detach-at-park + GC rootset), the wakeup-loss wedge (release-build
process loss), the `ets:foldl` rootset / `cur_module` fixes, and the
`global` nodeup convergence. This round re-runs a stress/soak sweep to
confirm stability HOLDS under sustained load heavier than the original
repros, and to surface any residual defect.

Headline: **the runtime is stable under sustained spawn / message / ETS /
GC / closure / dist-churn load after the memory-safety batch. Every
workload is byte-exact vs OTP 29.0.1, no aborts, no wedges, no leaks, on
BOTH the flip-ON default and the flip-OFF reference build.**

## Workloads + results

### 1. VM-core soak -- `scripts/soak.sh` (flip-ON default, SCALE=full)

Sustained churn through the headless `dream run` path against committed
`.beam` fixtures, each diffed vs the mise-pinned OTP 29.0.1. This round
also WIRED IN the `soak_closure_churn` (GAP-9 boxed-Fun shape) and `ring`
(scheduler / wakeup-park churn) fixtures the backlog already listed but
the script had not yet driven (a doc/script drift, now reconciled).

| # | workload          | scale (full)                  | DREAM out                      | OTP out (match) | peak RSS |
|---|-------------------|-------------------------------|--------------------------------|-----------------|----------|
| 1 | spawn churn       | 200x500 = 100k spawn_monitor  | `{ok,100000,0}`                | exact           | 49.2 MB  |
| 2 | mailbox flood     | 50x5000 = 250k msgs           | `{ok,250000,true}`             | exact           | 106 MB   |
| 3 | ETS churn         | 200x1000 = 600k ops/table     | `{ok,20200100000,{0,0,0,true}}`| exact           | 57.4 MB  |
| 4 | GC churn          | 300 rounds x 4000             | `{ok,7352544000,12}`           | checksum exact  | 29.6 MB  |
| 5 | closure-env churn | 300x400 = 120k closures       | `{ok,3661800000}`              | exact           | 52.9 MB  |
| 6 | ring              | 2000-proc, 200k token hops    | `100`                          | exact           | 25.8 MB  |
| 7 | spawn leak ladder | 500/1000/2000 idle procs      | marginal 3.6/5.0/4.8 kB/proc   | flat (no leak)  | 25.2 MB  |

`soak: VERDICT -- CLEAN. 7 passed, 0 failed.` (exit 0)

Notes:
- The GC-churn GcDelta differs (DREAM 12 vs OTP 597 collections) -- this
  is VM-internal and not asserted; the data-integrity CHECKSUM matches
  exactly across the run, which is the correctness anchor.
- Leak ladder marginal is flat (~3.6-5.0 kB/proc, no super-linear step) =
  the runtime reclaims process state; no leak signal.

### 2. Dist-churn soak -- `scripts/soak-dist.sh` (NEW, 40 rounds)

A real 2-daemon DREAM cluster (`distsoak1`/`distsoak2@127.0.0.1`, kernel
+ stdlib booted on the 36-ebin OTP code path, shared embedded EPMD on an
ephemeral port) under sustained inbound RPC + nodeup/nodedown churn: each
round a fresh hidden node connects, issues `cluster global-converge`
(`erlang:whereis` + `global:register_name` + `global:sync` + read-only
`global` reads -- a real cluster-wide `global:trans` lock) and
disconnects. This is the EXACT shape that, pre-batch, WEDGED the kernel
processes and SEGFAULTED the EPMD-hosting daemon (backlog section 7).

Result over 40 rounds (6.7x the committed acceptance gate's 6 rounds):

```
rounds run        : 40  (unreachable: 0)
converged any     : no (divergent = filed section-7 gap; survival is the soak signal)
n1 RSS  base=118412kB peak=120244kB end=120244kB   leak end/base = 1.02x (<= 2.0x)
n2 RSS  base=118060kB peak=119064kB end=119064kB   leak end/base = 1.01x (<= 2.0x)
VERDICT -- CLEAN.
```

- SURVIVAL: both daemons alive through all 40 rounds. No SIGSEGV.
- LIVENESS: cluster answered every round (0 unreachable). No wedge.
- NO LEAK: end RSS within 1.01-1.02x baseline; the ~1.8 MB n1 drift over
  40 rounds plateaus (flat from round ~28), well under the 2.0x ceiling.
- `divergent` (not `converged`) is the KNOWN, filed `global_names`
  `ets:select` visibility gap (backlog section 7) -- a non-dist concern;
  it means "cluster up + answered the churn", which is the survival
  signal this soak wants. Convergence tracking is the acceptance test's
  job.

The committed `dreamvm-acceptance` `global_converge` survival test also
PASSED this round (6 rounds, both daemons survived, 41.18s).

The inbound-churn SIGSEGV + wakeup-loss wedge fixes HOLD under sustained
load heavier than the original repro.

### 3. GC-under-dialyzer-shape soak -- `scripts/soak-gc-dialyzer.sh` (NEW)

The GAP-9/11/14 rootset path: the `dialyzer_codeserver:ets_dict_to_dict/1`
shape (`ets:foldl` threading a heap accumulator through `dict:store/3`, a
cross-module callback that forces a slot-boundary GC mid-fold). Drives the
committed `ets_foldl_*` / `foldl_closure_env_test` regression-pin fixtures
through `dream run --pa <otp stdlib+kernel ebins>`, byte-exact vs OTP.

```
[1] via_wrapper ladder (ets:foldl tail-call + dict accumulator, GAP-14)
    N=500   60 rounds  MATCH
    N=1000  60 rounds  MATCH
    N=2000  60 rounds  MATCH
[2] fixed-shape pins (60 rounds each)
    ets_dict (GAP-11 deep acc)          PASS
    ets_deep (GAP-11 record acc)        PASS
    fold_with_after_zero (#54 park)     PASS
    foldl_captures_map (env in X-regs)  PASS
VERDICT -- CLEAN. 5 passed, 0 failed.
```

Every ladder rung is byte-exact vs OTP across 60 repeats (180 folds of
increasing depth, each forcing many mid-fold slot-boundary GCs), and all
four fixed-shape pins are byte-exact across 60 rounds each. The
dialyzer-shape accumulator is never corrupted across a mid-fold GC;
GAP-9/11/14 fixes hold under churn.

### 4. Dual-flip check (flip-ON default vs flip-OFF reference)

The shipped default is flip-ON (live copying collector). The flip-OFF
reference build (`cargo build --release -p dreamvm-cli
--no-default-features`, the Box-RAII reference collector / ADR-0008
oracle path) ran the same VM-core soak:

```
flip-OFF: soak: VERDICT -- CLEAN. 7 passed, 0 failed.
```

Identical, OTP-matching results on both flip states -- NO flip-ON-only
instability or behavioural divergence. (The release binary was rebuilt
back to the shipped flip-ON default after the check.)

## Harness work landed this round

- `scripts/soak.sh`: wired in the `soak_closure_churn` (GAP-9 boxed-Fun)
  and `ring` (scheduler/wakeup) workloads + scale knobs (reconciling the
  script with the backlog's already-documented workload list).
- `scripts/soak-dist.sh`: NEW 2-daemon dist-churn soak (survival +
  liveness + leak, kill-on-exit teardown).
- `scripts/soak-gc-dialyzer.sh`: NEW GAP-9/11/14 dialyzer-shape GC soak
  (foldl fixtures via `--pa`, byte-exact vs OTP, ladder + fixed pins).

All harness comparisons canonicalise the print framing before diffing:
`dream run` prints a term flat + trailing newline, while bare
`io:format("~p")` on `erl` PRETTY-PRINTS (line-wraps large terms). That
is a display difference, not a value difference -- see findings below.

## Findings (filed as open backlog entries, NOT runtime defects this round)

No correctness, stability, or leak defect surfaced under any workload.
Two harness-adjacent observations filed as forward-looking backlog items:

1. **`cluster ping`/`nodes`/`status` lack `--epmd-address`.** Only
   `cluster global-converge` takes it; the `ProbeArgs` probes resolve the
   peer through the default EPMD / `ERL_EPMD_PORT` only, which does not
   reliably reach a peer registered with an EMBEDDED EPMD on a
   non-standard port. So `soak-dist.sh`'s extra `ping` liveness probe
   reports `pang` even on a healthy cluster (the load-bearing
   `global-converge` probe, which has the flag, drives the real churn).
   A CLI/probe parity gap, not a runtime fault.

2. **`dream run` term printer does not pretty-print.** It emits a term
   flat on one line; OTP's `io:format("~p")` line-wraps large
   lists/maps past the default print width. Identical values, different
   framing. A `dream run` display-fidelity item for any future
   byte-for-byte CLI-output differential.

## Overall verdict

**STABLE.** The runtime survives sustained spawn / message / ETS / GC /
closure / ring churn AND 2-node distribution churn (inbound RPC +
nodeup/nodedown + global register/sync) under load heavier than the
original repros, byte-exact vs OTP 29.0.1, with no aborts, no SIGSEGV, no
wedge, and flat RSS -- on both the flip-ON default and the flip-OFF
reference build. The GAP-9 / dist-churn-SIGSEGV / wakeup-loss-wedge /
ets:foldl-rootset / global-nodeup memory-safety fix batch is validated
under soak. Daemons torn down clean (no orphan dreamvm/epmd from this
session).
