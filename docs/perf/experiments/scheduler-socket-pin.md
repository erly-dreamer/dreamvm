# Socket-holder pin relaxation -- the serving scaler (R6 part 2)

- **Lever**: let socket-holding connection-handler processes migrate across
  schedulers, so per-connection serving work redistributes off the acceptor
  scheduler. **Reframed** from the filed "deep socket-resource migration (chunk
  8 / XL)" to "relax an over-conservative pin + verify residency-follow under
  real migration" -- because an in-tree corrected analysis shows the sockets
  *already* migrate.
- **Branch**: `perf/socket-resource-migration`
- **Status**: **STEPS 1-2 LANDED + VALIDATED (2026-07-01).** The seed's core
  claim held: the pin was over-conservative and the sockets already migrate by
  construction. `holds_scheduler_bound_io` now pins ONLY port owners (OTP
  `ERTS_RUNQ_BOUND_FLAG`); the inet/UDP/TLS arms are removed, so connection
  handlers redistribute across schedulers. The genuinely scheduler-bound case (an
  in-flight trap) stays pinned by `Process::is_migratable` (`!= TrapWaiting`).
  VALIDATED: `socket_holder_migration_pin` inverted (holder now migrates, compute
  still migrates) + the memory-mandated SERVING acceptance all green with the
  relax active -- `cluster` 11/11, `liveview_deep_wire` 9/9, `channels`,
  `liveview_wire`, `phoenix_features`; plus conformance 5/5 and the
  migration/steal/signal sched battery. NO lost delivery under real
  cross-scheduler serving. REMAINING (needs a +S{8,16,32} serving-LOAD rig, not
  available on this box): steps 3-4 (spawn-placement M6 re-measure, accept-side
  distribution) + the throughput-scaling CURVE attribution -- the "does it move
  the flat curve" measurement, distinct from the "does it break serving"
  correctness gate this landing cleared.

## Current state -- the pin, and why it is likely over-conservative

A serving handler holds a socket, so even with steal FIFO-safe
([[scheduler-decoupled-delivery]]) it is pinned non-stealable by
`holds_scheduler_bound_io` (`drain.rs:1467-1474`): a process owning a port, a
TCP/UDP socket/listener (`dreamvm_bif_inet::any_socket_owned_by`,
`tcp.rs:2256`), or a TLS socket is declined at `grant_migration`
(`drain.rs:1495`). Stated rationale: "the reader task and async_accept
completion routing are bound to the origin scheduler's per-VM registries."

**That rationale is contradicted by an in-tree corrected analysis**
(`dreamvm-sched.md`, "Multiple schedulers and migration", and
`run_loop/drain.rs::holds_scheduler_bound_io`, verified against code):

- ONE shared `Builder::new_multi_thread()` tokio runtime; scheduler threads only
  `Handle::enter()` it (`daemon_cmd.rs:4223`). **No scheduler owns an I/O driver.**
- Every socket reader / accept / recv future is `handle.spawn`ed onto that shared
  runtime -- independent of any scheduler.
- Active-mode delivery (`socket_delivery_registry`) and async-accept completion
  are drained per-scheduler **filtered on actual residency**:
  `drain_where(|owner| table.contains(owner.inner()))` (`drain.rs:3014-3015,
  3056-3057`) -- they FOLLOW the process across a re-home.
- The ONLY genuinely scheduler-bound socket state is an in-flight trap on a
  `TrapWaiting` process (`pending_trap`, `drain.rs:3197-3214`), and
  `Process::is_migratable()` ALREADY pins that (`process.rs:2049`).

So the `holds_scheduler_bound_io` socket arm is a v0.6 conservative mitigation,
not a fundamental constraint -- the sockets already migrate by construction; the
genuine pin is already covered by `is_migratable`.

## Hypothesis

