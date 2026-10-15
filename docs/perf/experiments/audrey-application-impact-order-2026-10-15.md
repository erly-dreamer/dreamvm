# Application-impact order after resource triage

The resource report is complete. This refreshed frontier contains 249 findings
in sixteen reports. Six reports arrived since the previous inventory, including
107 scheduler findings and 56 interpreter findings. The input hashes and every
finding's complete prospective order are frozen in the
[inventory](audrey-application-impact-order-2026-10-15.json).

Order combines likelihood of execution in an ordinary application, frequency
once reached, and potential scaling, allocation or lock cost. It is a work-order
judgment, not measured application cost share, acceptance of auditor claims or
a claim that every application uses each API. Complete one report end to end;
read each current finding and independently verify source before resolving it.
No cold, small or difficult finding goes to a backlog for those reasons.

| Order | Report | Reason for its place |
| ---: | --- | --- |
| 1 | dreamvm-sched | Unconditional drain and slot setup, ordinary local sends, readiness and pending-service queues affect the common runtime. Lead with autoload retry polling, finalizer-domain borrowing, repeated PID validation, dispatcher services and unused GC/profile work. |
| 2 | dreamvm-interp | Local calls, list/tuple construction, receive checks, cached BIF dispatch and guards recur during ordinary bytecode execution. Map, ETS and detach work follow; load, purge and optional tracing stay included later. |
| 3 | dreamvm-process | Signal readiness and owned sends run at normal scheduling/receive/message boundaries. Unmatched-prefix, relationship and exit costs scale with live state. Its place relative to interpreter work is a frequency judgment, not a measured winner. |
| 4 | dreamvm-bif-traits | Canonical result construction and adaptation serve many BIFs and Rust callbacks. Keep universal construction/return work before large comparison variants. |
| 5 | dreamvm-nif | Per-container encoding is repeated on actual Rust/native boundaries; large-integer decode is narrower. This does not run on every pure-BEAM BIF result. |
| 6 | dreamvm-bif-maps | Normal application data; ordered iteration and enumeration can amplify repeated scans and temporary construction. |
| 7 | dreamvm-bif-lists | Ordinary sequence, suffix and subtraction APIs, including small-input setup and avoidable spine work. |
| 8 | dreamvm-persistent-term | Real shared configuration/cache reads, with compound-key and mutation retirement work under shared publication locks. |
| 9 | dreamvm-bif-crypto | Real crypto/public_key/TLS leaves; broad payload copies and streaming work precede specialized cipher modes and custom-PSS handling. |
| 10 | dreamvm-bif-jiffy | Optional but common service JSON traffic; nested decode and normal encoding before error formatting. |
| 11 | dreamvm-bif-zstd | Optional compression consumers can pay repeated shrinking-input copies; serious for those users, not universal slot work. |
| 12 | dreamvm-bif-asn1 | Protocol/certificate BER/PER consumers, with normal binary projection before extreme padding. |
| 13 | dreamvm-bif-os-mon | Real host-worker consumers, generally periodic utilization/memory sampling rather than per-message work. |
| 14 | dreamvm-ir | Module preparation/load/bind/serialization, important for startup and large batches but mainly outside steady execution. |
| 15 | dreamvm-native-statepoint | Real but narrower planning/proof/native-helper consumers; not universal interpreter execution. |
| 16 | dreamvm-boot-image | Build/envelope work with production image activation detached; no normal running-VM throughput inference. |

Current scheduler source puts autoload preparation drains on every one-shot or
empty-queue pass and every sixty-fourth busy outer slot. The retry helper
allocates its wake before examining the coordinator. Finalizer draining clones
a domain already stored in a disjoint scheduler field. Port-monitor DOWN flush
runs before feature throttling and clones its node atom even for an empty queue,
so that finding belongs with unconditional drain work. Ordinary eligible local
sends prepare containment before publication; the associated redundant sender
owner is common pre-effect work, not only panic handling.

Within scheduler, handle these ordinary costs before optional tracing, startup,
diagnostics and exceptional paths. Keep pending FIFO scaling, real socket/Port
message costs and distribution work in scope. Interpreter order starts with
local-call interception, construction, signal/receive checks and cached dispatch.
Catch-return cost depends on active catches; native-record work is not ordinary
Erlang tuple-record construction. Profile/trace-enabled and populated/concurrent
controls remain necessary when qualifying a fast path.

Fresh-eyes review read the new reports, proposed complete orders, then corrected
port-DOWN and send-containment placement against actual callers. The earlier
ten remaining reports retain their internal order from the previous inventory.
The scheduler report was still growing during ranking; the frozen inventory
includes its first 107 findings. Preserve newly appended unresolved blocks and
place arrivals by reachability when refreshing, rather than deleting a report
based on a stale count. Reassess report priority at the next report boundary.

Documentation effect: maintainer-only prospective ordering and input identity.
This creates no user contract, performance claim, backlog entry or new branch.
