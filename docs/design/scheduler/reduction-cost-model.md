# Reduction accounting

Status: Current.

Reductions are DREAM's unit of scheduler work. They bound how long a process
runs before another process gets a turn, and they feed the value returned by
`process_info(Pid, reductions)`. Correct accounting therefore matters for
preemption, fairness, and the load signals used by BEAM tooling.

This page describes the current runtime contract. The durable queue for
unfinished accounting work lives in [the project backlog](../../process/backlog.md).

## Compatibility target

OTP uses a budget of 4,000 reductions for an ordinary scheduler turn
(`CONTEXT_REDS` in `erts/emulator/beam/erl_vm.h`). Its ordinary baseline
charges function calls and returns, not each dispatched instruction. In the
pinned JIT, function ingress pays the call charge and returns pay separately
(`jit/x86/instr_common.cpp` and `instr_call.cpp`). BIF and NIF calls have their
own call boundaries in `instr_bif.cpp`. Arithmetic, moves, guards and
construction instructions do not acquire a charge merely by executing.
Runtime operations and garbage collection can add explicit work charges.

DREAM follows the same model:

- `LatencyPolicy::SLOT_BUDGET` is 4,000.
- `StandardCost` charges one reduction for a call or return and zero for
  other instructions. DREAM pays at the call site rather than function ingress.
- Receive scans, sends, BIF bodies and collection charge their observed work
  separately from that baseline.
- `ProcessImpl::fcalls` holds the remaining budget for the current turn.
- A preemptible process yields at a call boundary when the budget is spent.
- The scheduler adds the work from the completed turn to the process's
  cumulative reduction count and carries overshoot rather than losing it.

The important compatibility property is scheduling behavior: work that is
more expensive in OTP must not become effectively free in DREAM, and an
unbounded operation must not evade preemption. Exact counter values can differ
where DREAM lowers instructions differently from OTP, so differential tests
usually compare growth, ordering, and yield behavior. They use exact equality
where both engines execute the same DREAM instruction path, such as the JIT
versus interpreter accounting tests.

## OTP's additional charges

OTP's `BUMP_REDS` subtracts work performed inside a BIF or runtime operation.
When a resumable operation exhausts the budget, OTP uses `BUMP_ALL_REDS` and a
trap continuation to resume it on a later turn. Representative source rules
in the pinned OTP checkout include:

- `length/1`: roughly one reduction per 16 list cells;
- list append: roughly one per 32 copied cells;
- `binary_to_list/1`: roughly one per 256 bytes; and
- garbage collection: `max(1, live_words / 10 + resize_words / 100)`.

These are source-backed rules, not estimates from result size. Some operations
that look expensive still receive only the ordinary call baseline in OTP. DREAM
does not invent a proportional charge for them.

## How DREAM charges work

### Instruction and call baseline

The interpreter subtracts `StandardCost::cost(instruction)` on the executed
path. Local, external, fun and apply calls, plus returns, cost one. Other
instructions cost zero in this model. Tail-call lowering keeps `Deallocate`
free so a lowered `Deallocate` plus `CallOnly` pays one call charge.

Inline arithmetic reached through `Bif` or `GcBif` suppresses its registered
fixed call baseline. Dynamic descriptor costs and body-reported extra work
still charge; native and external-call arithmetic retain their registered
baseline. Fitting canonical Small arithmetic can complete directly without
constructing a result graph. Unsupported operands and retained operations
keep their original accounted dispatch path.

`StandardCost` defines instruction costs, and `LatencyPolicy` scales BIF costs
by its compile-time multiplier.
The separate instruction-count slot cap bounds call-free execution without
adding process-visible reductions. A pressure or instruction-cap stop before
instruction admission restores its tentative debit before retaining the same
instruction pointer. Replay pays once; a true reduction-exhaustion stop keeps
its original debit and overshoot. Instruction Service is a distinct typed
outcome, so a later collection debit cannot turn preparation into a checkpoint.
The actual source site selects call admission: inline `Bif` and `GcBif`
preparation can continue on a spent allowance, while external and native-stub
call bodies retain their admission guard. Completed terminals need settlement,
not another body allowance.

