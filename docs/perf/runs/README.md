# Measurement runs

Dated, immutable records of what was measured, on what, and what came out.
A run record is not revised after the fact: a later run gets a new file, so the
history of a number stays readable.

A record is `<slug>-<date>.md` plus any sidecar data files sharing its stem
(`.json`, `.json.zst`). The sidecars are the evidence behind the prose and
belong beside it; a record cited without its data is a number nobody can check.

The method behind these runs is in [`../README.md`](../README.md), current
standing in [`../status.md`](../status.md), and the levers that produced them
in [`../experiments/`](../experiments/README.md).

## Index

### 2026-10

- [Borrowed-entry timer expiry, 2026-10-14](timer-borrowed-entry-2026-10-14.md)

- [Fallible sparse timer-map rebuilding, 2026-10-14](timer-sparse-map-rebuild-2026-10-14.md)

- [Historical timer heap-scan compaction, rejected, 2026-10-14](timer-compaction-scan-2026-10-14.md)

- [Inline trace message eligibility, rejected, 2026-10-14](trace-message-inline-2026-10-14.md)

- [Borrowed trace message eligibility, rejected, 2026-10-14](trace-message-borrowed-2026-10-14.md)

- [Counted trace message-route reservation, rejected, 2026-10-14](trace-message-counted-2026-10-14.md)

- [Validation-only link trace preparation, 2026-10-14](trace-link-clear-2026-10-14.md)

- [Lazy trace call-pattern fallback keys, 2026-10-14](trace-call-pattern-2026-10-14.md)

- [Final exit fanout source ownership, 2026-10-14](gc-final-fanout-2026-10-14.md)

- [Writable append single-pin allocation, 2026-10-14](gc-single-pin-2026-10-14.md)

- [Shared pending cons-child storage, 2026-10-14](etf-cons-shared-2026-10-14.md)

- [Owned ETF magnitude conversion against current code, 2026-10-14](etf-bignum-current-2026-10-14.md)

- [ETF binary buffering against the current terminal, 2026-10-14](etf-binary-current-2026-10-14.md)

- [Selected NIF first-term tree reuse, 2026-10-14](etf-nif-tree-reuse-2026-10-14.md)

- [ETF scalar work removal qualification: 2026-10-14](etf-scalar-accepted-2026-10-14.md)

- [ETF contiguous-buffer handoff: 2026-10-14](etf-buffer-handoff-2026-10-14.md)

- [ETF default segment preservation comparison: 2026-10-14](etf-default-segments-audit-2026-10-14.md)

- [ETF scalar candidate control observations: 2026-10-14](etf-scalar-controls-2026-10-14.md)

- [ETF bounded binary payload buffering: 2026-10-14](etf-binary-buffer-audit-2026-10-14.md)

- [Owned ETF cons storage comparison: 2026-10-14](etf-owned-cons-audit-2026-10-14.md)

- [Owned ETF bignum conversion smoke: 2026-10-14](etf-owned-bignum-audit-2026-10-14.md)

- [ETF scalar audit measurement setup: 2026-10-14](etf-scalar-audit-2026-10-14.md)


### 2026-08

