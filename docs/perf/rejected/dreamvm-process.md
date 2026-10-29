# Rejected process performance candidates

## Shared current-process Cell

**Idea:** Replace generic current-process visitors with a shared Cell holding
the original mutable Process, using take/restore guards for current reads,
writes and scheduler effect rejoin.

**Verdict:** unselected. The consumer contracts do not require mutable Process
access through a shared facade. Direct exclusive ownership and explicit
callback reborrows remove this extra runtime layer. The separate typed heap
lender remains justified by its actual shared term consumers.

The prototype passes focused ownership, real-BEAM receive handoff and
default/native-only strict lint controls. That does not establish performance.
Its ordinary release uses Rust 1.95.0, default CLI features and the same erly
as the [streaming-list comparison](../runs/streaming-lists-2026-10-29.md).
The executable SHA-256 is
`9e43ff4e54d031b749a36b05a467cc6ddbe11f05986baade520e231a6f4dbb1e`.
Source history immediately before the direct-current callback conversion
retains the implementation; no preservation branch or selector is needed.

Serialized fixed-work campaigns use symmetric warmups, A/A controls,
alternating A/B pairs and complete pinned-OTP stdout. CPU is whole-child user
plus system time; counters include the common wrapper. Changes are ratios of
arm medians.

| Parent and row | A/B pairs | CPU change | Instruction change | Qualification |
| --- | ---: | ---: | ---: | --- |
| Selected encoder, ring | 3 | -1.097% | +1.069% | Separated CPU ranges |
| Pre-encoder, ring | 9 | +2.182% | +1.067% | All pairs slower; extreme ranges overlap |
| Selected encoder, gen_server | 3 | -0.355% | +0.461% | CPU ranges overlap |
| Selected encoder, ETF | 3 | +0.281% | +0.036% | A/A also drifts upward; no precise CPU cost claimed |

The nine-pair ring control matters: beating the regressed encoder parent alone
does not establish a shared execution gain. Its A/A CPU ranges overlap, with a
+0.545% median change. The campaign's work-core sibling peaks at 5% activity;
no builds or other timing campaigns overlap. These measurements do not
attribute the added instructions to any single guard or copy.

The direct replacement retains the same physical Process, explicit target
qualification, real lease controls and postlease retirement. Revisit a shared
Process lender only if a concrete consumer actually requires that access and
direct reborrowing cannot express its boundary. Do not keep the Cell merely
to preserve process-less callback signatures.

Replay the retained original commands in the streaming-list report with this
frozen candidate, each named parent and the pair counts above. Keep the
complete expected stdout, counter scope and measurement controls. Raw captures
remain outside the repositories while useful.

## Start signal-fold terminal scans at the maintained floor

**Idea:** In `Inbox`, begin the generation lookup for a resident signal-fold
publication or discard at `signal_floor`, and begin placeholder restoration at
that same offset. The candidate changes only these three searches; it does not
change the signal-floor maintenance rules or the order of inbox entries.

**Verdict:** inconclusive. The matched whole-command comparison did not show a
reliable benefit across the six workloads. The expired-alias, empty-prefix row
also had an adverse CPU result in the interleaved phase. The selector and its
three candidate paths are removed. This rejects this indexed-range variant;
the broader signal-fold scanning question remains open.

**Evidence:** Measured on 2026-10-18 against the integrated process code with
full-entry searches in all three methods. The owning
`dreamvm-sched` ordinary release benchmark used committed BEAM fixtures and
128 signal-fold operations, including setup, validation and teardown, for each
live/expired-alias workload at signal-message prefixes 0, 1 and 1024. Across
two blocks, each workload had 14 A/A pairs and 14 interleaved A/B pairs; each
block contained seven pairs of each type, and the second block reversed row
order. A is the ordinary full-scan implementation; B enables only the direct
`dreamvm-process/signal-fold-floor` feature. The runs were pinned to the selected CPU on
an x86-64 system. CPU is wait4 CPU time for the benchmark child;
userspace instruction and cycle counters include the wrapper and child, and
RSS is peak resident memory recorded by the runner.

Each table reports the median for each arm in that phase, followed by the
median of the 14 paired percentage changes `(arm 2 - arm 1) / arm 1`. Values
are ordered as child CPU milliseconds, cycles in millions, instructions in
millions, and peak RSS in KiB. Both A/A arms use the baseline binary; the A/B
phase uses baseline A and candidate B. The A/A phase is its own baseline
check, not a value subtracted from the A/B phase.