Map and lexical instruction preparation retain their fixed physical slice cap
after spending the allowance. Their internal work debits `fcalls` with an equal
virtual adjustment, so public reductions do not grow from implementation work.
Each Service preserves the original operation and its lease barriers. It does
not renew the logical allowance or shrink later work slices to one event.
OTP's `erl_map.c::maps_get_2` and JIT map-element lookup finish synchronously
without another reduction checkpoint; DREAM's bounded preparation reaches the
same original instruction completion before call or return admission.

`process_info(self(), reductions)` includes the current turn's in-flight spend
in addition to the cumulative count from completed turns. This makes a process
able to observe work it has already performed without waiting for a context
switch. Positive-budget collection, materialization and required signal Service
retain the same allowance. Each scheduler return publishes only newly completed
ordinary work, and running observations add only the suffix not yet published.
Parked and foreign observations use the original Process tally. A no-force
foreign process-info query first asks the actual stopped owner, without draining
its target prefix or charging a target signal. Its private caller wait retains
the original allowance. A successful detached snapshot debits the caller once
for the validated item count plus OTP's requested collection fees, clamped to
that allowance. Physical plan construction and result import add no item fee.
Duplicate atom items retain the lexical deduplication rule. Missing
targets return before that debit. Busy or queued targets keep the real ordered
signal and loaded receive helper, including their ordinary costs. These paths
follow pinned OTP `erl_bif_info.c::process_info_bif` and
`erl_process.c::erts_try_lock_sig_free_proc`.
Explicit yield,
budget exhaustion, actual receive or asynchronous trap wait, suspension and
terminal completion close the turn; a retained collection completion cannot open one.

`Task` keeps the accounting phase and published prefix, while `ProcessImpl`
alone keeps `fcalls` and virtual adjustment. Same-pid callback entry moves these
owners into the child and parks its caller without a second live allowance.
Postlease work which directly updates public counters acknowledges its debit
in that prefix. Collection publishes its cost directly to Process and VM;
while the allowance remains open, it also debits `fcalls` and acknowledges that
already published charge. The later ordinary fold cannot bill collection twice.
Collection after a closed turn neither debits an allowance nor opens one.
The same rule covers running and parked system-task collection. A postlease
GC or trace debit can exhaust an open allowance between execution slices.
Ordinary bytecode then reaches its original call or return admission, including
zero-cost preparation, before schedule-out. Already admitted native and BIF
bodies wait for a fresh allowance. OTP's JIT GC helper subtracts collection
work and returns to its caller (`jit/x86/beam_asm_global.cpp`); light-BIF entry
then publishes its export MFA and argument count before yielding
(`jit/x86/instr_bif.cpp`). An unfinished post-dispatch collector first settles
its original GC. Neither collection nor instruction Service alone authors
that scheduling checkpoint.
Physical schedule trace pairs and long-schedule timing describe execution
slices independently of this logical budget boundary.

### Local message copies

OTP's local send path prices the occurrence-expanded message copy, excluding
literal payload Areas. If the selected extent exceeds 64 words, the sender
pays its integer word count divided by 64, capped at 4,000 reductions. Smaller
copies settle an explicit zero. Alternate alias or priority paths include the
message envelope and, when present, the captured sequential token and its
slot. Fragment overhead follows the actual admitted receiver placement.
Ordinary PID sends price only the payload even when a token is copied. The on-heap ordinary
self-send path shares the original message when no sequential token is active;
ordinary send tracing does not turn that payload into a copy.

The copy receipt settles once before the successful virtual SEND debit. Trace
publication and the physical work used to prepare or detach an owner have
their own accounting and do not change this receipt. A refusal preserves the
source and already published trace receipts for retry. The source rule follows
pinned OTP `erl_message.c` and `erl_process.c` send paths.

### BIF descriptors

`#[bif]` supports a fixed `cost = N` and a small dynamic expression language.
`len(argN)` observes the live argument and counts:

- list cons cells, capped at 160,000 cells per callback;
- binary bytes;
- tuple elements; or
- map entries.

Every registration stores a `BifCostModel`. Flat declarations use `Constant`;
dynamic declarations use `NativeCallback`, which keeps the generated
`BifCostFn` and its authored expression together. Interpreter dispatch
(including a spawned native MFA), process-aware dispatch, and JIT dispatch
evaluate the same model before invoking the body, then scale it through the
active scheduling policy.

