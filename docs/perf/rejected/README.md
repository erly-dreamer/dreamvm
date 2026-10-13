# Rejected performance changes

One file per crate, named after the crate (`dreamvm-alloc.md`), records
performance changes that were tried and not adopted, so nobody repeats an
experiment without knowing its result. Ideas not yet tried belong in
[investigate later](../investigate-later.md); adopted changes carry their
measurements in their commit messages. A lever investigated over many steps
keeps its logbook in [experiments](../experiments/README.md); its entry here
carries the verdict and links to it.

A change that spans crates goes in the file of the crate that owns the
mechanism it changes.

## Entry format

Each entry is a `##` heading naming the idea, then:

- **Idea:** one or two sentences, and where in the code it applies.
- **Verdict:** one of
  - `slower`: a matched comparison measured a regression;
  - `not worth its complexity`: a real but small gain that does not pay for
    the code it adds;
  - `inconclusive`: the difference was inside the measurement noise;
  - `superseded`: the code it targeted has changed so it no longer applies;
  - `reopen`: rejected under a rule that no longer holds, or with new
    evidence that changes the answer. Re-judge it before relying on the
    rejection.
- **Evidence:** the workload or bench and command, the medians as deltas
  against the code it would have replaced, the number of interleaved runs,
  the date, and the host class. Link a run record if one exists.
- **Source:** the change itself. Inline a diff or sketch when it fits on a
  screen; past that, push the candidate to a tag named
  `perf-rejected/<crate>/<idea>` and name the tag. Do not cite commit hashes;
  rebases rewrite them.
- **Reopen when:** the condition that would change the answer.

Verdicts follow [performance](../../stewardship/performance.md): a candidate
is judged against the code it would replace, not against a fixed percentage.
