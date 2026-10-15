# Scheduler OS-signal empty-drain guard

Select the existing queue-readiness check before resolving erl_signal_server
and claiming the OS-signal queue, only when this scheduler has no retained
fanout holder. The ordinary async-I/O pass reaches this drain every logical
slot. An empty observation now avoids the atom/name lookups and queue mutex.
Positive observations keep the existing claim and recipient snapshot. No owner,
queue, cache, allocation path or layout is added. The experiment selector is
deleted; the owning workload remains behind a direct default-off bench feature.
Documentation effect: maintainer-only implementation and evidence; public API
and BEAM behavior are unchanged.

The existing Relaxed queue count is only a readiness hint. A producer can race
a false observation; later ordinary polls retain the existing progress bound.
The actual watcher enqueues without notifying a scheduler. Watcher arms run
before the drain, retained fanout bypasses the new check, and parking/wakes are
unchanged. Source review confirms atom/name lookups have no required side effect.
The new concurrent-publication regression checks empty-poll watcher-arm service
and exact ordered delivery of 32 alternating signal occurrences. Existing tests
cover retained fanout, peer claims, subscriber pruning, dropped-holder retry,
server policy and VM isolation.

Both experiment peers use one committed source and differ only in the private
candidate feature. The final ordinary source has no experiment selector and
uses the same features as the frozen original baseline. All called libraries
are ordinary release optimization 3, test=false, without optional observers,
System allocator. Cargo marks the bench main artifact test=true; the called
library is not test-configured. All builds, source/fixture/input hashes, binary
hashes and features are bound in the index and raw packet.

The 24 planned rows plus three unchanged-binary repeats each have seven pinned
A/A pairs, seven interleaved A/B pairs and two warm samples. Twelve representative
rows replay the promoted ordinary source. CPU is wait4 child user+system; the
userspace instruction/cycle counters also include the common launcher. All
counter scheduling is 100%. Whole-command setup, assertions, cleanup and
scheduler destruction are included. All three builds pass all 24 small smoke
shapes with matching occurrence/recipient digests.

Workers operate actual SchedulerSet siblings on CPU 2 or CPUs 2–5, sharing one
VM queue/registry. Native/server recipients are taskless constructed residents.
Queued cases push real occurrences before running. Claimed cases retain a real
peer claim until the fixed-count main polling finishes, then release/deliver it
in included cleanup. Stream cases push through the actual watcher publication
boundary on CPU 6 without notification. Main-phase poll/slot counts remain in
every stdout; queued/stream work has fixed deliveries but variable polling and
ingress cleanup. Those rows are busy-poll stress controls, not equal-poll timing,
parked-owner latency, OS signal syscall cost or application throughput. Finish
drives normal run_one ingress until each original mailbox has the exact expected
count; queue retirement alone does not prove destination consumption. Compute
executes committed jit_tailchain.beam and checks its integer result.

The experimental empty helpers use 85.961–99.331% less CPU. Registered-server
complete empty slots use 3.896%/4.800% less CPU for one/four owners, with
instructions -4.479%/-4.475% and cycles -3.545%/-4.823%. Without a registered
server, complete slots show smaller CPU changes -0.522%/-1.468%; the one-owner
repeat is -0.401%, within the size of A/A variation. These qualify recurring
empty work removal, not the same percentage of application speedup.

**Accept the positive-readiness instruction cost explicitly.** Fixed claimed
controls add 1.785% instructions for one owner and 1.526%/1.106% for four owners
(initial/repeat). Four-owner claimed cycles change +8.428% then -9.217%, CPU
+0.901% then -5.221%, with overlapping ranges. This does not establish a stable
positive-path timing win or loss. Four-owner queued eight-subscriber helper CPU
changes +0.827% then +0.278%; actual polls vary. Other populated controls have
both signs. The read/branch is real added work, accepted against the simple
empty-path savings. No attributable compute gain or exact timing parity claim.

Experimental peak RSS changes span -1.245% to +1.561%. No algorithmic storage
owner changes, allocation reduction or application memory saving is established.
Linked section totals shrink by 12,344 bytes in the experimental executable;
this does not quantify resident application memory. Production RSS and section
sizes are retained separately below and in the packet.

