# Native population scaling blocker, 2026-10-15

The first 10K Rust-only receiving population does not reach its populated
cutoff before the integrator stops the run after more than three minutes of
sustained CPU use. The initial profile identifies repeated linear host-attachment lookups.
A repeat after keyed storage lands still does not reach that cutoff and
points to publication and signal-draining work. Neither attempt
establishes density, 100K behavior, reclamation or drained shutdown.

The [partial phases, source identity and profile](native-population-scaling-2026-10-15.json)
preserve the ordinary release executable built from the integrated nested
callback and Fiber resolver runtime. The example uses the public SDK, admits
no BEAM code in Rust-only mode, and installs no CLI allocation provider.
Public memory statistics exclude Rust allocation and allocator metadata.

## Attempt and observations

All active workers acknowledge a CPU pause; the integrator checks that no
Cargo, rustc or nextest process remains. The child runs on CPU 2 with the
powersave governor. The existing Linux density observer samples the actual
child before releasing each flushed phase marker through stdin.

Only the fresh-VM baseline completes: one resident process, zero occupied
heap words, zero queued messages and zero population capture drops. Its three
RSS samples are 30,444 KiB and PSS samples are 28,162 KiB. The observed baseline
is not an assertion that the VM has no internal process or physical heap.

While waiting for the population cutoff, the child remains active at about
one CPU. The integrator attaches a five-second, 199 Hz, 16 KiB DWARF profile.
Perf records 991 user-cycle samples and no lost samples.

| Self symbol | Sample share |
| --- | ---: |
| Pid equality | 49.93% |
| ProcessKernel::split_rust_host_gc_owner_for_source | 30.41% |
| ArcSwap LocalNode::with | 7.59% |
| ProcessKernel::drive_rust_hosts_with | 3.25% |

These are diagnostic self samples from an incomplete population, not operation
timings, instruction shares or a proof of an asymptotic bound. Inlining limits
how much work can be assigned to one call site.

The integrator deliberately interrupts its controller instead of increasing
the existing bounds or starting 100K. The controller preserves partial phases,
kills and reaps the owned child, and the integrator checks their absence.
Workers resume immediately. Forced cleanup is not a VM shutdown proof.

## Initial owning source question

The host-attachment owner stores entries in a Vec. Active identity, keyed
root-authority and membership consumers repeatedly search entries and compare
retained PIDs. The Rust-host GC owner invokes those consumers. Investigate
direct lookup through the existing exact resident key, retaining PID,
directory generation, attachment generation and phase qualification.

The replacement must remain the sole owning table, preserve drive/removal/
restoration order and prepublication capacity refusal, and handle sparse IDs
and lifecycle transitions without silently replacing a valid generation.
Independent lifecycle/root controls and a repeat of the original population
consumer must qualify the change before any scaling or density claim.

## Repeat with keyed storage and borrowed process scopes

A new ordinary release build includes the selected keyed host-attachment
owner, inline map-origin pairs and borrowed external scopes. Its frozen
identity and raw evidence appear under `keyed_store_repeat` in the linked JSON.
The example, observer and population inputs remain unchanged.

All workers again acknowledge a CPU pause, no Cargo, rustc or nextest process
remains, and CPU 2 retains its powersave governor. The integrator stops the
10K Rust-only attempt after about 155 seconds. Only baseline completes:
one process, zero occupied heap words, empty queues and no capture drops.
No populated footprint, reclamation or drained shutdown is observed.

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
allocation cost. The attached profile also perturbs the run. Investigate the
actual publication and signal-draining consumers before choosing another
change. Do not increase the population bounds or claim 100K qualification.

The controller preserves the partial result and kills and reaps its child.
Both controller and child are absent before workers resume. Forced cleanup
again supplies no VM shutdown proof.
