# First-class Rust/BEAM interoperability

Status: active v0.8 scope for retained-source typed decoding, nested resource
and opaque-value composition, and cancellable monitored service requests. It
informs the functionality side of
[runtime delivery](runtime-architecture-ceiling-removal.md) and aligns with the
public [Rust SDK reference](../reference/rust-sdk/README.md) and
[process contract](../design/process/rust-beam-process-convergence.md).

## Active composition rules

1. **Keep execution intent explicit:**
   - `apply` enters `.beam` execution on the **same `Pid`**, preserving
     `self()`, the process dictionary, links, monitors, and resource ownership.
   - `eval` uses an isolated caller process.
   - `call` sends an OTP `$gen_call` service request with a one-shot monitor
     alias (`ALIAS_REF_FLAG`) that retires cleanly on reply, target `DOWN`,
     timeout, or dropped caller future before mailbox reuse.
2. **Zero-AST typed codecs (`Encode` / `Decode`):**
   - Encoders write directly into the target heap cursor or detached slab
     without intermediate AST trees, and have no leaked internal storage types
     in `dreamvm-native`.
   - Decoders read directly from turn-scoped borrows while preserving nested
     `Resource<T>` handles, opaque pass-through terms, and actionable failure
     values without re-executing BEAM code.
3. **Exclusive home contexts:**
   - `Async`, `Thread`, `Fiber`, `TypedGenServer`, and `Node::with_process`
     lend exclusive process capabilities without exposing ambient thread-local
     heap state.
   - Normal `#[bif]` callbacks stay non-blocking on the scheduler; blocking or
     CPU-heavy native work uses explicit dirty offload or dedicated `Thread`
     processes.