Once delivery is decoupled, **relaxing the socket/UDP/TLS arms of
`holds_scheduler_bound_io`** (keeping the port pin = OTP's
`ERTS_RUNQ_BOUND_FLAG`, keeping `is_migratable`'s TrapWaiting pin) lets
connection handlers redistribute. Combined with re-enabled spawn-placement (M6)
or steal, per-connection work spreads off the acceptor. **Expected gain: the
lever that closes the flat-+S curve for the SERVING / app-latency workload**
(where decoupled-delivery alone does not help -- every handler is a
socket-holder). Target: move the saturation curve from flat (489->583->600)
toward core-scaling, toward the ~26x-per-thread dispatch floor under parallel
serving load.

## Sub-chunks (ordered)

1. **(S) DONE 2026-07-01.** Residency-follow under REAL migration. The unit gate
   is `socket_holder_migration_pin::socket_holder_now_migrates` (a listener-owning
   parked receiver now migrates V->T; the sibling proves compute still migrates);
   the END-TO-END residency-follow (no delivery lost under real cross-scheduler
   serving) is proven by the `cluster` + `liveview_deep_wire` acceptance passing
   with the relax active -- those drive real active-mode sockets across schedulers.
2. **(S) DONE 2026-07-01.** Relaxed `holds_scheduler_bound_io`
   (`run_loop/drain.rs`): dropped the inet/udp/ssl arms, kept the port arm; the
   `TrapWaiting` residual pin stays via `Process::is_migratable` (its own unit test
   `is_migratable_pins_system_trap_and_introspect_processes` covers it, and
   `grant_migration` ANDs it in). Full serving acceptance + workspace green.
3. **(M)** the spawn-placement (M6) race: re-measure M6-ON for serving after
   decoupled-delivery (the corrected note attributes the break to the
   forward-on-miss FIFO race that decoupled-delivery closes, NOT a socket sever).
   Re-enable under `DREAM_SPAWN_PLACEMENT` first, then by default if green.
4. **(M)** accept-side distribution: inbound connections all accept on the
   listener's scheduler -- distribute by re-homing the freshly-spawned handler
   (M6, now unblocked) or a multi-acceptor pattern. Measure which moves the curve.
5. **(L, contingent)** true scheduler-agnostic residual ONLY if step 1 surfaces a
   real lost-delivery case the residency filter does not cover. The "deep chunk
   8" work -- the evidence above predicts it is NOT needed.

## Attribution target

App-latency rig at +S{4,32}, throughput-scaling curve, **on the SERVING
(Phoenix/ThousandIsland) workload** specifically -- the one decoupled-delivery
does not move. Per-scheduler run-queue depth/utilization as secondary signal
(are siblings still idle?). Error count must stay 0 across +S1/4/32 (the M6-ON
+S32 run was 32/32 client errors -- that gate must flip to clean).

## Risks

- The relax could be premature if a real scheduler-bound socket case exists the
  corrected analysis missed -- step 1 is the explicit gate before step 2 lands.
- The spawn-placement re-home historically DEADLOCKED pure compute at +S4/+S8 (a
  wakeup-loss livelock distinct from the socket sever) -- must be re-verified
  fixed under decoupled-delivery, not assumed.
- High-N-only bugs: the suite normally pins N=2; needs a periodic +S{8,16,32}
  sweep.

## Dependencies / sequencing

**Strictly after [[scheduler-decoupled-delivery]].** Migrating a connection
handler is only FIFO-safe once delivery is decoupled. Order: decouple delivery ->
confirm residency-follow -> relax the pin -> re-enable placement/steal for
serving -> only if evidence demands, the deep residual.

## Safe/unsafe

No new `unsafe` anticipated -- a policy relaxation (drop pin arms) + verification
+ re-enabling existing M6/steal mechanisms over the existing shared-runtime +
residency-drain architecture. **No ADR 0009 trigger** unless step 5's contingent
deep work introduces a new lock-free reactor primitive (loom-gated, still no
DREAM-side `unsafe`).

> **Roadmap reframe**: the flat-+S root is NOT a missing primitive. R6/M1-M5
> shipped. It is two redistribution mechanisms both OFF (one migration-FIFO
> defect [[scheduler-decoupled-delivery]] closes) plus this over-conservative
> pin. "Deep socket-resource migration / scheduler-agnostic reactor" (chunk 8,
> XL) is largely **already done** by the shared-tokio-runtime + residency-drain
> design. R6 is a co-headline v0.7 program whose long pole is one bounded lane,
> not a multi-quarter reactor rebuild.