- [What closing the quadratic HAMT walk did to `binary_SUITE`: 2026-08-20](binary-suite-ordered-hamt-walk-2026-08-20.md)
- [Where the binary-parse row's 2.95x went: 2026-08-19](binparse-regression-bisect-2026-08-19.md)
- [The JIT-less comparator for the subsystem, daemon and application rows: 2026-08-19](jit-less-comparator-2026-08-19.md)
- [What a JIT-less DREAM costs, the Slice 5b interval priced: 2026-08-19](jit-less-interval-2026-08-19.md)
- [JIT admission on a compile workload: 2026-08-19](jit-admission-and-invalidation-2026-08-19.md)
- [`compile:forms/2` on an embedded OTP profile: 2026-08-19](erlang-compile-forms-attribution-2026-08-19.md)
- [Safe ArrivalIngress physical choice: 2026-08-11](arrival-ingress-choice-2026-08-11.md)
- [Safe resident-store and run-lease physical choice: 2026-08-11](resident-store-run-lease-choice-2026-08-11.md)
- [Scaled native instruction-front-end attribution: 2026-08-11](scaled-native-front-end-attribution-2026-08-11.md)
- [Scaled explicit code-service attribution: 2026-08-11](scaled-code-service-attribution-2026-08-11.md)
- [Scaled Elixir compiler JIT attribution: 2026-08-11](scaled-elixir-compiler-attribution-2026-08-11.md)
- [Interpreted library code against pinned OTP 29.0.5: 2026-08-10](interpreted-library-code-2026-08-10.md)
- [AOT and JIT binary-parse attribution: 2026-08-01](aot-jit-binparse-attribution-2026-08-01.md)
- [AOT startup and multi-VM baseline: 2026-08-02](aot-multivm-startup-2026-08-02.md)
- [Bit-match native diagnostic certificate: 2026-08-02](bitmatch-native-diagnostic-certificate-2026-08-02.md)
- [Binary-match ownership repair: 2026-08-02](bitmatch-ownership-repair-2026-08-02.md)
- [Bit-match shared-command rejection: 2026-08-02](bitmatch-shared-command-rejection-2026-08-02.md)
- [Counters native boundary and OTP Ready attribution: 2026-08-02](counters-native-boundary-2026-08-02.md)
- [Native cost observation for `binary:encode_hex/1`: 2026-08-02](native-cost-encode-hex-2026-08-02.md)
- [Native cost observation for `erlang:term_to_binary/1`: 2026-08-02](native-cost-term-to-binary-2026-08-02.md)
- [Phoenix fixed-work scheduler observer, 2026-08-02](phoenix-fixed-work-scheduler-observer-2026-08-02.md)
- [Process GC immediate-root filter, 2026-08-02](process-gc-immediate-root-filter-2026-08-02.md)
- [Process GC root composition, 2026-08-02](process-gc-root-composition-2026-08-02.md)
- [Passive socket list and GC observer, 2026-08-02](socket-list-gc-observer-2026-08-02.md)
- [Passive socket list trap adoption, 2026-08-02](socket-list-trap-adoption-2026-08-02.md)
- [v0.8 full performance baseline: 2026-08-02](v0.8-full-baseline-2026-08-02.md)
- [v0.8 pre-AOT performance baseline: 2026-08-01](v0.8-pre-aot-baseline-2026-08-01.md)

### 2026-07

- [Gate-2 A0 checkpoint, versioned dispatch slots: measurement + corpus verdict](a0-dispatch-slot-2026-07-17.md)
- [Admission-generalization corpus sizing (task #31, measure-only)](admission-corpus-sizing-2026-07-10.md)
- [Recursion-admission W3: Y-register tuple ops + swap, 2026-07-11](admission-w3-2026-07-11.md)
- [Recursion-admission W3b: never-returning call-out + is_tuple/test_arity Y-src, 2026-07-11](admission-w3b-2026-07-11.md)
- [Global-allocator experiment: mimalloc / jemalloc vs system glibc, 2026-07-10](allocator-experiment-2026-07-10.md)
- [Generated AOT baseline: 2026-07-30](aot-generated-2026-07-30.md)
- [Matched generated AOT control: 2026-07-30](aot-generated-fallback-2026-07-30.md)
- [Generated AOT workload matrix: 2026-07-30](aot-generated-matrix-2026-07-30.md)
- [Generated AOT workload matrix: 2026-07-31](aot-generated-matrix-2026-07-31.md)
- [OTP boot archive and BootImage closeout: 2026-07-22](boot-image-cold-start-2026-07-22.md)
- [CurrentProcessSlot substrate, 2026-07-09](current-process-slot-2026-07-09.md)
- [Elixir compiler closure ownership, 2026-07-15](elixir-compiler-closure-borrow-2026-07-15.md)
- [Elixir compiler correctness baseline, 2026-07-16](elixir-compiler-correctness-baseline-2026-07-16.md)
- [ETF map-pair ordering parity (task #33): adjudication + byte-match proof](etf-map-order-parity-2026-07-10.md)
- [Eval-path socket stream wedge: root cause + fix (task #48), 2026-07-10](eval-path-wedge-fix-2026-07-10.md)
- [gen_server per-hop machinery: fresh profile + hashing-lever negative, 2026-07-11](genserver-machinery-2026-07-11.md)
- [The jemalloc default decision: 2026-07-11 (ADR 0028 increment 1)](jemalloc-decision-2026-07-11.md)
- [Jiffy encode and decode, measured separately](jiffy-split-2026-07-15.md)
- [JIT fused cold-exit outliner, 2026-07-08](jit-fused-cold-exit-outliner-2026-07-08.md)
- [JIT packed typed continuation rejection, 2026-07-08](jit-packed-continuation-negative-2026-07-08.md)
- [Process receive JIT gate, 2026-07-08](jit-process-receive-loop-gated-2026-07-08.md)
- [JIT store-int fast path A/B, 2026-07-07](jit-store-int-fastpath-2026-07-07.md)
- [JIT Tail-Cycle Cold Rebox, 2026-07-08](jit-tailcycle-cold-rebox-2026-07-08.md)
- [JIT tail-cycle fused loop, 2026-07-07](jit-tailcycle-fused-loop-2026-07-07.md)
- [JIT tail-cycle lattice cache, 2026-07-07](jit-tailcycle-lattice-cache-2026-07-07.md)
- [Message-copy / boxed-term alloc churn on the process rows, 2026-07-10](msgcopy-alloc-2026-07-10.md)
- [Native Rust boundary comparison, 2026-07-15 and 2026-07-16](native-boundary-2026-07-15.md)
- [FAIR native-resume (#25): budget yield without unwinding, 2026-07-10](native-resume-fair-2026-07-10.md)
- [CLI nextest concurrency: 2026-07-31](nextest-cli-concurrency-2026-07-31.md)
- [Process Row Negative Probes, 2026-07-08](process-row-negative-probes-2026-07-08.md)
- [Pending-work defaults cache, 2026-07-16](process-row-pending-work-cache-2026-07-16.md)
- [Production-default cold-start spot: 2026-07-22](production-default-cold-start-spot-2026-07-22.md)
- [Rustler identity-provenance spot review](rustler-identity-provenance-2026-07-28.md)
- [Scheduler Continuation Cache Gates, 2026-07-08](scheduler-continuation-cache-gates-2026-07-08.md)
- [Scheduler Post-Dispatch Slot Join, 2026-07-08](scheduler-post-dispatch-slot-join-2026-07-08.md)
- [Scheduler running slot state, 2026-07-08](scheduler-running-slot-state-2026-07-08.md)
- [Scheduler same-process continuation, 2026-07-08](scheduler-same-process-continuation-2026-07-08.md)
- [Scheduler slot context cache, 2026-07-08](scheduler-slot-context-cache-2026-07-08.md)
- [Scheduler slot local-key retention, 2026-07-16](scheduler-slot-local-key-retention-2026-07-16.md)
- [ssl / inet option parity trio (#49 + #62): 2026-07-11](ssl-option-parity-2026-07-11.md)
- [Subsystem first-baselines: networking / TLS / binary / zlib / ETF / timers / counters, 2026-07-10](subsystem-baselines-2026-07-10.md)
- [Subsystem rebaseline and two v0.8 regressions: 2026-07-17](subsystem-rebaseline-2026-07-17.md)
- [Term-build arena feasibility probes (task #59), 2026-07-11](term-arena-probes-2026-07-11.md)
- [Type-chunk plumbing Step 2: JIT consumers, version-trust gate + IsInteger](type-chunk-step2-2026-07-11.md)
- [v0.7 cut re-baseline + validation: 2026-07-11](v0.7-cut-2026-07-11.md)
- [R1: yield-state continuation-buffer pooling: NEGATIVE result](yield-state-pooling-2026-07-09.md)
- [Zeek perf-ideas triage: 2026-07-02 (full verdict record)](zeek-triage-2026-07-02.md)

### 2026-06

- [Application-latency aggregate application perf gate: run 2026-06-30](app-latency-2026-06-30.md)
