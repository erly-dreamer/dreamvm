# Application-impact order for the remaining performance findings

Timer findings are complete. The remaining frontier contains93 findings in11
reports, including the newly available process, Jiffy and ASN.1 reports.
This is a prospective work order on the integrated Rust/BEAM runtime, not a
measurement of application speed or a certification of audit claims. Each claim
still needs independent current-code verification before fixing or declining it.

Priority combines likelihood of reaching the path in an ordinary application,
frequency once reached, and potential scaling/allocation/lock cost. Unconditional
scheduler and message work comes before optional services and build tooling.
Cold work remains in scope. No finding is deferred to a backlog because of its
frequency, size or design effort.

| Order | Owning report | Application reach and expected cost |
| ---: | --- | --- |
| 1 | dreamvm-resources | Trace wake restoration and empty port-profile drains run on ordinary scheduler slots even with diagnostics disabled. Channel head withdrawal handles actual arrival notices, PID signals and scheduler controls and can repeat backlog-wide work. Native inbox and socket/HTTP preparation also serve real runtime I/O. |
| 2 | dreamvm-process | Signal readiness runs at scheduling/receive boundaries; ordinary owned sends execute the traced/untraced preparation paths. Mailbox-prefix scans can scale with unmatched messages; send scratch and unused owner clones recur per message. Exit indexes and introspection can amplify global population and relationship counts. |
| 3 | dreamvm-bif-traits | Canonical native build/return adaptation serves many BIFs and Rust callbacks. Extra tuple/map scratch and return-pin buffers recur per result; bounded-document semantic walks affect Rustler/term adaptation. Rank universal construction/return work before large-input comparison variants. |
| 4 | dreamvm-bif-maps | Maps are normal application data. Ordered iteration restarts scans per key; ordinary enumeration and construction also have avoidable term/storage work. Large ordered maps amplify cost, while small-map controls remain necessary. |
| 5 | dreamvm-bif-lists | seq, suffix and subtraction are ordinary collection APIs. Small seq admission pays setup even for one element; suffix and subtraction can retain or construct unnecessary full spines/seats. |
| 6 | dreamvm-persistent-term | get is a real shared configuration/cache read. Compound-key work holds the publication lock, and mutations can reclaim large old versions under it. Writes and bulk diagnostic scans rank after point reads because they are less frequent. |
| 7 | dreamvm-bif-jiffy | JSON is common in services that use Jiffy, but this is an optional library surface. Nested decode clones can scale quadratically; encode scratch and temporary association lists recur with payload size. Successful work comes before error-message formatting. |
| 8 | dreamvm-bif-asn1 | BER/PER serve protocol and certificate workloads, generally less universally than collections. Binary projection copies affect normal inputs; extreme padding is a smaller special case. |
| 9 | dreamvm-ir | Every loaded module needs lowering/preparation, but the listed work is chiefly load/bind/serialization rather than steady execution. Repeated preparation and whole-module range probes can dominate larger startup batches. |
| 10 | dreamvm-native-statepoint | The cited plans have real interpreter/native helper consumers, including repeated read-span lookup, but their compiled-term/spike scope is narrower than ordinary interpreter execution. Most remaining findings concern planning and proof construction. |
| 11 | dreamvm-boot-image | The envelope producer is real build tooling, but current production leaves image activation detached. These fixes improve encoding/decoding and scratch ownership without implying a normal running-VM throughput gain. |

Current-code checks supporting the leading priorities include
`dreamvm-sched/src/run_loop/mod.rs`'s `RestoredLifecycleWake::drop` and profile
drain, `dreamvm-resources/src/cross_sched.rs::Receiver::take_front`,
`dreamvm-process/src/inbox.rs::signal_iter`, and the owned-send terminals in
`dreamvm-process/src/resident_ops.rs`. Small-map Association snapshots and the
large-enumeration-only Representation condition remain visible in
`dreamvm-bif-maps/src/next.rs`. The native-statepoint scope describes the
current limited planning/execution boundary; the boot-image scope explicitly
keeps production activation detached. These observations establish reachability
and priority, not a measured cost share.

The [frozen ordered inventory](audrey-application-impact-order-2026-10-14.json)
lists every finding in execution order within each report, with its title and
input hash. In resources, start with unconditional slot work F-0003/F-0010,
then channel/inbox scaling F-0001/F-0004. In process, start with readiness and
signal-fold scans F-0102/F-0101, then ordinary owned sends F-0301/F-0302.
Construction, diagnostics, teardown and benchmark repairs remain included.

Complete one report end to end before moving to the next. If fresh evidence
changes reachability or another report arrives, reassess its place before
starting the next report. Candidate source, matched measurements, ownership and
refusal tests, fresh-eyes review and findings cleanup remain required under the
active task. Simple work removal needs no invented percentage threshold; a
representation or algorithm trade must qualify against current code.

Documentation effect: maintainer-only prospective ordering and reproducible
input inventory. This record changes no user contract and creates no backlog.
