# Noncollecting ETS binding publication under the running scope

Documentation effect: private implementation and maintainer qualification.
The default-off `ets-binding-root-scope` candidate is not selected or measured.
The earlier literal-projection peer is preserved only in source history; it is
not selected, measured or rejected, and is absent from this source.

ExtractMatchBinding currently constructs RootCountPlan::running and a complete
running inventory, then invokes source.publish_owned while ignoring that
inventory. The provider clones an existing OwnedTerm or validates the same-VM
Store, seals a detached wrapper and publishes its retained root. It never
touches or relocates the current process heap. Root admission was never called
inside this operation, so this is a discarded census rather than a collection
or partial-inventory optimization.

The candidate factors the original lender's setup into with_running_root_scope.
Its existing inventory wrapper uses that one implementation and constructs an
inventory for every actual inventory consumer. ExtractMatchBinding calls the
same scope lender directly, preserving current-resident selection, native
Fiber and RustHost exclusions in their original order, the original Task root
split, exact VM term lease, Process/Store root authorities and lexical RootScope.
Only its unused root census/inventory construction is omitted. Storage remains
a retry, Projection remains the original abort, and scope refusal remains a
retry. All later binding/root installation and ETS continuation work is intact.

The old inventory implementation remains only in the private feature-off
comparator so both peers can be frozen from one source. Selection must delete
that duplicate and the experiment feature. This does not introduce an alternate
runtime owner or a new public way to obtain a lease.

## Qualification still required

The committed ets_match_bindings_test fixture is a real candidate consumer:
ordinary/repeated captures, nested Flat/HAMT values, binding recycling and an
actual table-ID payload. Confirm ExtractMatchBinding is reached using an
untimed owning observation; do not infer it merely from ets:match spelling.
Keep the canonical runtime ETS registrations and exact fixture result.

Use actual callbacks/VM composition without adding an upward normal dependency
to dreamvm-sched. An owning bench executable may reuse the already available
test harness composition, with the scheduler library test=false and observers
absent in timing. Preserve native-owner refusal, absent source, Owned versus
Store sources, foreign source rejection, wrapper storage failure and original
source retirement. Include populated process roots, suspended callers and
fragmented/live message holders so the removed census is exercised, alongside
empty/small scalar and unrelated complete-entry controls.

Freeze the same committed source, ordinary release profile and inputs, toggling
only this direct-crate feature. Run A/A followed by seven pinned interleaved A/B pairs, reporting
instructions:u, cycles:u, wait4 user+system CPU, RSS and exact result digests.
Use one/four real sibling or explicitly independent VM controls; state that
topology accurately. Source ownership removal does not establish application
throughput, retained-memory equality or whole-runtime recovery.

Focused fixture checks, scheduler formatting, semantic tests and Clippy have
passed as described below. Release builds, smoke calibration and measurement
remain pending. The root agent owns execution leases and coordinates the
adjacent HostOp sender-scope change before integration.

## Prepared complete-entry workload

The source-only ets_binding_scope_probe fixture sets up an ordered ETS table,
then repeatedly binds compound values with ets:match. Every returned row is
compared to the complete expected capture list. A retained graph and queued
self-messages remain owned across the loop; cleanup checks exact FIFO and final
count. The collecting case forces real garbage collection every sixteen match
iterations. The control recurses without ETS. These are complete-entry and
custody controls: ordinary folded mailbox counts are scalar, so neither retained
mailbox length nor retained graph size is claimed to model a linear root census.

The normal-library ets_binding_scope bench executable reuses the existing dev
Harness composition and canonical runtime registrations. It constructs, claims
and retires each independent VM on its final pinned worker. It has bounded
Ready/Run/Done control messages and propagates worker failures; process-wide
profiling includes fixture setup, verification and teardown. It does not claim
shared-VM scaling or isolated provider latency. The prospective twelve-row input
file compares one/wide binding sets, retained and collecting entries, and the
recursion control with one/four independent owners. Its work total is divided
across workers. Warmup/calibration and the exact decision workload remain subject
to source review and the root's execution lease.

