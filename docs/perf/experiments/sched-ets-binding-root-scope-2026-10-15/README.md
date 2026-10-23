# ETS match-binding workload

The owning benchmark runs real match-binding publication and checks complete
captures, retained nested values, mailbox FIFO and collection. Four-owner rows
use independent VMs; setup, validation and retirement remain part of each command.

Run a retained-state collecting case on the selected implementation:

```sh
DREAM_ETS_BINDING_WORK=match \
DREAM_ETS_BINDING_ROUNDS=8192 \
DREAM_ETS_BINDING_ROWS=16 \
DREAM_ETS_BINDING_RETAINED=64 \
DREAM_ETS_BINDING_GC=1 \
DREAM_ETS_BINDING_CPUS=2 \
cargo bench -p dreamvm-sched --bench ets_binding_scope --features ets-binding-bench
```

Comparative timing follows [quiet-host measurement](../../quiet-host-measurement.md).
The [dated run](../../runs/sched-ets-binding-root-scope-2026-10-15.md) retains the
matched feature-peer comparison and selected-source qualification. The selector
is removed from current source. Reproducing the original pair with the frozen
scripts requires reconstructing its source and feature definitions from Git
history. The [TOML inputs](../sched-ets-binding-root-scope-inputs-2026-10-15.toml)
remain the live controller configuration. The scripts bind ordinary profiles,
exact inputs, runtime fixture bytes, and measurement helpers.