Runtime-table construction can replace an eligible macro default with a
reviewed executable-embedded constant. Resolution is exact on registration
pole, MFA, native package, and Rust origin, in this order: an explicit source
model, an exact embedded row, then the source default. Eligibility is limited
to normal DREAM `#[bif]` registrations whose descriptor owns the charge.
Rustler, legacy, dirty, body-owned, continuation-owned, intercept-owned, and
explicit registrations are never replaced. The stateless inventory, later
structured extensions, process registrations, and environment registrations
all resolve against the same immutable overlay while their tables are built;
dispatch reads the stored model and performs no overlay lookup. The production
overlay currently contains no reviewed rows.

Current source-backed dynamic charges include:

| Operation | Additional raw cost |
| --- | --- |
| `erlang:++/2`, `lists:append/1,2` | `len(arg1) / 32` |
| `erlang:--/2` | `len(arg1) / 32` |
| `erlang:list_to_binary/1` | `len(arg1) / 8` |
| `maps:from_list/1` | `len(arg1) / 40` |
| `maps:keys/1`, `maps:values/1` | `len(arg1) / 15` |

`setelement/3`, `make_tuple/2,3`, and the checked crypto hash path remain
baseline-only because the pinned OTP implementation does not
apply a matching proportional charge on the common path.

### Work reported by the body

Some operations know their cost only while doing the work. Walking the input a
second time merely to calculate a descriptor would double the work. Such a body
reports its observed work through `dreamvm_error::extra_reductions`, and the
accounted dispatch operation drains that value exactly once after the body
returns.

This path covers, among other operations:

- `phash2/1,2`, using the nodes visited by the hash walk;
- `iolist_to_binary/1` and `iolist_size/1`, using the cons cells the walk
  visited, at OTP's `ERTS_IOLIST_SIZE_YIELDS_COUNT_PER_RED` of eight cells per
  reduction with a one-reduction floor. A `len(argN)` descriptor cannot serve
  these two: it sees only the top-level spine of a nested iolist, and it counts
  a binary argument's bytes where OTP visits one element;
- message-send work that depends on the destination or payload path; and
- persistent-term enumeration, using the entries visited.

Resumable CPU BIFs report each completed slice through the same channel before
returning a yielding outcome. `erlang:binary_to_list/1` charges exactly
`ceil(bytes / 256)` for each chunk it builds rather than pre-walking or cloning
its complete input to evaluate a descriptor.

`erlang:length/1` reports the same way. It previously carried a
`len(arg1) / 16` descriptor, which walked the cons spine once to price the call
and once more to answer it, and the second walk ran to completion however long
the list was. The continuation now walks the spine once, charges `count / 16`
cumulatively so the total for a list of length N stays exactly `N / 16` however
many slices it took, and yields between slices. Only lists past the descriptor's
old 160,000-cell scan cap change what they are charged: they used to be capped
at 10,000 reductions regardless of length, and are now charged for the cells
actually walked.

Selected ETF continuations retain their own codec receipt. Encoding charges
its semantic traversal at OTP's loop factor of 32. Successful decoding charges
size-pass and decode-pass tags plus the actual structure-specific link work,
string characters and whole binary payload words, at a loop factor of 128.
Inline identity, fun and record header atoms contribute size-pass work without
a second decode tag. Input alignment adds one unit per complete input word;
inflation adds produced bytes. Private physical slices and zero-output zlib
framing do not add fees, and partial payload words carry across slices. Call
entry, collection and actual scheduler exhaustion remain separate boundaries.
The original decode receipt retains actual remaining units across physical
handoffs. Sizing work stays unsettled until sizing succeeds or logically traps;
a sizing error drops the current invocation's sizing units while preserving
preparation and prior traps. LOCAL hashing uses that same logical allowance
and OTP's block quantum, before the completing tag's decrement. A partial
final hash can therefore reach decoding without verification, as in pinned OTP.

The channel is thread-local because one synchronous BIF body runs on a
scheduler thread at a time. Every accounted exit drains it, including error
paths, so a charge cannot leak into the next BIF.

### Scheduler-state intercepts

Operations implemented directly at the interpreter or scheduler boundary do
not borrow a cost from a fallback registry entry. The component that performs
the operation reports the work it can observe.

