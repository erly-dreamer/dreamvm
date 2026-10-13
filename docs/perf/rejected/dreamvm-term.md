# dreamvm-term rejected performance changes

## Trace message graphs directly to the tail writer

- **Idea:** remove the intermediate generic term-plan staging between graph
  tracing and the canonical tail writer when copying a message graph
  (`src/execution_word/region_set/storage/direct_copy.rs`).
- **Verdict:** `reopen`. It removed work and was deleted only for missing a
  fixed 5% retain rule that no longer applies.
- **Evidence:** 2026-10-11, three interleaved CPU 2 pairs against the ordinary
  release baseline. Ring: task-clock -2.69%, instructions -2.06%, cycles
  -2.78%. Gen_server: task-clock +0.22%, instructions +0.49%, cycles +0.51%.
  See the
  [screen record](../runs/c1-c3-broader-runtime-2026-10-11.md#message-graph-copy-direct-tail-staging-screen).
- **Source:** deleted; the screen record names the source identity.
- **Reopen when:** now. A ring gain from deleting staging is worth taking if
  gen_server stays flat over more runs.
