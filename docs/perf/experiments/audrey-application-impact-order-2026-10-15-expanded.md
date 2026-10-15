# Expanded application-impact order after initial scheduler fixes

The current prospective inventory contains 335 unresolved findings across
sixteen reports. The scheduler input now extends through F0204 and contains
193 unresolved entries. The complete IDs, titles, input hashes and execution
order live in the
[inventory](audrey-application-impact-order-2026-10-15-expanded.json).
The [earlier ordering](audrey-application-impact-order-2026-10-15.md)
retains the initial report-level rationale. Other report hashes and internal
orders are unchanged. This current ordering is updated as findings arrive or
resolve; Git retains prior snapshots.

Priority combines ordinary-application reachability, frequency once reached,
and scaling/allocation/lock costs. It is not a measured cost share or acceptance
of unresolved audit claims. Work each report end to end; verify each finding
against the current source and qualify its proposed change before resolution.
Cold or small genuine costs remain included. None are moved to a backlog.

| Order | Report | Primary application reach |
| ---: | --- | --- |
| 1 | dreamvm-sched | Slot/drain setup, messages, receives and runtime continuations |
| 2 | dreamvm-interp | Calls, construction, receives, dispatch and guards |
| 3 | dreamvm-process | Signal readiness, owned sends, mailboxes and relationships |
| 4 | dreamvm-bif-traits | Shared result construction and boundary adaptation |
| 5 | dreamvm-nif | Native container encoding and decoding |
| 6 | dreamvm-bif-maps | Ordinary map APIs and amplified enumeration |
| 7 | dreamvm-bif-lists | Ordinary list APIs and spine work |
| 8 | dreamvm-persistent-term | Shared cache/config reads and mutation |
| 9 | dreamvm-bif-crypto | Crypto/TLS leaves and streaming payloads |
| 10 | dreamvm-bif-jiffy | Service JSON encoding and decoding |
| 11 | dreamvm-bif-zstd | Optional compression payloads |
| 12 | dreamvm-bif-asn1 | Protocol/certificate encoding |
| 13 | dreamvm-bif-os-mon | Periodic host sampling |
| 14 | dreamvm-ir | Module preparation and loading |
| 15 | dreamvm-native-statepoint | Native planning and proof consumers |
| 16 | dreamvm-boot-image | Build/envelope work; production activation detached |

The additions are inserted into the existing five scheduler bands,
preserving prior unresolved relative order. Reached result writers (F0126),
ordinary send/receive identity borrowing (F0123/F0134), actual normal Rustler
NIF/load environment setup (F0111), root-inventory/staging borrowing (F0114),
and scalar ETS/persistent-term/flag/timer setup come first among the arrivals.
Remote relationships and Port/control routing follow with their existing
families. Gen-call/mailbox-await envelope and timeout work remains alongside
parking; spawn names and retained trace-name work precede lifecycle setup.

Linked-Port cohort deduplication (F0109) has scaling consequences but runs on
process exit. Optional receive/custom tracing, NIF atom conversion, match-spec
builds and saved-call capacity retirement stay conditional. Disabling saved
calls can retire unused capacity without establishing an RSS decrease.
Configuration, init-stop/logger replacement and exceptional result construction
remain later. The five bands contain 39/38/34/19/35 unresolved findings.

Source checks distinguish a method's own operations from the frequency of its
callers. The ordinary-slot GC inventory caller is collection-dependent;
other inventory-requiring build, detach and return transactions also use that
helper without necessarily collecting. Active staging drains serve Port
control, mailbox-await and terminal cleanup rather than every ordinary slot. Native NIF environment setup recurs per actual NIF call and load
callback, not per pure-BEAM BIF. ETS scalar/point operations and timer setup can
be frequent in relevant applications but are not unconditional scheduling work.

The next finding is pending-FIFO storage (F0039), whose scaling and small-queue
costs require matched measurement. Result-writer atom-table borrowing (F0126)
and run-lane head reuse (F0038) have been removed after qualification. Among newer entries, generic
synchronous process-BIF settlement (F0155/F0154) is a broad reached join,
including no-effect/scalar terminals, but excludes traps, earlier dedicated
handlers and stateless BIFs outside that join. Dirty NIF accounting (F0162)
belongs beside actual Rustler admission, not every lexical native call.

Ordered canonical-map installation (F0167) serves successful maps:from_list
builds after producer sorting/deduplication, even for initially shuffled or
duplicate inputs. Source-order map permutation copying (F0166) instead serves
Jiffy materialization. Both scale with map size; neither is ordinary map lookup
or every bytecode map construction. Port command/fixed-result work includes
tracing-disabled paths, while birth and registered-close costs remain lifecycle
work. Allocator fanout and binding/system-flag configuration stay requested
introspection or control operations.

The latest additions separate actual native entry/return crossings (F0171)
from instructions executed inside a native capsule, inet-transfer completion
and retry (F0175) from ordinary socket traffic, and standalone kernel destruction
(F0170) from steady-state scheduling. Their insertion preserves prior unresolved
relative order.

Native-only arrival-front atom-table borrowing (F0173) joins message work,
explicitly excluding BEAM-enabled kernels. Receive-trace runtime acquisition
(F0174) is reached through BEAM-enabled staging, including untraced service;
it is not unconditional slot work. Untagged cross-scheduler/distribution
monitor-DOWN storage (F0175) joins relationship completion and retries, not
ordinary sends. These additions retain prior unresolved relative order.

Fresh-eyes review independently reads the new finding blocks and their callers,
then checks complete ID coverage and placement. Snapshot counts are not deletion
criteria: preserve later appended unresolved entries and refresh their order
when encountered. Documentation effect is maintainer-only input identity and
prospective ordering, with no public contract, performance claim or new branch.

The latest arrivals through F0204 enter those same bands. Per-turn clock
registry retention (F0196) now leads because it runs before every schedule
selection even when correction is not due. Duplicate signal-front snapshots
and unconditional signal trace owners (F0191/F0190/F0176) follow the existing
idle/rotation work. Native/RustHost sends, alias lookup scaling and source
borrowing join message families. Port endpoints, per-codepoint Latin-1 output
and blocked stdin queue scaling precede narrower parking/control work.
Actual trap success, native timers and native call refusal follow their
consumers. Exit owners and distributed startup work remain lifecycle tasks;
optional trace restoration, introspection, failed-spawn staging and shell/IO
configuration stay later. These are prospective reachability judgments, not
measured application cost shares. F0039's all-index deque replacement is now
measured-declined with scoped source and immutable evidence in the owning
performance ledger; its original scaling observation remains valid.
