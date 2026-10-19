# Rejected dreamvm-ets performance changes

## Borrowing the ordered traversal seat before allocating a path

**Idea:** Check for a sufficiently large, available path seat before creating
the traversal's original path buffer. On a matching warm snapshot, borrow that
buffer directly; on cold, busy, undersized or stale snapshots, allocate first
and recheck before borrowing any seat.

**Verdict:** `not worth its complexity`. The candidate added an early
qualification branch and a second seat check around the existing allocation
path. The final single-home and four-home results are small and mixed, with no
consistent benefit that pays for the extra path.

**Evidence:** Measured 2026-10-19 against the ordinary selected ordered-table
traversal using the real `ets_slot_rank` same-VM SchedulerSet consumer and its
shared named/public table. The workload covered ordinary reads, full key walks,
hash controls and natural mutation churn. Matched normal-library builds
differed only in the direct `dreamvm-ets/traversal-seat-first` feature. The
host was an Intel Core Ultra 9 285HX running Linux; one-home work was pinned to
CPU 2 and four-home work to CPUs 2–5. The initial comparison used warmup, seven
A/A pairs and seven interleaved A/B pairs; an authorized follow-up is included
in the final summaries. Percentages are reported A/B changes against the
baseline. CPU is child user+system time, instructions and cycles are process
counters, and peak RSS covers the whole process. Separate A/A controls are
shown rather than subtracted.

| Homes | Instructions | Cycles | CPU | Whole-process peak RSS |
| --- | ---: | ---: | ---: | ---: |
| 1 | −0.06% | −0.56% | −0.50% | −0.56% |
| 4 | −0.01% | +0.83% | +1.07% | +0.49% |

The corresponding A/A CPU and cycle changes were +0.32% and +0.02% for one
home, and −1.91% and −1.85% for four homes.

These summaries do not establish an application-wide gain or loss, a memory
saving, or an allocation-count change. The single-home reductions are small;
the four-home CPU and cycle results are adverse while instructions and RSS are
nearly unchanged. The underlying traversal-allocation finding remains genuine
and open; this rejects the seat-first implementation.

**Source:** The rejected candidate borrowed a capacity-qualified path before
allocating and, on fallback, allocated before rechecking generation, root and
seat state. The selected implementation restores the original allocation,
then opportunistically borrows the available path under its generation/root
check.

**Reopen when:** A simpler design or a representative workload demonstrates a
repeatable benefit that justifies changing the current path while preserving
the shared-reader, stale-generation and fallback controls.
