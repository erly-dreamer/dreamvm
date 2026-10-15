# Selected-interpreter ETS slot rank controls

The same runner also has a separate [traversal-seat matrix](ets_traversal_seat.md).
Its added fixture entries do not change the twenty slot-rank row objects or
their original operations and counts below.

The maintained `ets_slot_rank` bench uses the original interpreted
`ets:slot/2` path against one real named/public table. A real BEAM owner creates
the complete table and stays alive through all caller work. Directly admitted
interpreted callers on one or four original `SchedulerSet` homes share that
owner's VM, directory, LiveSet and registry. No Tid leaves the VM, no table is
rebuilt per caller, and no Task or lower-store authority is fabricated.

Build normal release libraries with `ets-slot-rank-bench`. The candidate adds
only the direct `dreamvm-ets/ordered-slot-rank` feature. No facade forwarding,
observer graph or fault injection is permitted. The original traversal-path
allocation remains in both peers. Report the actual slot-cursor enum size in
each binary: its layout cost is part of the comparison.

`ets_slot_rank_inputs.json` fixes twenty rows. Each row performs 4096 aggregate
point calls or full-walk object calls, equally divided across the original
homes. Full walks make 4096/N aggregate walks, each with an additional terminal
call at coordinate N. Thus N1024/four homes means one whole walk per home,
not four times the logical work. N8 and N1024 each cover first, middle, final
and complete traversal on one/four homes. Lookup and hash-slot N1024 controls
cover both home counts. Environment keys are `DREAM_ETS_SLOT_CASE`,
`DREAM_ETS_SLOT_SIZE`, `DREAM_ETS_SLOT_CALLS` and `DREAM_ETS_SLOT_CPUS`.

Every ordered result is matched against the full compound object
`{N,{value,N,[N,N+1],#{key=>N}}}`. Every full walk checks each exact position and
the terminal coordinate, proving coverage/order without duplicate substitution.
Lookup cycles across all keys. Each hash caller first obtains all sixteen
original bucket vectors plus the terminal result, verifies their sorted union
is exactly all 1024 objects, then compares every fixed call to its complete
original bucket graph. This setup adds sixteen slot calls and one terminal call
per hash caller and is included in whole-command costs. It does not claim OTP
uses the same bucket geometry. Full vectors are exported in `slot_vector=`;
the qualifier and controller must require exact equality between peers for
each row as well as equality across homes. Never substitute `work_digest`
for the complete vector check.

Result observers return the actual complete graph. Only after every original
caller completes its fixed work does the controller authorize final return and
the original owner to delete its table. Every home continues ordinary service
through sibling cleanup. Receipts require each original PID's one normal exit,
absence from shared LiveSet and each home's kernel and complete physical Store
visit (including Closing), no BEAM tasks, and an empty original ETS registry.
Workers are pinned to CPU2 or CPU2..5 with 16MiB stacks; identities and shared
owners are checked before publication. Genuine Drained results use the existing
`park_for_io_public(1)` adapter; busy results continue service. Variable service,
caller yields and parks are observations, not fixed logical work or direct
proof of an ETS Pending state.

Prep, work and teardown use shared absolute 600/180/600-second bounds. The
external controller uses TERM1500/KILL5, no deadline reset inside a wait, and
preserves the first failed packet. Reduced replays must retain a complete
walk per home (N1024/four therefore retains all 4096 object calls). Full
measurement always uses the maintained counts, warmup, seven AA and seven
interleaved AB pairs on identical CPUs/environment. Bind source/assets,
toolchain, normal owning-library artifact profiles and the full normalized
feature graph, and freeze binaries immediately. Require no observer anywhere
in that graph. No VM/BEAM/OTP fixture generation, build or measurement is
authorized by this document.

Whole-command CPU, instructions, cycles and peak RSS include table assembly,
thread startup, full validation, message transport, result decoding and actual
retirement. These are a selected-component question, not application throughput
or isolated cursor latency. Owning unit laws qualify frozen roots, one-edge
budgets, partial-drop caches, preserved updates, invalidated paths and the
multiobject fallback separately. Actual interpreter Pending and allocation
refusal claims require separate genuine-producer observations; this consumer
does not infer them from ordinary scheduler yields.
