# Keyed native population diagnostic, 2026-10-15

A repeat after keyed host storage, inline map-origin pairs and borrowed
process scopes still supplies only a fresh-VM baseline before deliberate
interruption after about 155 seconds. It does not establish populated density,
reclamation, shutdown or 100K behavior. The
[identity, partial result and profile](native-population-keyed-2026-10-15.json)
preserve the exact ordinary release executable and raw artifacts.

All workers acknowledge a CPU pause, no Cargo, rustc or nextest process
remains, and CPU 2 retains its powersave governor. The original SDK example,
Linux observer and population inputs remain unchanged. Baseline has one
process, zero occupied BEAM heap words, empty queues and no capture drops.
Public memory statistics do not cover Rust allocation or allocator metadata.

A five-second diagnostic profile records 930 user-cycle samples with no loss:

| Self symbol | Sample share |
| --- | ---: |
| ArcSwap LocalNode::with | 50.10% |
| Pid::local_parts | 12.47% |
| ProcessPublication::generation_key | 12.24% |
| ProcessKernel::drain_native_process_signals_with_service | 5.12% |
| ResidentStore::validate_route_with_runtime | 2.29% |

The former linear-lookup symbols no longer dominate this sample. Different
incomplete stopping points do not establish a timing improvement or a causal
allocation cost. The profile also perturbs the run. Investigate actual
publication and signal-draining consumers before choosing another change.

The controller preserves its partial result, kills and reaps its child, and
both are verified absent before workers resume. Forced cleanup is not a VM
shutdown proof. The [initial attempt](native-population-scaling-2026-10-15.md)
retains its separate source and observations.