No builds or active child-agent work ran during timing. The initial five-second
precheck observed selected cores below 2.8% activity; its overwritten file is not
retained, so the campaign's own before/after host and per-CPU records remain its
raw host evidence. The retained repeat precheck is below 1.0%. Governors remain
powersave. A/A CPU variation reaches -6.712% on the contended empty helper;
perfect host quietness and sub-percent conclusions are not asserted. Production
precheck and every A/A control are retained separately.

Fresh-eyes review verifies source/ownership, the ingress cleanup correction,
all experimental pairs, exact digests, profiles and recomputed summaries.
Default scheduler library tests pass 480 with one existing skip. The broader
scheduler-only observer run passes 1,400 and fails one, with one skipped:
`rust_host_action_retry_retains_rooted_front_until_exact_inventory_install`
at selected_resident_action_retry.rs:269 expects delivery count 1 but sees 0.
It repeats on the exact test target. A pre-gate control restores the previous
drain with the candidate cfg replaced by always-false cfg(any()) (the feature
was removed at promotion), verifies that this is the only source difference,
and reproduces the identical failure. Production source is restored afterward.
Both logs are retained; no green integration-suite claim is made and no unrelated
Rust-host change is included. All-target Clippy with required integration-test
observers and ordinary library/bench Clippy pass, as does formatter/diff checking.
The eleven earlier focused signal tests also pass.

The ordinary-source replay confirms registered-server empty-slot CPU changes
-5.746%/-3.929%, cycles -4.669%/-3.894%, instructions -4.456%/-4.464%.
Without the server, CPU is -2.134%/-1.982%. Claimed four-owner CPU +1.830%,
cycles +3.909%, instructions +1.346% remain accepted positive-readiness cost;
there is no stable claim of positive-path timing parity. Populated helper and
slot CPU are -0.805%/-1.566%; stream slot CPU +0.143%. No attributable compute
gain is asserted. The production precheck is below 3.8% on selected cores.

**The production component footprint cost is accepted explicitly.** Peak RSS
increases 13.930–26.570% across the twelve rows. Two separate matched long-compute
smaps pairs attribute executable-file RSS 21,040→28,464 KiB and
20,672→28,272 KiB, while Pss_Anon is 5,316→5,328 KiB and 5,328→5,320 KiB.
That is an actual roughly 7.3 MiB file-image residency increase, not a memory
saving or discarded noise. It does not establish application RSS cost or
harmlessness under pressure. Linked production section totals shrink by 40
bytes (text +24, BSS -64); no allocation path or storage owner changes.
Profiler/smaps diagnostic commands are separate from ordinary timing, and no
allocation-count reduction is claimed. Acceptance rests on the small existing
read/branch and demonstrated recurring empty-work saving, with this observed
component memory cost retained. These affected-crate
checks are not workspace-wide tests or release acceptance.

The [index](sched-os-signal-gate-2026-10-15.json) and
[raw packet](sched-os-signal-gate-2026-10-15.json.zst) retain all samples,
controllers, host evidence and validation logs. Positive percentages mean more
work/time. Component ratios cannot be added to earlier changes or substituted
for full application recovery.