Registrations describe this ownership in cold `BifCostMetadata`: descriptor,
descriptor-plus-body, descriptor-plus-continuation, or runtime intercept, along
with declared provenance and normal/dirty schedule. The metadata exists for
census and audit, and table construction reads its eligibility fields when
resolving the embedded overlay. Runtime dispatch remains authoritative in the
already-resolved `BifCostModel`, body channel, continuation, or intercept named
by the implementation; it never branches on metadata.

Rustler-shim registrations deliberately use explicit baseline cost `1` plus
descriptor-and-body ownership for every lowered NIF. That `Explicit` origin is
compatibility provenance, not a claim that an author measured the cost: stock
Rustler charges the ordinary call baseline and changes the live budget only
when source explicitly calls `schedule::consume_timeslice`. A future
calibrator may report these entries but the construction-time resolver will
not install an overlay for them.
The supported timeslice verb charges directly through the current call's
`EnvOps`, so its exhaustion boolean observes the post-charge budget without a
TLS round trip.

Examples include:

- old-code frame scans, charged to the process whose frames are inspected;
- successful port command, control, close, and info operations, charged at
  OTP's 40-reduction port-operation cost, with connect and `badsig` at 20;
- `dreamvm:native_info/0` and its continuation, charged per process-table entry
  visited;
- native-info point lookups, charged for dangling-import and NIF-interception
  entries copied into the result; and
- the two reductions performed by OTP's Erlang wrappers for
  `binary_to_atom/1` and `binary_to_existing_atom/1`, which DREAM skips when it
  intercepts the call directly.

Direct `system_info/1` arms, match-spec tests, synchronous statistics reads, and
C-backed atom-conversion bodies stay at the call baseline when the pinned OTP
source neither bumps reductions nor yields.

## Garbage collection

`dreamvm_core_heap::gc_cost` implements OTP's formula (`gc_cost` in
`erl_gc.c`):

```text
max(1, live_words / 10 + resize_words / 100)
```

A minor collection's live words are the young words it kept plus the mature
words it moved to the old heap; a full sweep's are everything it kept. The
resize term is the young heap used when the block was resized after a minor
collection, and the whole live size when a full sweep resized it. Hibernation
passes its compacted block, the live data plus `S_RESERVED` and the stopped
stack, as both arguments (`garbage_collect_hibernate`). A delayed collection,
or one `max_heap_size` refuses, costs nothing; the refused process dies.

`interp::gc_turn_roots_impl` returns the cost, and the process's
`ActorColdExec::gc_reductions` holds it until the running slice takes it, at most
what is left, as OTP's `erts_garbage_collect_nobump` and `BUMP_REDS` take it
from `fcalls`. The interpreter takes it before its next instruction, JIT code
when the helper that collected returns, and the scheduler at the end of the
turn. A collection that takes the rest of the slice leaves OTP's `fcalls` at
zero, and the process runs on to its next call, whose reduction takes it below
zero before the process yields. DREAM's call yields when it takes the budget to
zero, so `bill_collections` leaves one reduction for that call and bills it as
overdraft.

Between turns, the scheduler bills what the signals cost, then the collections
other processes requested (`scheduler_gc_proc`), at most what is left, then
the literal-copying collections (`erts_garbage_collect_literals`: the full
sweep, plus `gc_cost` of the young heap and the whole area), which can run
past the slice. A process that does not run after them is billed against a
slice of its own. A call that gave up its turn to return through
`erlang:bif_return_trap/2` is collected as the process is scheduled in, before
it runs, and the process gives up the slice without running when that took all
of it (`ERTS_IS_GC_DESIRED` in `erts_schedule`).

A thread-local allocation-pressure flag can end an instruction slice before
the 4,000-reduction budget is spent. The scheduler arms it from the process's
current young-heap limit, the interpreter requests Service at a safe boundary,
and the existing collector runs with complete roots. Heap-limit growth jumps
to a size that fits the live set rather than advancing one size-table entry at
a time.

Both collectors report machine words. Arena cons cells count as two words, and
reachable boxed payloads contribute their shallow BEAM footprint. See the
[`dreamvm-core-heap` scope document](../../crates/dreamvm-core-heap.md)
for the remaining limitation around nested boxes reclaimed only by a parent
box's destructor.

## JIT accounting

Compiled code carries the same `fcalls` budget as the interpreter. Supported
acyclic regions and self-tail loops subtract `StandardCost` per executed basic
block, so a branch pays only for its taken path. Native callees charge their own
bodies, and the caller pays the call instruction once. BIF shims apply the same
descriptor and body-reported costs as interpreter dispatch.

