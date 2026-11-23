# Architecture Decision Records

DREAM's architectural decisions. Numbered, dated, with a status.
Decisions record the current judgment and its evidence. Reopen them when
consumers or measurements undermine their assumptions. A concise amendment
keeps the current direction clear while preserving useful prior reasoning.

## Index

- [0001: Layered architecture, enforced](0001-layered-architecture.md)
- [0002: Sans-io where applicable](0002-sans-io-where-applicable.md)
- [0003: BIF macro discipline](0003-bif-macro-discipline.md)
- [0004: Identity types live once](0004-identity-types-live-once.md)
- [0005: Per-crate scope docs](0005-per-crate-scope-docs.md)
- [0006: The `dreamvm-` prefix](0006-dreamvm-prefix.md)
- [0007: Versioning and 1.0 stability](0007-versioning-and-stability.md)
- [0008: Differential testing and committed oracles](0008-differential-testing.md)
- [0009: Feature-gated unsafe performance paths](0009-feature-gated-unsafe-performance.md) (accepted; historical canonical representation and evidence-kernel exceptions amended by 0013, 0024, 0046, and 0049; Term kernels retired, ordinary algorithmic unsafe rule unchanged)
- [0010: Runtime module loading from an on-disk code path](0010-runtime-code-path.md)
- [0011: Dual application-controller (OTP-faithful default + Rust-native alternative)](0011-dual-application-controller.md) (superseded by 0012)
- [0012: Sunset the Rust-native application controller; OTP-AC is canonical](0012-rust-ac-sunset.md)
- [0013: Narrow `Term` representation (tagged immediate word)](0013-narrow-term-representation.md) (accepted; amended by 0040, 0041, 0046, and 0049, which originally selects the now-retired coallocated B5 foundation and completes the owning-value holder cut in 5b)
- [0014: Multi-scheduler runtime (N dedicated scheduler threads over a shared `Arc<Environment>`)](0014-multi-scheduler-runtime.md) (accepted; process authority amended by 0043)
- [0015: NodeSubstrate over ProcessTable (the in-process erly-host seam)](0015-node-substrate-over-process-table.md) (accepted)
- [0016: BEAM observability surface (scope + commitment)](0016-beam-observability-surface.md) (accepted)
- [0017: JIT Tier 2 scope (go/no-go for v0.6; DEFER, substrate-first)](0017-jit-tier2-scope.md) (accepted; amended by 0018, bar-reframed by 0019)
- [0018: JIT Tier 2 trigger re-evaluation after the dispatch-arc audits](0018-jit-tier2-trigger-re-evaluation.md) (accepted; further adjudicated by 0019)
- [0019: Gate-2 perf-bar reframe: per-class floor + application-aggregate gate](0019-gate2-bar-reframe-and-phase05-gate.md) (accepted; milestone arc + latency bar in 0020)
- [0020: Milestone arc v0.6 -> v0.9 + the v0.6 perf bar as perceptible-latency](0020-milestone-arc-v06-to-v09-and-latency-bar.md) (accepted; extends 0019)
- [0021: Necessary-FFI unsafe carve-out (distinct from ADR-0009 perf-unsafe)](0021-necessary-ffi-unsafe-carve-out.md) (accepted; relates to 0009)
- [0022: Decouple message delivery from scheduler placement](0022-decouple-delivery-from-scheduler-placement.md) (landed; root-cause correction recorded; global producer requirement amended by 0043)
- [0023: v0.7 performance goal: parity-or-best-safe-Rust (drop the 1.5x ceiling)](0023-v07-performance-goal.md) (accepted; supersedes the v0.6 1.5x bar of 0019/0020)
- [0024: `unsafe-jit` is DEFAULT-ON in the shipped binary](0024-unsafe-jit-default-on.md) (accepted; current default-on evidence applies only to pre-5b `LegacyOwningAbi12`; 0049 ends that era with interpreter-only execution, and 0050 requires a fresh default-off product after C1, completed C3, and minimum C5)
- [0025: Rust-native NIF boundary as the spine; no general C `erl_nif` ABI](0025-rust-native-nif-boundary.md) (accepted; the NIF-0 decision: curated shim trigger-gated as a future ADR)
- [0026: Optional C (OpenSSL) crypto backend for the exotic-parity tail](0026-optional-c-crypto-backend.md) (accepted; DREAM's first C dependency: default-off `c-openssl` feature, pure-Rust-first, additive-only; relates to 0009/0021/0025)
- [0027: Optional C (libpcre2) regex backend for the PCRE2-exotic `re` tail](0027-optional-c-pcre2-regex-backend.md) (accepted; the second curated C backend, default-off `c-pcre2` feature, pure-Rust-first, additive-only; relates to 0026/0009/0021/0008/0025)
- [0028: Pool boxed-term allocations before changing their representation](0028-term-build-arena.md) (accepted; narrowed by 0041 so the allocator choice remains while the structural deferral no longer governs)
- [0029: The v0.8 Rust<->BEAM interop architecture](0029-rust-interop-architecture.md) (accepted; execution-context decision amended 2026-07-13 so `Env` is the non-suspending BIF context and `Fiber` is the resumable author API; ordinary live-process import endpoint amended by 0045 while explicit isolated eval remains; ratifies the design law, process homes + two-home rule, borrow law, messaging/imports/lifecycle/naming/trust; design home `docs/rust-interop/`; four companion ADRs cut with their increments)
- [0030: Exit-interrupt narrowing (poll-once-before-abandon)](0030-exit-interrupt-narrowing.md) (accepted; a completed trap operation keeps its result or exception, while a still-pending operation uses the documented `{error, closed}` abandon)
- [0031: Native selective receive (`AwaitMailbox`)](0031-native-selective-receive.md) (accepted; reference-shaped selective receive is process state rather than a boxed future)
- [0032: Native assembly + trust (`dreamvm build`)](0032-native-assembly-and-trust.md) (accepted, implemented with increment E1; companion ADR 4 of ADR 0029; the `dream.build.toml` manifest + thin `dreamvm build` generator, the manifest split from runtime `dream.toml [native] verified_against`, `panic = "abort"` refusal, the `dreamvm:build_info/0` manifest+lockfile hash stamp, and the honest v1 supply-chain posture: explicit-top-level-only trust, prebuilt-flavor matrix with the never-optional force-build escape hatch, attestation post-1.0; design home `docs/reference/rust-sdk/assembly.md`)
- [0033: The fiber tier: one audited `unsafe impl Send` + the fiber park arms](0033-fiber-tier-unsafe-send-and-park-arms.md) (accepted, implemented with increments D3.1-D3.4; the FiberFuture-in-the-shipped-trap-slot decision over a non-Send side table, sound under R5-pinned polls + home-thread drops with debug thread-stamps; the ambient per-poll resume channel; the take-first RecvAny park arm as a substrate delta BESIDE ADR 0031's ref-scan; exit semantics riding bytecode via the synthetic bootstrap entry; design home `docs/reference/rust-sdk/process-homes.md` Home 2 + `03-env-and-suspend.md`)
- [0034: Scheduler-owned code-load transactions](0034-scheduler-owned-code-load-transactions.md) (accepted; the module-miss path now uses one VM-wide flight, token-bound staged candidates, ordinary scheduled `on_load`, parked callers, and atomic code-server/dispatch publication; 0042 selects the later committed-generation seal and one-shot native binding open)
- [0035: Pluggable distribution transport (in-memory + byte-level faults)](0035-pluggable-distribution-transport.md) (proposed; testing-experience pillar 2 slice 3: new `DistTransport` arm vs generic erly connection over `AsyncRead + AsyncWrite`; recommends the generic, erly-first; awaiting the API-contract / cross-repo call)
- [0036: Capability-gated BIF presence (the BifTable capability axis)](0036-biftable-capability-axis.md) (accepted, implementation retired with the former scheduler; `capability = "<tag>"` on `#[bif]` defaulting `None`, `BifTable::with_capabilities` admits enabled per-pillar tags (clock/cluster/fault/doubles), one construction-time capability set drives both module presence and effect install; makes the `dreamvm_test` veneer absent-not-disabled on production; foundation-surface but additive/default-off/reversible)
- [0037: The `dream_extensions` capability (default-off, OTP-faithful default VM)](0037-dream-extensions-capability.md) (accepted, implementation retired: the flag and the generic `aes_ofb` alias were deleted, and a revival would be a construction-time `VmConfig` opt-in; extends 0036's axis with a second consumer: one default-off construction-time tag gating every BEAM-visible surface that diverges-from-or-exceeds the pinned OTP, so a default VM is OTP-faithful for pure-BEAM code and divergence requires explicit opt-in; effect gate is the `VmSettings::dream_extensions` runtime flag; first consumer moves the generic `aes_ofb` cipher alias behind it, differential-proven against OTP 29.0.1)
- [0038: AOT native ABI and static artifact contract](0038-aot-native-abi-and-artifacts.md) (accepted; amended by 0042 for exact closed-product equality, by 0044 for independently owned text, and by 0050 so later AOT may use only the default-off product selected after C1, completed C3, and minimum C5 through the VM-local binding service rather than a linked legacy entry)
- [0039: Canonical pre-lowered boot images](0039-canonical-pre-lowered-boot-image.md) (retired 2026-11-21: activation regressed startup, the `CoreVm` cutover removed the producer, and the envelope crate, bundle attachment and diagnostic switch are deleted)
- [0040: Internal and external identity provenance](0040-internal-external-identity-provenance.md) (accepted; amends 0004 and 0013's pid/port/reference representation assumptions and establishes the VM-domain contract for local minting, routing, ETF, distribution, Rustler, and cross-VM ingress)
- [0041: Separate execution words from term ownership](0041-separate-execution-words-from-term-ownership.md) (accepted; amends 0013, narrows 0028, and is amended by 0046 and 0049; freezes the term/heap/Fragment schema set, requires Copy/no-drop execution storage from the first production constructor, retains one safe physical RegionSet after retirement of the original coallocated B5 kernel)
- [0042: Native execution products and generation bindings](0042-native-execution-products-and-generation-bindings.md) (accepted; amends 0024, 0034, and 0038 and is amended by 0044 and 0050; records current `LegacyOwningAbi12`, its rejection-only post-5b era, and the separate product selection required after C1, completed C3, and minimum C5, while separating source, text, code-server generation, service binding, and activation lease identity)
- [0043: Join PID admission, resident, and transfer authority](0043-join-pid-admission-resident-and-transfer-authority.md) (accepted; amends 0014 and 0022; clarified by 0045 and 0051 and governed during production replacement by 0048; closes generation-stamped admission, typed host-child and query authority, stable arrival, boxed resident, queue-consuming run lease, sender-target ordering, pinned final-thread terminalization, wake, close, and consuming owner-granted transfer without claiming production adoption)
- [0044: Per-artifact native text ownership](0044-per-artifact-native-text-ownership.md) (accepted; amends 0024, 0038, and 0042 and is amended by 0050; selects the safe `ObjectModule` loader, by-value `TextArtifact` maps, exact mapping ledger and P1-P4 order, while 0050 permits unreachable store and directory proofs earlier but opens production only after C1, completed C3, and minimum C5 without taking code-server generation, module/literal, or activation-lease ownership)
- [0045: Rust and BEAM execution share one process](0045-rust-and-beam-execution-share-one-process.md) (accepted; amends 0029's ordinary import endpoint and clarifies 0043's resident kinds; production replacement follows 0048; selects same-pid MFA and fun apply under one resident, mailbox, lifecycle, parked native-parent attachment, and execution owner while retaining explicit isolated eval and real process calls)
- [0046: RegionSet storage evidence kernel](0046-region-set-storage-evidence-kernel.md) (superseded by 0049; repository history retains its comparison evidence, while 0049 records the original B5 selection and the rejected source, feature, selector, and tournament scaffolding are deleted)
- [0047: Forward the curated C backends from the CLI](0047-cli-c-backend-forwarding.md) (accepted; forwards ADR 0026's `c-openssl` and ADR 0027's `c-pcre2` to the shipped executable as default-off `c-openssl`/`c-pcre2`/`c-backends`, leaving the pure-Rust default posture unchanged and declining a "full parity" name the features do not earn)
- [0048: Cut runtime authorities over directly](0048-direct-runtime-authority-cutovers.md) (accepted; amended by 0051 to prioritize production cuts over reversible policy and constrain new tournaments)
- [0049: Coallocate the production RegionSet](0049-coallocate-the-production-region-set.md) (accepted; supersedes 0046 and amends 0009, 0013, 0024, and 0041; records the retired coallocated B5 selection and current safe owner, closes every reachable durable holder and generic `OffHeapTerm` path in heap-copy-only 5b, and keeps attachment for a separate 5c opening)
- [0050: Use one VM-local native code authority](0050-one-vm-local-native-code-authority.md) (accepted; amends 0024, 0038, 0042, and 0044; selects one VM-local P3 store and P4 binding directory, permits their proofs while unreachable, and opens the default-off product only after C1, completed C3 with production `RunLease`, and minimum C5; the code server retains generation lifecycle and exact module/literal ownership, activations retain binding leases, every other form routes to the interpreter, and later AOT consumes the same service)
- [0051: Put production authority before reversible policy](0051-production-before-reversible-policy.md) (accepted; amends 0048, makes safe production cuts precede reversible policy, and constrains new tournaments to decision-changing direct-crate evidence)
- [0052: Observe VM allocation origins without replacing value owners](0052-observe-vm-allocation-origins.md) (accepted for safe runtime integration of the qualified provider; complete accounting and global activation remain open)

- [0053: Select the execution-word integer native product](0053-execution-word-integer-native-product.md) (accepted; selects bounded ABI 2.2 as the sole integer product under the existing execution-word default, with completed artifact proof and explicit workload tradeoffs; broad S4, lifecycle and original-basket recovery remain open)
- [0054: Select the scoped term-control native product](0054-scoped-term-control-native-product.md) (accepted contract; selects distinct ABI 3.0, source plan, original helper lender and closed entry/body/thunk graph; invocation and performance acceptance remain pending)
- [0055: Select mixed scalar and canonical CallExt regions](0055-mixed-scalar-canonical-callext-regions.md) (rejected: slower on the complete counter row; implementation deleted)
- [0056: Execute complete borrowed native loop regions](0056-complete-borrowed-native-loops.md) (rejected under a since-removed 20 percent rule; open for re-evaluation)
- [0057: Use prepared BIF effects in source-derived native loops](0057-prepared-bif-effects-in-native-loops.md) (rejected as slower; candidate implementation deleted)

- [0058: Deliver Rust interop and performance together](0058-deliver-interop-and-performance-together.md) (accepted planning direction; gives both equal shipping priority, establishes an early interpreted same-pid consumer, reopens measured physical choices, and retains current ownership and safety evidence without selecting a new layout)
- [0059: The run lease is the custody proof](0059-run-lease-custody-proof.md) (proposed; claim-backed implementation is integrated, full acceptance remains open)
- [0060: Qualify process storage per segment and per mint](0060-slot-scoped-storage-access.md) (accepted; one storage segment per exclusive scope, holder words qualified once when they enter it, fitting cons and tuple construction without root admission, one per-instruction obligations word; amends ADR 0041's projection sentence)
- [0061: Commit bounded effects in place and derive allocation origin from placement](0061-commit-bounded-effects-in-place.md) (accepted in part: the effect counters and laws, the process-BIF completion move and the allocation-origin decision are implemented; amends 0052 by replacing the address index with jemalloc arena placement and a slim index for other backends; the inline commit and single-copy delivery land with the rest of S3)
- [0062: Run native code in the slot, on a process-owned stack, through link cells and helpers](0062-native-stack-links-and-helpers.md) (proposed; selects one native stack and in-slot link architecture for review)
- [0063: Bound data operations the OTP way](0063-bounded-data-operations.md) (proposed; specifies the next bounded data-operation ownership cut)
- [0064: Continue qualified pure BIF forwarding in the integer body](0064-repeated-pure-bif-forwarding.md) (accepted; one reader-bound continuation under the selected integer layout, with canonical host fallback)
- [0065: Select scoped scalar binary matches within the integer body](0065-scoped-scalar-binary-match-helper.md) (accepted; selects the bounded scalar callback in ABI 2.2, amending 0009, 0053 and 0064 with explicit safety and workload tradeoffs)
- [0066: Dev-only pinned `dlopen` reload boundary](0066-dev-only-pinned-dlopen-reload-boundary.md) (accepted; isolates non-release `RTLD_NODELETE` `cdylib` hot-reloading, `64 B` `.dreamvm_abi_stamp` verification, `DreamDevHostVtable` allocator bridging, and `layout_hash` / `dylib_gen` resource and service survival in `dreamvm-dev-reload`, amending 0009, 0021, and 0025)

## How to add an ADR

Pick the next number. Use the template at the bottom of this file
or copy an existing ADR's shape. Land the ADR in the same commit
as the code it describes (when it describes new code) or as a
standalone commit (when it codifies an existing decision).

Statuses:

- **Proposed**: under discussion; not yet enforced.
- **Accepted**: in effect; the disciplines apply.
- **Amended by NNNN**: still in effect but modified by a later
  ADR; both docs apply.
- **Superseded by NNNN**: no longer in effect; left in place so
  the historical reasoning is recoverable.
- **Withdrawn**: decision retracted before it shipped.

## Template

```markdown
# NNNN: Title

Status: Accepted (or Proposed / Amended by ... / Superseded by ...)
Date: YYYY-MM-DD

## Context

What problem is this addressing? What forces are in play?

## Decision

What is being decided. Concrete enough that a future contributor
can implement against it.

## Consequences

What this implies for the codebase and for future decisions. What
gets harder; what gets easier.
```
