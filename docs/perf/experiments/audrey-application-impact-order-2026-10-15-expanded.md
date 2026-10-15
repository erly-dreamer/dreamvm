# Application-impact execution order

The current frozen input snapshot contains 404 unresolved findings across
22 reports: 207 scheduler findings through F0232, 84 interpreter findings
through F0084, and eighteen xtask findings through F0018. The complete IDs,
titles, report hashes and within-report order live in the
[inventory](audrey-application-impact-order-2026-10-15-expanded.json).
Git retains previous rankings. Later arrivals remain in the active goal and
need reconciliation before their blocks are changed.

Priority combines current application reach, frequency once reached, and
scaling, allocation or lock costs. It is prospective ordering, not a measured
cost share or acceptance of the audit's proposed fix. Cold and small genuine
costs remain included. None are moved to a backlog. Preserve previous
unresolved relative order within bands unless new reachability evidence changes
it; work each report end to end before advancing to the next report.

| Order | Report | Primary reach |
| ---: | --- | --- |
| 1 | dreamvm-sched | Scheduling, messages, receives and runtime continuations |
| 2 | dreamvm-interp | Calls, construction, receives, guards and ETS |
| 3 | dreamvm-process | Signals, owned sends, mailboxes and relationships |
| 4 | dreamvm-jit-cranelift | Admitted native entry/resume in the CLI composition |
| 5 | dreamvm-bif-traits | Shared result construction and boundary adaptation |
| 6 | dreamvm-nif-derive | Generated typed SDK encode operations at runtime |
| 7 | dreamvm-nif | Native container encoding and decoding |
| 8 | dreamvm-bif-maps | Ordinary map APIs and amplified enumeration |
| 9 | dreamvm-bif-lists | Ordinary list APIs and spine work |
| 10 | dreamvm-persistent-term | Shared cache/config reads and mutation |
| 11 | dreamvm-bif-crypto | Crypto/TLS leaves and streaming payloads |
| 12 | dreamvm-bif-jiffy | Service JSON encoding and decoding |
| 13 | dreamvm-bif-zstd | Optional compression payloads |
| 14 | dreamvm-bif-asn1 | Protocol/certificate encoding |
| 15 | dreamvm-bif-os-mon | Periodic host sampling |
| 16 | dreamvm-ir | Module preparation and loading |
| 17 | dreamvm-native-statepoint | Native planning and proof consumers |
| 18 | dreamvm-boot-image | Build/envelope work; production activation detached |
| 19 | dreamvm-acceptance | Load-driver and harness overhead within measurements |
| 20 | dreamvm-test | Test VM construction and toolchain path setup |
| 21 | xtask | Maintainer compilation, oracle and integrity commands |
| 22 | dreamvm-bif-macro | Attribute expansion during compilation |

Scheduler root-map validation F0216 joins instruction preparation: actual
producers supply increasing ordinal arrays, while the canonical constructor
searches every preceding prefix. The proposed increasing-prefix shortcut adds
a branch and needs small/unordered/error-precedence controls. It does not
remove backing storage or qualify a new root authority. Port DOWN identity
borrowing joins I/O; native child output/worker ownership joins lifecycle;
scheduler-online acknowledgements remain infrequent control work. Process-close
eval-runner scans scale with the active eval population and belong beside
other teardown fanout, followed by the untraced-close PID retain. Child receipt
activation ownership belongs to lifecycle; its autoload candidate counterpart
stays in loading.

Custom-tracer descriptor lookup, argument-plan backing and completed-plan
retirement stay conditional on tracing. Exact-module trace enumeration is a
query, not every event. Code-status snapshots and mutex-held filesystem work,
metadata-path copies, activation retries and queue partitioning remain loading
or code-query work. Boot token/path/capacity changes, crashdump and break-menu
rendering follow. Observer cancellation is absent from ordinary production.
The five scheduler bands contain 34/46/45/24/58 entries in this snapshot.

New interpreter local-call owner borrowing, fitting-send target borrowing,
tuple coordinate reuse, fun-register reuse and UTF16 operand qualification join
ordinary calls and construction. ETS counter buffer transfer, result pins,
one-limb staging, predicate ownership and pending hash captures stay alongside
actual ETS operations. Immediate atom equality serves yielding list searches.
System-info/module-info owner work is requested introspection; Rustler terminal
encoding serves actual callbacks. Scoped native term directory lookup belongs
to admitted default-off term-control execution, not ordinary dispatch. Trace
literal/route work remains conditional. Loader paths, dispatch publication,
virtual-file answers, shutdown and observer counters remain later.

The CLI explicitly depends on the Cranelift backend and installs its runtime
native service. Its admitted default native entry/resume scan and cold-entry
scratch precede default-off scoped term-control work and artifact compilation.
The low-level VM facade alone has no production Cranelift dependency. Do not
apply native costs to every interpreted instruction or assume every embedding
installs that backend.

The NIF derive report describes generated runtime encoding, so it precedes
cold macro expansion. Static atom caching adds retained state and must be
measured. Sorting emission by field name must preserve encoder side effects
and error order; those are not assumed unobservable. The test constructor must
retain separate invalid-root diagnostics: a nonempty combined path does not
prove both roots valid. Acceptance TLS writes belong to the measurement
instrument; verify actual TLS/flush behavior before claiming transport savings.

XtTask repeated compiler/VM launches precede population-scaled archive/corpus
work and smaller repeated reads/formatting. Oracle batching must retain fixture
isolation and attribution; caches must bind every required source/toolchain
input. These tooling findings do not authorize a whole-suite sweep.

The next scheduler findings are F0123, F0134, F0188, F0173 and F0009: send and
receive identity borrowing, native signal/arrival construction and host driving.
Every proposed fix still requires independent source verification and its
owning correctness or matched measurement controls.
