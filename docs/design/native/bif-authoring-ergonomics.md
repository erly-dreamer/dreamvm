# BIF authoring and cost provenance

Status: Current for lexical declarations and cost metadata. Application
callback activation is unfinished; automated cost policy is conditional.

The [BIF macro scope](../../crates/dreamvm-bif-macro.md) owns expansion and
syntax. The [interop plan](../../plans/rust-beam-process-convergence.md#application-rust-functions-and-compatible-nifs)
owns application activation, and [Rustler compatibility](../../plans/rustler-compatibility.md)
owns its compatible entrance. Declaration machinery alone does not make an
application callback runnable.

## One visible authoring surface

`#[bif]` marks each exposed function. `bif_module!` binds a module once for
a crate or group and expands into the same declarations. An unmarked helper
stays an ordinary Rust function. This keeps the BEAM surface visible without
another implicit export mechanism.

The current callback receives `NativeCall` and `BifArgs`, then returns
`NativeOutcome`. Its Rust parameters describe the lexical context, so the
declaration must state BEAM `arity`. The function name and cost may default;
module grouping removes repetition. The retired typed-parameter macro's arity
inference is not the current interface.

Argument reads borrow the call's actual roots. Returning an argument or
constructed graph goes through the selected result boundary. The lexical
borrow cannot escape into a worker, parked continuation, or retained value;
those paths use their explicit owned handoffs. Process-aware and generated
Rustler callbacks use the same execution ownership and accounting contract.

Rustler remains an important authoring on-ramp. Its shim-local codecs preserve
Rustler conversion semantics while the DREAM SDK owns its own codec contract.
A shared execution substrate does not require identical Rust value
representations. Restoration should reuse existing declarations, resource
machinery, and worker handoffs, rather than create another callback engine.

## Conversion and failures

The lexical macro does not infer typed codecs, encode results, or automatically
generate EEP-54 conversion diagnostics. The body chooses validation and
`NativeOutcome`; runtime dispatch owns accounting and panic isolation.

DREAM's selected `Encode` stages a destination-neutral recipe and can return
a build rejection. The old claim that encoding was infallible is obsolete.
Any future typed authoring adapter must distinguish argument validation,
body exceptions, result conversion, and resource admission. Preserve `badarg`
and OTP formatter semantics where required, Rustler's own conversion rules,
and the contained `rust_panic` contract. Add diagnostics for an actual public
consumer, with its MFA, one-based argument position, Rust type, and codec path
where useful. Do not invent a return-error phase for a body which returns its
outcome directly.

## Executable policy and cold metadata

Registrations carry an executable `BifCostModel` and cold metadata identifying
source-explicit or default provenance, authoring surface, scheduling class, and
charge owner. Completed runtime table views retain the resolved policy and its
origin. Dispatch executes the cost model; metadata supports inspection.

Descriptor work, body-extra work, continuation work, and runtime-intercept work
have distinct owners. Dirty work carries its scheduling class. A numerical cost
alone cannot establish overlay eligibility or authorize another debit.

The construction-time embedded overlay is intentionally empty. An exact future
row may replace only a normal, descriptor-owned DREAM default. Its key includes
registration pole, MFA, native package, and Rust origin. Explicit source policy
always wins. Rustler compatibility entries, dirty work, and body-, continuation-,
or intercept-owned charges remain ineligible. Legacy/manual declarations need
their explicit conservative provenance, not inference from their value.

The current overlay schema supplies constant replacements. An affine model,
artifact generator, runtime override, or type-directed complexity hint is not
selected merely because its supporting vocabulary exists.

## Physical work is evidence, reductions are semantics

The [reduction model](../scheduler/reduction-cost-model.md) owns scheduler
behavior. Instruction counts, cycles, CPU time, and allocation counts explain
physical work; they do not define BEAM reductions or an automatic replacement
cost. A faster implementation may retain the same semantic charge.

The [native-cost runbook](../../perf/native-cost-calibration.md) preserves
advisory measurement and historical results. Declaration census inspection
remains available. The current runtime refuses its old standalone measurement
subject because lexical callbacks need a real process call context; the raw
callback engine was deleted. Restoring measurement requires a small real
process consumer, not a fabricated callback environment.

A useful advisory observation binds exact executable/inventory identity,
canonical ETF arguments, reviewed repeatable side effects, and a declared input
axis. Interleave a matching equal-arity control and distinguish flat, growing,
and indeterminate work. Keep source-explicit observations separate from overlay
eligibility. Historical growing-work observations for `binary:encode_hex/1`
and `erlang:term_to_binary/1` did not change policy.

CRC32 demonstrates why a scalar fit is insufficient. Its current continuation
traverses iodata incrementally, retains unvisited roots, charges ten bytes per
reduction, and slices work at 40,000 bytes. The source-explicit descriptor
baseline remains 10 and is separate from continuation work. Reviewing that
baseline or another variable-work family needs source-backed fairness and trap
semantics; an instruction slope cannot choose it.

## Conditional follow-ups

The [backlog](../../process/backlog.md#triggered-work) retains authoring
diagnostics, a process-backed advisory consumer, and any future reviewed cost
artifact. Start with one concrete family and its scheduler policy. Useful
type/sample descriptors, controlled size sweeps, sidecar cases, status views,
and deterministic row generation can follow that consumer.

A nonempty artifact needs exact identity and per-entry provenance, semantic
review, explicit-source precedence, stale/ineligible failure behavior, and an
owner for review and distribution. Migrate a selected family with focused
fairness, preemption, trap, continuation, and pinned-OTP evidence. These are
conditions on changing accounting, not a new automation program to finish
before interop or performance recovery.
