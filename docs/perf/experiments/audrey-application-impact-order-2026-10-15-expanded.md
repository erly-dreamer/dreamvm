# Expanded application-impact order after initial scheduler fixes

This snapshot contains 285 unresolved findings across sixteen reports. Forty
scheduler entries arrived after the earlier 107-entry snapshot; four scheduler
findings have since been resolved and removed. The complete current IDs, titles,
input hashes and prospective execution order live in the
[inventory](audrey-application-impact-order-2026-10-15-expanded.json).
The [earlier ordering](audrey-application-impact-order-2026-10-15.md)
retains the original report-level rationale. All other report inventories and
internal orders remain the same; their current hashes are recorded again.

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

The forty additions are inserted into the existing five scheduler bands,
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
remain later. The five bands contain 35/29/30/17/32 unresolved findings.

Source checks distinguish a method's own operations from the frequency of its
callers. The ordinary-slot GC inventory caller is collection-dependent;
other inventory-requiring build, detach and return transactions also use that
helper without necessarily collecting. Active staging drains serve Port
control, mailbox-await and terminal cleanup rather than every ordinary slot. Native NIF environment setup recurs per actual NIF call and load
callback, not per pure-BEAM BIF. ETS scalar/point operations and timer setup can
be frequent in relevant applications but are not unconditional scheduling work.

The ordinary noncollecting-slot GC-monitor heap observation remains the next
finding. Its proposed conditional capture adds a branch and needs matched
release comparisons, collecting/populated controls and unchanged monitor values.
Keep the pre-GC/max-heap observations and postcollection capture before the
self-GC reply. Do not infer runtime gains from a removed source expression if
the optimizer already eliminates its work.

Fresh-eyes review independently reads the new finding blocks and their callers,
then checks complete ID coverage and placement. Snapshot counts are not deletion
criteria: preserve later appended unresolved entries and refresh their order
when encountered. Documentation effect is maintainer-only input identity and
prospective ordering, with no public contract, performance claim or new branch.
