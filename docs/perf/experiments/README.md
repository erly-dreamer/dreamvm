# Experiments

One experiment is one lever is one file: what was changed, what it measured,
and what happened. A parked `perf/<lever>` branch's logbook lives here too, so
a stalled attempt stays findable.

Negative results are the point. An experiment that measured a lever and found
no win is worth more than a missing file, because it stops the next person
re-treading it. Entries are updated in place as a lever progresses rather than
being deleted when it fails.

When a lever's change is not adopted, its verdict also goes in the owning
crate's file under [`../rejected/`](../rejected/README.md), linking back here;
that is where a reader looks first.

[`TEMPLATE.md`](TEMPLATE.md) is the shape for a new entry. Dated measurement
records live in [`../runs/`](../runs/README.md); the method and current
standing are in [`../README.md`](../README.md) and
[`../status.md`](../status.md).

## Index

- [Allocator and arenas](allocator-and-arenas.md)
- [AOT/JIT code-generation comparison](aot-jit-codegen-comparison.md)
- [arc A: non-atomic intra-process boxed refcount (the highest-leverage data-model lever)](arc-a-refcount.md)
- [Offset-sharing byte-aligned sub-binaries](arc-b-refc-binaries.md)
- [Binary BIF borrowed inputs](binary-bif-borrowed-inputs.md)
- [binary u64 bit-field fast path](binary-u64-fastpath.md)
- [Code-lifetime protocol tournament](code-lifetime-tournament.md)
- [Compact-authority retained-state evidence](compact-authority-retained-state.md)
- [Cold-start: kernel boot-to-ready latency](cold-start.md)
- [Current-native statepoint observation](current-native-statepoint-observation.md)
- [Decode packet borrowed parse](decode-packet-borrowed-parse.md)
- [Detached graph observation](detached-graph-observation.md)
- [Interpreter dispatch levers: mostly spent (residual-narrowing only)](dispatch-levers.md)
- [Distribution RTT + io_uring (erly-owned)](dist-io-uring.md)
- [ETS ordered next/prev detach-hoist: measured null](ets-ordered-detach-hoist.md)
- [External manifest lease authority](external-manifest-lease-authority.md)
- [Fragment structural seal evidence plan](term-fragment-structural-seal.md)
- [Unique Fragment lifecycle evidence](term-fragment-unique-lifecycle.md)
- [gravy-jit branch evaluation: one salvage, four discards](gravy-jit-evaluation.md)
- [Interop perf regression net (PG-FAST / PG-DECODE / PG-ENCODE / PG-FULL)](interop-gates.md)
- [Jiffy native JSON path](jiffy-native-json-path.md)
- [JIT admission policy: stop the net-loss on recursion/loop workloads](jit-admission-policy.md)
- [Live JIT deopt re-entry](jit-live-deopt-reentry.md)
- [JIT net-win: the blocker to defaulting `unsafe-jit` ON](jit-net-win.md)
- [General/mutual recursion in the JIT: the deopt-side-table (design)](jit-recursion-deopt.md)
- [JIT S3: inter-function inlining (the dispatch-win keystone)](jit-s3-inter-function-inlining.md)
- [Large-map storage kernel A/B](large-map-storage-kernel.md)
- [JIT S3b: loops + recursion region formation](jit-s3b.md)
- [JIT tail-call cycles (mutual / cyclic TAIL recursion): native lowering](jit-tailcall-cycles.md)
- [Type-specializing JIT experiment](jit-tier2.md)
- [List sort and term-ordering costs](list-sort-and-term-ordering.md)
- [Hot list BIFs](lists-hot-bifs.md)
- [Live pid liveness fast path](live-pid-liveness-fast-path.md)
- [Make the meter trustworthy: app-latency gate methodology](meter-fix.md)
- [NIF native-call ABI: the "native code" half of v0.7](nif-abi.md)
- [Owner-granted scheduler balancing tournament](owner-granted-balancing-tournament.md)
- [Password hashing scheduling and marshalling](password-hashing-dirty-and-marshalling.md)
- [PGO release build: profile-guided optimization erases the JIT carrying cost](pgo-release-build.md)
- [PID-directory and resident-layout tournament](pid-directory-resident-layout-tournament.md)
- [Process BIF context setup](process-bif-context-setup.md)
- [Process-table boxing](process-table-boxing.md)
- [Rand seed virtual process dictionary entry](rand-seed-virtual-pdict.md)
- [Running-register storage tournament](register-storage-tournament.md)
- [Owner/run-transfer lease tournament](run-transfer-lease-tournament.md)
- [Runtime authority observation](runtime-authority-observation.md)
- [Rustler compatibility performance isolation](rustler-performance-isolation.md)
- [Scheduler decoupled-delivery experiment](scheduler-decoupled-delivery.md)
- [Socket-holder pin relaxation: the serving scaler (R6 part 2)](scheduler-socket-pin.md)
- [Scheduler task and process slot join](scheduler-task-process-slot-join.md)
- [Multi-scheduler serving stall](serving-multisched-stall.md)
- [Term address tournament (historical)](term-address-tournament.md)
- [Integrated collector and public-root tournament (historical)](term-collector-root-tournament.md)
- [Fragment ownership and retained-slack tournament (historical)](term-fragment-tournament.md)
- [Term-heap legacy family bridge](term-heap-family-bridge.md)
- [Term-heap kernel build authority](term-heap-kernel-build-authority.md)
- [Term heap word representation proof](term-heap-word-proof.md)
- [Term RegionSet contract and layout proof](term-region-set-layout.md)
- [Term resident mailbox layout tournament](term-resident-mailbox-layout.md)
- [Major collection and density envelope (historical)](term-major-density-envelope.md)
- [Modern socket exit association candidate](inet-socket-exit-associations-2026-10-15.md)
- [Socket exit association component workload](inet-socket-exit-associations-2026-10-15/README.md)
- [Sequence admission workload](lists-seq-admission-2026-10-16.md)
- [Subtraction root-retirement workload](lists-subtract-roots-2026-10-16.md)
- [Large unordered map snapshots](maps-unordered-snapshot-2026-10-15.md)
- [Owning bounded-ingress component](node-substrate-blocking-ingress-2026-10-15.md)
- [Requested process-info collections](process-info-selected-fields-2026-10-16.md)
- [Scheduler child-request drain workloads](sched-child-request-lazy-sender-2026-10-15.md)
- [Noncollecting ETS binding publication under the running scope](sched-ets-binding-root-scope-2026-10-15.md)
- [ETS binding root scope workload](sched-ets-binding-root-scope-2026-10-15/README.md)
- [Owning mailbox-await workload](sched-mailbox-await-borrowed-watch-2026-10-15.md)
- [Term RegionSet owner placement candidates](term-region-set-placement-candidates.md)
- [Term root category seal](term-root-category-seal.md)
- [Classic accept polling zero gate](classic-accept-poll-zero-gate-2026-10-15/README.md)
- [Linked-Port owner-exit progress backoff](port-owner-exit-progress-backoff-2026-10-15/README.md)
