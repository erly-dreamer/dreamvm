# Measurement runs

Selected dated Markdown summaries of what was measured, the relevant settings,
and the result. Use `<slug>-<date>.md` when a maintained document needs a more
detailed explanation than fits beside its claim. Keep replay commands, limits,
and small useful tables; correct errors and remove obsolete or redundant notes.
Git history preserves earlier versions.

Raw session captures, including JSON/JSONL, compressed dumps, logs, profiles,
and host or environment inventories, belong in a working directory outside the
repository while useful. Do not commit sidecars. Review summaries for host
paths, identifiers, and incidental environment details before committing.
Permanent raw receipts are not required to retain a useful finding.

The method behind these runs is in [`../README.md`](../README.md), current
standing in [`../status.md`](../status.md), and the levers that produced them
in [`../experiments/`](../experiments/README.md).

## Index

### Historical

- [Slot-exit reduction: yielding slices, literal moves and re-seat](slot-exit-reduction-design.md)
- [Pre-C1/C3 benchmark baseline summary](pre-c1-c3-baseline-summary.md)
- [Boundary-operation fast paths: compound map queries and remote calls](boundary-op-fast-paths-design.md)

### 2026-11

- [Post-Wave-6 inside-out runtime qualification, 2026-11-22](post-wave6-inside-out-qualification-2026-11-22.md)
- [Time slice at OTP's 4,000 reductions, 2026-11-21](context-reds-4000-2026-11-21.md)
- [Cold-handle custody instruction counts, 2026-11-21](cold-handle-custody-2026-11-21.md)
- [NIF sends in signal order, hot BIF path cost, 2026-11-21](nif-send-order-2026-11-21.md)
- [Per-scheduler X register file, 2026-11-20](x-register-window-2026-11-20.md)
- [Wave 5 `dreamvm-core` runtime qualification, 2026-11-19](wave5-core-qualification-2026-11-19.md)
- [Integrated structural recovery qualification, 2026-11-18](structural-recovery-qualification-2026-11-18.md)
- [Collector workspace comparison, 2026-11-14](gc-workspace-comparison-2026-11-14.md)
- [Compact interpreter comparison, 2026-11-13](compact-interpreter-comparison-2026-11-13.md)
- [Permanent call-link comparison, 2026-11-13](permanent-call-links-comparison-2026-11-13.md)

- [Inline scalar storage comparison, 2026-11-12](inline-scalars-comparison-2026-11-12.md)
- [Young construction comparison, 2026-11-12](young-construction-comparison-2026-11-12.md)
- [Young-cursor ETF and split screen, 2026-11-11](young-cursor-etf-screen-2026-11-11.md)
- [Native wake and fitting local sends, 2026-11-11](native-wake-and-fitting-send-2026-11-11.md)
- [Three-way structural forensic attribution, 2026-11-09](three-way-forensic-attribution-2026-11-09.md)

### 2026-10

- [Live pending-work policy, 2026-10-30](live-pending-policy-2026-10-30.md)
- [Scoped scalar binary matching, 2026-10-30](scalar-binary-match-2026-10-30.md)

- [Canonical instruction results, 2026-10-29](canonical-results-2026-10-29.md)

- [Direct current-process ownership, 2026-10-29](direct-current-ownership-2026-10-29.md)

- [Streaming non-string lists, 2026-10-29](streaming-lists-2026-10-29.md)

- [Cold map holders, 2026-10-29](cold-map-holders-2026-10-29.md)

- [Scoped native transaction candidate, 2026-10-28](scoped-transaction-2026-10-28.md)

- [Direct Process BIF read loan rejected, 2026-10-28](process-bif-loan-2026-10-28.md)

- [Completed scheduler results, 2026-10-28](completed-slot-results-2026-10-28.md)

- [Empty materialization seat, 2026-10-28](empty-materialization-2026-10-28.md)

- [Selected-send cost and qualification, 2026-10-28](selected-send-copy-2026-10-28.md)

- [Young-only collection control, 2026-10-27](young-only-collection-2026-10-27.md)

- [Cold detach operation storage, 2026-10-27](cold-detach-operation-core-2026-10-27.md)

- [Historical runtime CPU comparison and focused ETF admission, 2026-10-27](runtime-cost-refresh-2026-10-27.md)

- [Bound native child bodies and historical external calls, 2026-10-25](native-child-body-2026-10-25.md)

- [Reader-bound BIF forwarding and historical append, 2026-10-24](reader-bound-forwarding-2026-10-24.md)

- [Integrated CPU basket and matched progress, 2026-10-24](runtime-cost-refresh-2026-10-24.md)

- [Selected runtime costs and pre-batch progress, 2026-10-23](runtime-cost-refresh-2026-10-23.md)

- [Incremental map iterator selected, 2026-10-22](map-next-union-2026-10-22.md)

- [Literal-origin import lookup selected, 2026-10-22](literal-origin-import-2026-10-22.md)

- [Published runtime basket against pre-C1/C3, 2026-10-22](runtime-basket-refresh-2026-10-22.md)

- [Bounded native machine-child default selected, 2026-10-22](native-machine-child-default-2026-10-22.md)
- [Construction and subtraction root order accepted, 2026-10-22](root-order-consumers-2026-10-22.md)
- [Broad native machine-child transport rejected, 2026-10-22](native-machine-child-transport-2026-10-22.md)
- [Printer root-order cut accepted, 2026-10-21](printer-root-order-2026-10-21.md)
- [Hybrid schedule merge rejected, 2026-10-21](hybrid-schedule-merge-2026-10-21.md)

- [Checked inline snapshot Association tail, 2026-10-21](snapshot-association-tail-2026-10-21.md)
- [Safe RegionSet physical owner, 2026-10-21](safe-region-owner-2026-10-21.md)
- [Qualified Binary value preflight, 2026-10-21](point-binary-validation-2026-10-21.md)
- [Owned-input grouping indexes rejected, 2026-10-21](owned-input-grouping-2026-10-21.md)
- [Native parent storage, 2026-10-21](native-parent-storage-2026-10-21.md)
- [Retained map-key census stamps, 2026-10-21](map-census-stamps-2026-10-21.md)
- [Literal-origin sealing selection, 2026-10-21](literal-origin-sealing-2026-10-21.md)
- [Inline one-value map match metadata, 2026-10-21](inline-map-match-2026-10-21.md)
- [Bounded Fragment head memo, 2026-10-21](fragment-head-memo-2026-10-21.md)
- [Receiver forest retained schedule totals, 2026-10-21](fragment-forest-totals-2026-10-21.md)
- [Collection lease census receipts, 2026-10-21](collection-lease-census-2026-10-21.md)
- [Structural runtime batch, 2026-10-20](structural-runtime-batch-2026-10-20.md)
- [Resident binary reader, 2026-10-20](resident-binary-reader-2026-10-20.md)
- [Ready native external calls, 2026-10-20](native-ready-calls-2026-10-20.md)
- [Scoped published-source opening, 2026-10-20](local-published-opener-2026-10-20.md)
- [Custody and Dispatcher effects, 2026-10-20](custody-and-dispatcher-effects-2026-10-20.md)
- [Shifted-byte binary copying, 2026-10-20](binary-copy-shifted-2026-10-20.md)
- [Slot-scoped storage access, 2026-10-19](slot-scoped-storage-2026-10-19.md)
- [Single-copy message delivery, 2026-10-19](single-copy-message-delivery-2026-10-19.md)
- [PG member-list tail cursor, 2026-10-19](pg-member-list-tail-cursor-2026-10-19.md)
- [Inbound monitor reference index, 2026-10-19](inbound-monitor-reference-index-2026-10-19.md)
- [Yielding BIF slices continue in the open slot, 2026-10-18](yielding-slice-slot-2026-10-18.md)
- [Structural attribution against the historical default, 2026-10-18](structural-attribution-2026-10-18.md)
- [Remote call cache and plain-site shortcuts, 2026-10-18](remote-call-cache-2026-10-18.md)
- [PID route lookups per lease cycle, 2026-10-18](re-seat-route-lookups-2026-10-18.md)
- [Literal operand move without leaving the instruction, 2026-10-18](literal-operand-move-2026-10-18.md)
- [Inline map queries and compound exact equality, 2026-10-18](inline-map-query-2026-10-18.md)
- [term_to_binary / binary_to_term reduction parity, 2026-10-18](etf-reduction-parity-2026-10-18.md)
- [Per-instruction large copies and X-register clearing, 2026-10-18](dispatch-copies-and-x-register-clearing-2026-10-18.md)
- [Compile throughput and per-operation costs, 2026-10-18](compile-throughput-operation-costs-2026-10-18.md)
- [Empty trace-retirement hint rejected, 2026-10-15](trace-retirement-empty-2026-10-15.md)
- [Ordinary scheduler finalizer guard qualification, 2026-10-15](sched-resource-finalizer-production-2026-10-15.md)
- [Scheduler finalizer pending guard qualification, 2026-10-15](sched-resource-finalizer-gate-2026-10-15.md)
- [Relationship-trace read qualification, 2026-10-15](sched-relationship-trace-read-2026-10-15.md)
- [Unconditional pending FIFO deque comparison, 2026-10-15](sched-pending-fifo-unconditional-2026-10-15.md)
- [Scheduler OS-signal empty-drain guard, 2026-10-15](sched-os-signal-gate-2026-10-15.md)
- [Borrowed mailbox-await watch classification, 2026-10-15](sched-mailbox-await-borrowed-watch-2026-10-15.md)
- [Scheduler host-sender capture qualification, 2026-10-15](sched-host-op-capture-2026-10-15.md)
- [Conditional GC-monitor heap capture: rejected peers, 2026-10-15](sched-heap-monitor-2026-10-15.md)
- [ETS match-binding publication without an unused root census, 2026-10-15](sched-ets-binding-root-scope-2026-10-15.md)
- [Lazy scheduler child-request cleanup sender, 2026-10-15](sched-child-request-lazy-sender-2026-10-15.md)
- [Skip empty autoload retry work, 2026-10-15](sched-autoload-retry-2026-10-15.md)
- [Alias reply selected production qualification, 2026-10-15](sched-alias-reply-production-2026-10-15.md)
- [Alias reply unconditional keyed lookup, 2026-10-15](sched-alias-reply-keyed-2026-10-15.md)
- [Alias reply first-entry-preserving keyed lookup, 2026-10-15](sched-alias-reply-first-entry-2026-10-15.md)
- [Integrated authored CPU screen, 2026-10-15](runtime-expanded-basket-2026-10-15.md)
- [Reply-fence ownership transfer, 2026-10-15](resources-reply-fence-2026-10-15.md)
- [Port profile journal hint qualification, 2026-10-15](resources-port-profile-qualification-2026-10-15.md)
- [Native recipe protocol atom reuse — 2026-10-15](resources-native-recipe-atoms-2026-10-15.md)
- [Native inbox unmatched scans and partition controls, 2026-10-15](resources-native-inbox-partition-2026-10-15.md)
- [Native resource final-release monitor cleanup, 2026-10-15](resources-native-drop-2026-10-15.md)
- [Ordered native-resource monitor cohort cleanup, 2026-10-15](resources-monitor-cohort-2026-10-15.md)
- [HTTP field scratch storage — 2026-10-15](resources-http-fields-2026-10-15.md)
- [Channel prefix rejection and count-race fix, 2026-10-15](resources-channel-head-rejection-2026-10-15.md)
- [Classic accept zero gate: current-runtime comparison, 2026-10-15](port-classic-accept-zero-gate-2026-10-15.md)
- [Parked bounded-ingress waiting, 2026-10-15](node-substrate-blocking-ingress-2026-10-15.md)
- [Retained native gen_server activation rejected, 2026-10-15](native-retained-gen-server-2026-10-15.md)
- [Native population scaling blocker, 2026-10-15](native-population-scaling-2026-10-15.md)
- [Keyed native population diagnostic, 2026-10-15](native-population-keyed-2026-10-15.md)
- [Native owner service completes 10K, 2026-10-15](native-owner-service-population-2026-10-15.md)
- [Rust and mixed populations complete 100K, 2026-10-15](native-owner-service-integrated-population-2026-10-15.md)
- [Native host signal selection and bounded population, 2026-10-15](native-host-signal-selection-2026-10-15.md)
- [Atom-guard admission rejected, 2026-10-15](native-atom-guard-rejection-2026-10-15.md)
- [Large unordered map snapshot schedule removal, 2026-10-15](maps-unordered-snapshot-2026-10-15.md)
- [Reuse a current-loan semantic stamp, 2026-10-15](lexical-semantic-local-stamp-2026-10-15.md)
- [Gen_server retained-work attribution, 2026-10-15](genserver-attribution-2026-10-15.md)
- [Stop disproved ETF string projections, 2026-10-15](etf-list-string-projection-2026-10-15.md)
- [Caller/native integration basket screen, 2026-10-15](caller-native-basket-screen-2026-10-15.md)
- [Reuse binary operations, 2026-10-15](binary-operation-reuse-2026-10-15.md)
- [prim_buffer owned chunks, 2026-10-15](bif-prim-buffer-owned-chunks-2026-10-15.md)
- [Validation-only link trace preparation, 2026-10-14](trace-link-clear-2026-10-14.md)
- [Lazy call-pattern fallback keys, 2026-10-14](trace-call-pattern-2026-10-14.md)
- [Fallible sparse timer-map rebuilding, 2026-10-14](timer-sparse-map-rebuild-2026-10-14.md)
- [Published offset and frozen clock reads, 2026-10-14](timer-scoped-offset-2026-10-14.md)
- [Native VM clock reader and writer qualification: 2026-10-14](timer-native-clock-2026-10-14.md)
- [Linux clock owner and proposal layout, 2026-10-14](timer-linux-drift-layout-2026-10-14.md)
- [Borrowed-entry timer expiry, 2026-10-14](timer-borrowed-entry-2026-10-14.md)
- [Scalar comparison preparation in persistent-term operations, 2026-10-14](scalar-root-preparation-2026-10-14.md)
- [Runtime delivery: same-pid costs and historical screen, 2026-10-14](runtime-delivery-screen-2026-10-14.md)
- [Rooted semantic pairs: complete ETF comparison, 2026-10-14](rooted-semantic-slices-2026-10-14.md)
- [Port profile journal hint rejections, 2026-10-14](resources-port-profile-hints-2026-10-14.md)
- [Lifecycle wake epilogue qualification, 2026-10-14](resources-lifecycle-wake-2026-10-14.md)
- [Normalized binary copy through UDP sendmmsg, 2026-10-14](normalized-binary-copy-2026-10-14.md)
- [Native Fibonacci logical-work attribution, 2026-10-14](native-fib-attribution-2026-10-14.md)
- [Writable append single-pin allocation, 2026-10-14](gc-single-pin-2026-10-14.md)
- [Final exit fanout source ownership, 2026-10-14](gc-final-fanout-2026-10-14.md)
- [ETF scalar candidate control observations, 2026-10-14](etf-scalar-controls-2026-10-14.md)
- [ETF scalar audit measurement setup, 2026-10-14](etf-scalar-audit-2026-10-14.md)
- [ETF scalar work removal qualification, 2026-10-14](etf-scalar-accepted-2026-10-14.md)
- [Owned ETF bignum conversion smoke, 2026-10-14](etf-owned-bignum-audit-2026-10-14.md)
- [Selected NIF first-term tree reuse, 2026-10-14](etf-nif-tree-reuse-2026-10-14.md)
- [ETF default segment preservation comparison, 2026-10-14](etf-default-segments-audit-2026-10-14.md)
- [Shared pending cons-child storage, 2026-10-14](etf-cons-shared-2026-10-14.md)
- [ETF contiguous-buffer handoff, 2026-10-14](etf-buffer-handoff-2026-10-14.md)
- [ETF binary buffering against the current terminal, 2026-10-14](etf-binary-current-2026-10-14.md)
- [ETF bounded binary payload buffering, 2026-10-14](etf-binary-buffer-audit-2026-10-14.md)
- [Owned ETF magnitude conversion against current code, 2026-10-14](etf-bignum-current-2026-10-14.md)
- [Compiler construction refusals, 2026-10-14](compiler-construction-census-2026-10-14.md)
- [Cold-slot headroom in a compiler rebuild, 2026-10-14](cold-slot-headroom-compiler-2026-10-14.md)
- [Bulk HAMT evidence gating: module activation control, 2026-10-14](bulk-hamt-evidence-gating-2026-10-14.md)
- [Synchronous append experiment: 2026-10-11](luna-synchronous-append-2026-10-11.md)
- [Ordinary allocation-provider density qualification, 2026-10-09](c1-origin-density-2026-10-09.md)
- [Allocation-origin installation CPU qualification, 2026-10-09](allocation-origin-cpu-2026-10-09.md)
- [Optimized compiler and locker diagnosis (2026-10-08)](c1-optimized-compiler-and-locker-2026-10-08.md)
- [Port owner-exit density evidence (2026-10-07)](c1-owner-exit-density-2026-10-07.md)
- [Inline module-loading leaf profile (2026-10-07)](c1-inline-leaf-profile-2026-10-07.md)
- [Current idle-process density evidence (2026-10-07)](c1-idle-process-density-2026-10-07.md)
- [C1 authority density evidence (2026-10-07)](c1-authority-density-2026-10-07.md)
- [Current idle-process density evidence (2026-10-06)](c1-idle-process-density-2026-10-06.md)
- [Cold transaction owner density diagnostic, 2026-10-05](c1-cold-call-trace-density-2026-10-05.md)

### 2026-08

- [What closing the quadratic HAMT walk did to `binary_SUITE`, 2026-08-20](binary-suite-ordered-hamt-walk-2026-08-20.md)
- [What a JIT-less DREAM costs: the Slice 5b interval priced, 2026-08-19](jit-less-interval-2026-08-19.md)
- [The JIT-less comparator, extended to the subsystem, daemon and application rows, 2026-08-19](jit-less-comparator-2026-08-19.md)
- [Recalibrating the JIT slot-demotion heuristic, 2026-08-19](jit-demotion-recalibration-2026-08-19.md)
- [JIT admission on a compile workload: the threshold is not the defect, 2026-08-19](jit-admission-and-invalidation-2026-08-19.md)
- [`compile:forms/2` on an embedded OTP profile against pinned OTP 29.0.5, 2026-08-19](erlang-compile-forms-attribution-2026-08-19.md)
- [Where the binary-parse row's 2.95x went, 2026-08-19](binparse-regression-bisect-2026-08-19.md)
- [Scaled compiler map-update attribution, 2026-08-11](scaled-map-update-attribution-2026-08-11.md)
- [Scaled Elixir compiler JIT attribution, 2026-08-11](scaled-elixir-compiler-attribution-2026-08-11.md)
- [Scaled explicit code-service attribution, 2026-08-11](scaled-code-service-attribution-2026-08-11.md)
- [BIF registry and IR name-resolution frontier audit, 2026-08-11](bif-ir-resolution-frontier-2026-08-11.md)
- [Interpreted library code against pinned OTP 29.0.5, 2026-08-10](interpreted-library-code-2026-08-10.md)
- [Native text production-envelope evidence, 2026-08-09](native-text-production-envelope-2026-08-09.md)
- [v0.8 full performance baseline: 2026-08-02](v0.8-full-baseline-2026-08-02.md)
- [Passive socket list trap adoption, 2026-08-02](socket-list-trap-adoption-2026-08-02.md)
- [Passive socket list and GC observer, 2026-08-02](socket-list-gc-observer-2026-08-02.md)
- [Process GC root composition, 2026-08-02](process-gc-root-composition-2026-08-02.md)
- [Process GC immediate-root filter, 2026-08-02](process-gc-immediate-root-filter-2026-08-02.md)
- [Phoenix fixed-work scheduler observer, 2026-08-02](phoenix-fixed-work-scheduler-observer-2026-08-02.md)
- [Native cost observation for `erlang:term_to_binary/1`: 2026-08-02](native-cost-term-to-binary-2026-08-02.md)
- [Native cost observation for `binary:encode_hex/1`: 2026-08-02](native-cost-encode-hex-2026-08-02.md)
- [Counters native boundary and OTP Ready attribution: 2026-08-02](counters-native-boundary-2026-08-02.md)
- [Bit-match shared-command rejection: 2026-08-02](bitmatch-shared-command-rejection-2026-08-02.md)
- [Binary-match ownership repair: 2026-08-02](bitmatch-ownership-repair-2026-08-02.md)
- [Bit-match native diagnostic certificate: 2026-08-02](bitmatch-native-diagnostic-certificate-2026-08-02.md)
- [AOT startup and multi-VM baseline: 2026-08-02](aot-multivm-startup-2026-08-02.md)
- [v0.8 pre-AOT performance baseline: 2026-08-01](v0.8-pre-aot-baseline-2026-08-01.md)
- [AOT and JIT binary-parse attribution: 2026-08-01](aot-jit-binparse-attribution-2026-08-01.md)

### 2026-07

- [CLI nextest concurrency: 2026-07-31](nextest-cli-concurrency-2026-07-31.md)
- [Generated AOT workload matrix: 2026-07-31](aot-generated-matrix-2026-07-31.md)
- [Generated AOT workload matrix: 2026-07-30](aot-generated-matrix-2026-07-30.md)
- [Matched generated AOT control: 2026-07-30](aot-generated-fallback-2026-07-30.md)
- [Generated AOT baseline: 2026-07-30](aot-generated-2026-07-30.md)
- [Rustler identity-provenance spot review, 2026-07-28](rustler-identity-provenance-2026-07-28.md)
- [Production-default cold-start spot: 2026-07-22](production-default-cold-start-spot-2026-07-22.md)
- [OTP boot archive and BootImage closeout: 2026-07-22](boot-image-cold-start-2026-07-22.md)
- [Subsystem rebaseline and two v0.8 regressions: 2026-07-17](subsystem-rebaseline-2026-07-17.md)
- [Gate-2 A0 checkpoint, versioned dispatch slots: measurement + corpus verdict, 2026-07-17](a0-dispatch-slot-2026-07-17.md)
- [Elixir compiler correctness baseline, 2026-07-16](elixir-compiler-correctness-baseline-2026-07-16.md)
- [Native Rust boundary comparison, 2026-07-15 and 2026-07-16](native-boundary-2026-07-15.md)
- [Jiffy encode and decode, measured separately, 2026-07-15](jiffy-split-2026-07-15.md)
- [Elixir compiler closure ownership, 2026-07-15](elixir-compiler-closure-borrow-2026-07-15.md)
- [v0.7 cut re-baseline + validation: 2026-07-11](v0.7-cut-2026-07-11.md)
- [Term-build arena feasibility probes (task #59), 2026-07-11](term-arena-probes-2026-07-11.md)
- [ssl / inet option parity trio (#49 + #62): 2026-07-11](ssl-option-parity-2026-07-11.md)
- [The jemalloc default decision: 2026-07-11 (ADR 0028 increment 1)](jemalloc-decision-2026-07-11.md)
- [gen_server per-hop machinery: fresh profile + hashing-lever negative, 2026-07-11](genserver-machinery-2026-07-11.md)
- [Recursion-admission W3b: never-returning call-out + is_tuple/test_arity Y-src, 2026-07-11](admission-w3b-2026-07-11.md)
- [Recursion-admission W3: Y-register tuple ops + swap, 2026-07-11](admission-w3-2026-07-11.md)
- [Subsystem first-baselines: networking / TLS / binary / zlib / ETF / timers / counters, 2026-07-10](subsystem-baselines-2026-07-10.md)
- [FAIR native-resume (#25): budget yield without unwinding, 2026-07-10](native-resume-fair-2026-07-10.md)
- [Message-copy / boxed-term alloc churn on the process rows, 2026-07-10](msgcopy-alloc-2026-07-10.md)
- [Eval-path socket stream wedge: root cause + fix (task #48), 2026-07-10](eval-path-wedge-fix-2026-07-10.md)
- [ETF map-pair ordering parity (task #33): adjudication + byte-match proof, 2026-07-10](etf-map-order-parity-2026-07-10.md)
- [Global-allocator experiment: mimalloc / jemalloc vs system glibc, 2026-07-10](allocator-experiment-2026-07-10.md)
- [Admission-generalization corpus sizing (task #31, measure-only), 2026-07-10](admission-corpus-sizing-2026-07-10.md)
- [CurrentProcessSlot substrate, 2026-07-09](current-process-slot-2026-07-09.md)
- [Process Row Negative Probes, 2026-07-08](process-row-negative-probes-2026-07-08.md)
- [Process receive JIT gate, 2026-07-08](jit-process-receive-loop-gated-2026-07-08.md)
- [JIT packed typed continuation rejection, 2026-07-08](jit-packed-continuation-negative-2026-07-08.md)
- [JIT fused cold-exit outliner, 2026-07-08](jit-fused-cold-exit-outliner-2026-07-08.md)

### 2026-06

- [Application-latency aggregate application perf gate: run 2026-06-30](app-latency-2026-06-30.md)
