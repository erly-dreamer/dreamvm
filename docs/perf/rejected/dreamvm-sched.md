# dreamvm-sched rejected performance changes

## Packed atomic wake word for message ingress

- **Idea:** replace the ingress-state mutex's wake bookkeeping with a separate
  packed atomic wake word.
- **Verdict:** `not worth its complexity`. Its CPU change was under two percent
  and it gave no requested-byte density benefit, while adding a second
  synchronization path beside the mutex that already owns admission.
- **Evidence:** recorded with the ingress design in
  [runtime authority protocols](../../design/runtime-authority-protocols.md)
  and the [sched scope](../../crates/dreamvm-sched.md).
- **Source:** not retained.
- **Reopen when:** ingress wake handling shows up as a measurable share of a
  messaging workload's cycles.