| Workload | Source | Repeat | AB instructions % | AB cycles % | AB CPU % | AB RSS % | AA CPU % |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| compute-empty-server1-subs0-owners1 | experiment | False | -0.002 | -0.573 | -0.235 | -0.898 | +0.082 |
| compute-empty-server1-subs0-owners4 | experiment | False | -0.004 | -0.707 | -0.867 | -0.338 | +0.160 |
| helper-claimed-server0-subs1-owners1 | experiment | False | +1.785 | +0.085 | +0.054 | +0.382 | +0.237 |
| helper-claimed-server0-subs1-owners4 | experiment | True | +1.106 | -9.217 | -5.221 | -0.514 | -0.901 |
| helper-claimed-server0-subs1-owners4 | experiment | False | +1.526 | +8.428 | +0.901 | -1.017 | -2.295 |
| helper-empty-server0-subs0-owners1 | experiment | False | -66.936 | -75.132 | -85.961 | +1.302 | -0.170 |
| helper-empty-server0-subs0-owners4 | experiment | False | -69.477 | -98.150 | -98.885 | -0.734 | -6.712 |
| helper-empty-server1-subs0-owners1 | experiment | False | -87.238 | -89.810 | -94.609 | +0.023 | +0.079 |
| helper-empty-server1-subs0-owners4 | experiment | False | -87.595 | -98.855 | -99.293 | +0.350 | +0.962 |
| helper-empty-server1-subs8-owners1 | experiment | False | -87.113 | -89.734 | -94.575 | +0.751 | -0.047 |
| helper-empty-server1-subs8-owners4 | experiment | False | -87.331 | -98.949 | -99.331 | +1.561 | +0.206 |
| helper-queued-server1-subs1-owners1 | experiment | False | +0.009 | -0.762 | -1.332 | -0.358 | -0.093 |
| helper-queued-server1-subs1-owners4 | experiment | False | +0.524 | +0.722 | +0.620 | +0.253 | +0.370 |
| helper-queued-server1-subs8-owners1 | experiment | False | -0.002 | -0.522 | -0.661 | -0.812 | -0.202 |
| helper-queued-server1-subs8-owners4 | experiment | True | -0.041 | +0.105 | +0.278 | -0.202 | -0.036 |
| helper-queued-server1-subs8-owners4 | experiment | False | -0.317 | +0.377 | +0.827 | -0.366 | -0.392 |
| helper-stream-server1-subs1-owners1 | experiment | False | +0.008 | -0.212 | -0.624 | -1.245 | +0.838 |
| helper-stream-server1-subs1-owners4 | experiment | False | +0.981 | +0.383 | +0.926 | -0.429 | -0.975 |
| slot-empty-server0-subs0-owners1 | experiment | True | -1.370 | -0.696 | -0.401 | +0.187 | +0.459 |
| slot-empty-server0-subs0-owners1 | experiment | False | -1.380 | -0.338 | -0.522 | -0.802 | +1.248 |
| slot-empty-server0-subs0-owners4 | experiment | False | -1.353 | -1.276 | -1.468 | +0.890 | +0.344 |
| slot-empty-server1-subs0-owners1 | experiment | False | -4.479 | -3.545 | -3.896 | +0.140 | -0.254 |
| slot-empty-server1-subs0-owners4 | experiment | False | -4.475 | -4.823 | -4.800 | -1.181 | -0.066 |
| slot-queued-server1-subs1-owners1 | experiment | False | +0.010 | -0.198 | -0.110 | +0.309 | -0.182 |
| slot-queued-server1-subs1-owners4 | experiment | False | -0.236 | -0.799 | -1.096 | -0.297 | -0.211 |
| slot-stream-server1-subs1-owners1 | experiment | False | -0.003 | -0.122 | -0.184 | -0.434 | +0.053 |
| slot-stream-server1-subs1-owners4 | experiment | False | -0.133 | -0.876 | -0.828 | +0.552 | -0.243 |
| compute-empty-server1-subs0-owners1 | production | False | -0.002 | +0.466 | -0.321 | +19.772 | -0.332 |
| compute-empty-server1-subs0-owners4 | production | False | -0.002 | -0.098 | -0.890 | +18.386 | -0.298 |
| helper-claimed-server0-subs1-owners4 | production | False | +1.346 | +3.909 | +1.830 | +21.665 | -1.139 |
| helper-empty-server1-subs0-owners1 | production | False | -87.241 | -89.773 | -94.729 | +25.459 | -0.139 |
| helper-empty-server1-subs0-owners4 | production | False | -87.585 | -98.868 | -99.295 | +24.173 | -1.464 |
| helper-queued-server1-subs8-owners4 | production | False | +0.032 | -0.547 | -0.805 | +13.930 | -1.659 |
| slot-empty-server0-subs0-owners1 | production | False | -1.367 | -1.424 | -2.134 | +25.204 | +0.174 |
| slot-empty-server0-subs0-owners4 | production | False | -1.349 | -2.730 | -1.982 | +25.592 | -0.747 |
| slot-empty-server1-subs0-owners1 | production | False | -4.456 | -4.669 | -5.746 | +26.570 | -0.778 |
| slot-empty-server1-subs0-owners4 | production | False | -4.464 | -3.894 | -3.929 | +25.665 | +1.227 |
| slot-queued-server1-subs1-owners4 | production | False | -0.670 | -1.303 | -1.566 | +20.410 | +0.361 |
| slot-stream-server1-subs1-owners4 | production | False | -0.221 | +0.050 | +0.143 | +19.412 | -1.105 |