| A/A phase | Prefix | Arm 1 medians | Arm 2 medians | Paired median Δ% (CPU / cycles / instructions / RSS) |
| --- | ---: | --- | --- | --- |
| Live aliases | 0 | 10.303 / 92.883 / 163.747 / 43178 | 10.291 / 92.653 / 163.742 / 43112 | -1.217 / -0.381 / +0.006 / -0.102 |
| Live aliases | 1 | 10.274 / 92.398 / 164.355 / 43106 | 10.262 / 92.481 / 164.296 / 42906 | +0.006 / +0.158 / -0.035 / -0.192 |
| Live aliases | 1024 | 56.326 / 340.816 / 920.604 / 43022 | 56.326 / 339.389 / 920.583 / 43064 | -0.686 / -0.672 / -0.006 / +0.056 |
| Expired aliases | 0 | 10.873 / 96.124 / 172.099 / 43036 | 10.901 / 95.732 / 172.053 / 43006 | -0.222 / -0.630 / -0.030 / -0.042 |
| Expired aliases | 1 | 11.341 / 97.571 / 172.789 / 43052 | 11.033 / 96.082 / 172.766 / 43010 | -1.436 / -0.653 / +0.003 / +0.019 |
| Expired aliases | 1024 | 59.263 / 353.410 / 953.462 / 43078 | 59.487 / 353.355 / 955.707 / 42912 | -0.548 / -0.126 / +0.017 / +0.005 |

| A/B phase | Prefix | Arm 1 medians | Arm 2 medians | Paired median Δ% (CPU / cycles / instructions / RSS) |
| --- | ---: | --- | --- | --- |
| Live aliases | 0 | 10.269 / 92.524 / 163.738 / 43116 | 10.322 / 92.657 / 163.692 / 42994 | -0.103 / -0.215 / -0.007 / -0.190 |
| Live aliases | 1 | 10.499 / 93.132 / 164.320 / 43014 | 10.479 / 93.223 / 164.288 / 43088 | -0.182 / +0.020 / -0.014 / +0.261 |
| Live aliases | 1024 | 56.665 / 341.203 / 915.998 / 43060 | 56.652 / 341.646 / 919.721 / 43124 | +0.460 / +0.262 / -0.087 / -0.004 |
| Expired aliases | 0 | 10.930 / 96.333 / 172.085 / 43104 | 11.093 / 96.439 / 172.066 / 43102 | +1.322 / +0.563 / -0.006 / +0.154 |
| Expired aliases | 1 | 11.079 / 96.697 / 172.754 / 42958 | 11.233 / 96.963 / 172.764 / 42992 | +0.657 / +0.234 / +0.009 / +0.186 |
| Expired aliases | 1024 | 59.174 / 352.471 / 955.884 / 42966 | 59.225 / 353.632 / 959.012 / 42988 | -0.342 / +0.116 / +0.095 / +0.005 |

The A/B expired-alias, prefix-0 CPU paired median is +1.322%; its paired
bootstrap 95% interval is +0.088% to +2.592%. The other paired medians are
small and mixed. Across the 12 before/after host snapshots, 1-minute load
averages ranged from 1.05 to 1.56, 5-minute averages from 1.64 to 1.79, and
15-minute averages from 1.29 to 1.33. Full benchmark output matched for all
captured runs; instruction and cycle counter coverage was 100%. No builds or
other timing campaigns overlapped. The live workload exercises floor
advancement as markers convert. The expired-alias discard path only lowers
the floor, so the empty-prefix expired row does not gain a progressively
shorter search. The existing signal-fold prefix/order/late-kill invariant and
the scheduler's pinned-OTP priority oracle each passed with the feature off
and on. Those controls verify
semantics, not performance.

At measurement time, the baseline and candidate binaries used the ordinary
optimized profile without test-observability or fault-injection features.
Their historical build commands were
`cargo bench -p dreamvm-sched --bench signal_fold_terminals --features signal-fold-terminal-bench --no-run`
and the same command with `,dreamvm-process/signal-fold-floor` added. The six
fixed workloads ran through
`scripts/perf-fixed-compare.py --cpu <work-cpus> --reps 7 --task-cpu wait4-total --peak-rss`.
Each of two blocks collected seven A/A pairs and seven interleaved A/B pairs;
the second block reversed row order. The dedicated benchmark and selector
have since been removed, so these historical commands are not runnable from
the current tree without reconstructing that workload.

**Source:** The baseline uses a full `self.entries.iter().position(...)`
lookup for conversion and discard, and `self.entries.iter_mut().find_map(...)`
for restoration. The candidate used the indexed range below for conversion
and discard, and started restoration at `signal_floor` with
`iter_mut().skip(signal_floor).find_map(...)`:

```rust
(self.signal_floor..self.entries.len()).find(|&index| {
    matches!(
        &self.entries[index],
        InboxEntry::Signal(signal)
            if matches!(signal.as_ref(), Signal::ResidentSignalFold {
                generation: installed
            } if *installed == generation)
    )
})
```

The current code keeps the full searches. The retained unit invariant still
covers prefix indices, restoration, and late kill; its result is not treated
as a benchmark.

**Reopen when:** A representative workload establishes a reliable benefit
for a path where the floor is already advanced before repeated terminal
lookups, without an adverse result in the expired-alias control. The current
broader finding is still unresolved; this entry records only the measured
indexed-range candidate.