The JIT writes the remaining budget back on success or yield. A deoptimization
or exception discards speculative native accounting before the interpreter
replays the path, preventing a double charge. Self-tail backedges test the
already-decremented budget and yield with live loop state when it is spent.

Recursion-mode bursts use a conservative per-call slice estimate rather than
exact per-block equality. The burst is bounded and remains preemptible; tests
require it to yield and resume to the interpreter-equivalent result.

## Continuations and latency

A proportional charge made after a synchronous BIF returns creates reduction
debt and forces later yielding, but it does not interrupt that individual Rust
call. DREAM now has a process-owned CPU continuation for operations that need a
tighter single-turn bound. `jiffy:encode/1,2` uses it to charge completed output
slices and yield between them according to `bytes_per_red`; a deterministic
real-BEAM test observes sibling progress before the encode returns.
`lists:member/2` uses the same seam with OTP's 16-cells-per-reduction rule: a
turn scans at most 64,000 cons cells, retaining the searched term and unvisited
tail as GC roots. One exact comparison remains indivisible, matching OTP's
`eq()` call inside the bounded spine loop. `lists:keyfind/3`,
`lists:keysearch/3`, and `lists:keymember/3` scan at most 40,000 cells per
activation through OTP's shared key loop, retaining their key and unvisited
tail as GC roots; matching one structural key remains indivisible as in OTP.
`lists:reverse/1,2` retain the remaining input and accumulated output as roots
and process at most 160,000 cells per activation under OTP's
40-cells-per-reduction allocation-path rule. `lists:subtract/2` exposes both
stage cursors, collected RHS values, kept LHS values, and its partial result as
roots while its OTP-shaped length, multiset-build, and sweep stages yield at
their respective 32/16/8 work divisors. New unbounded operations should use
this protocol when their state can be made explicit and fully rooted.
`erlang:binary_to_list/1` retains its source binary and partial output list as
two roots, consumes from the end, and mirrors OTP's `(reds_left + 1) * 256`
chunk rule. Under the 4,000-reduction context that is 1,024,256 bytes and 4,001
charged reductions per exhausted activation; the next activation resumes with
the earlier bytes. `erlang:length/1` walks at most 64,000 cons cells per
activation under OTP's 16-cells-per-reduction rule, retaining the unvisited
remainder and the original argument as roots. Those are the same two OTP keeps
live in `i_length`, the second only so an improper tail can name the whole list
in its `badarg`. It is the first user of this seam reached through a `bif` / `gc_bif`
opcode rather than a call, so the park also carries the opcode's destination
register and failure label.

Do not add a guessed flat or proportional cost when the real missing behavior
is an asynchronous gather or continuation. The backlog retains the runtime
operations that still need that ownership model, including allocator-backed
`memory/*`, asynchronous statistics gatherers, and incremental jiffy decode.

## Verification

The main executable contracts are:

- `crates/dreamvm-cli/tests/dream_reduction_model_diff.rs`: pinned-OTP
  marginal call and return charges across arithmetic, guards and construction,
  including the explicit external-BIF residual;
- `crates/dreamvm/tests/bif_reduction_cost.rs`: real-BEAM growth and sibling
  interleaving for proportional BIFs;
- `crates/dreamvm-gc/tests/gc_reduction_count_oracle.rs`: the GC formula over
  real collections;
- `crates/dreamvm-gc/tests/alloc_pressure_trigger.rs` and
  `crates/dreamvm-sched/tests/alloc_pressure_oracle.rs`: early collection
  pressure and live-term preservation;
- `crates/dreamvm-sched/tests/gc_accounting_oracle.rs`: process-visible GC
  accounting;
- `crates/dreamvm-interp/tests/runtime_intercept_reductions.rs`: the real-BEAM
  wrapper-cost seam for runtime intercepts; and
- `crates/dreamvm-jit-cranelift/tests/reduction_accounting.rs` plus
  `recursion_fairness.rs`: interpreter/JIT equality where promised and bounded
  yielding for recursive native execution.

When adding a charge, verify the pinned OTP source first. A useful regression
then proves the observable contract at the narrowest level: exact formula,
monotone growth, correct charge owner, or yield-and-resume behavior.