Before using that workload, compile only its new Erlang source with the pinned
erlc +deterministic and scrub ERL_AFLAGS, ERL_FLAGS and ERLC_EMULATOR; register
the generated bytes and refresh fixture provenance together. Run the focused
verify-fixtures-deep ets_binding_scope_probe check and a pinned OTP oracle over
run/4 and control/1. Inspect beam_disasm output for the actual ets:match/2 call;
do not infer exact execution solely from the source function name. Successful
compound matches set match_binding_next in advance_ets_match_candidate, whose
FoldCallback stage selects ExtractMatchBinding; source publication then precedes
finish_ets_match_binding and result planning. Untimed focused tests must preserve
this full semantic chain as well as the scope guards.

## Focused fixture qualification

The new source was compiled with pinned OTP 29.0.5 using erlc +deterministic and
the canonical scrubbed environment. The canonical provenance refresh added only
its source hash; unrelated scheduler/logging provenance header/time rewrites
were restored. The focused verify-fixtures-deep ets_binding_scope_probe check
byte-matches the generated fixture. The registered source, bytes and provenance
travel together.

A small pinned OTP oracle passed one-row, sixteen-row retained, collecting and
sixty-four-row inputs, checking exact {Rounds, Rows, Retained} returns, plus the
recursion control. Disassembly confirms the real ets:match/2 call. Loading uses
code:load_abs after OTP boot: placing the complete fixture directory first on
OTP's startup path would shadow kernel modules with unrelated fixtures. The
initial incorrect path invocation and corrected passing oracle are both retained
under the slot target's tmp/f274 log directory with tool versions and commands.
These are fixture checks, not scheduler correctness or performance evidence.

## Source-prepared callback qualification

The fixture adds a real ets:foldl callback that runs the same
binding/retention/collection entry. Owning unit tests observe publication from
inside each original/candidate lender callback through a cfg(test)-only
thread-local counter. No observation is compiled into the normal timing library,
and the counter does not substitute for the fixture's exact value/FIFO assertions.

The first default test run completed both exact fixture results and publication
checks, but its extra proposed parked_apply_task assertion failed. Source tracing
explains that distinction: park_ets_fold_callback retains the original ETS holder
in parked_resident_ets_folds and a return-frame sentinel within the interpreter
bank. It does not create a separate process-aware original Task. That field is
used by ProcessApplyHome::Fiber/Callback native application instead. The test is
renamed to assert only the real nested fold/publication behavior it exercises;
the failed diagnostic is preserved. Separate process-aware parked-Task execution
is not covered by this fixture; the unchanged lender split, source review and
existing inventory-chain tests govern that boundary. Do not claim this fixture
as proof of a native process-aware parked Task.

The timing executable prints the common runner's work_digest field. Its own
Cargo bench test classification does not establish the linked library's cfg:
ordinary test=false library and release-profile assertions belong in the frozen
Cargo artifact metadata. Existing Taskless native-owner exclusion tests provide
adjacent coverage; they are not claimed to invoke the new running lender.

## Focused scheduler qualification

Both ordinary and candidate source pass the two exact match-publication tests,
including the nested real fold callback and its retained values/GC. Candidate
source also passes the eight existing root-inventory tests and both adjacent
native-owner exclusion tests. The real facade ets_match_bindings_match_otp
consumer passes with the direct scheduler experiment feature enabled. These
checks exercise actual selected publication, and do not claim a native
process-aware parked Task or fabricated running native scope.

Formatter, ordinary/candidate normal library plus ETS benchmark Clippy, and
candidate observer all-target Clippy pass. The initial new benchmark's constant
runtime feature assertion was replaced with a compile-time observer guard;
normal library cfg remains a frozen Cargo artifact obligation. No allowance
was added. The initial failed parked-Task diagnostic and constant-assertion lint
remain in logs alongside their corrected passing checks under the slot target's
tmp/f274 directory. No workspace-wide suite, release workload or timing ran.
