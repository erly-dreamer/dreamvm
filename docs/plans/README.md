# Remaining work

The main shipping path is [runtime delivery](runtime-architecture-ceiling-removal.md).
Native Rust interop and performance have equal priority. Start there for order
and completion criteria; [performance status](../perf/status.md) owns numerical
standing and evidence limits.

## Active plans

| Plan | Work left |
| --- | --- |
| [Term preparation and ownership](term-preparation-and-ownership.md) | Evaluate remaining preparation, copying and scratch optimizations through measured workloads |
| [Runtime delivery](runtime-architecture-ceiling-removal.md) | Deliver the joint interop/performance path and qualify the integrated product |
| [Performance recovery and OTP gaps](otp-performance-gap-closure.md) | Recover every original pre-C1/C3 benchmark and remove attributed complete-operation costs |
| [OTP parity closure](otp-parity-closure.md) | Close observable gaps against pinned OTP |
| [Conformance coverage](conformance-corpus-breadth.md) | Refresh and classify evidence, resolve incomplete runs, add missing upstream paths and cross-engine coverage |

Plans describe unfinished outcomes, dependencies, and acceptance. They do not
retain completed implementation checklists or dated counts.

Complete the specialized interop plans one at a time. After a plan's functional
outcomes and owning validation pass, update the durable design, scope and public
contracts, then delete the completed plan and repair its references before
starting the next. Shared dependencies remain in their owning plans; deleting
a completed implementation plan does not declare shared shipping evidence done.
Work on OTP parity closure and conformance coverage last.

The performance recovery plan and remaining term optimization candidates are
excluded from this interoperability implementation pass. Their independently
owned work and evidence remain open, and the joint interop, performance and
resource shipping requirements are unchanged.

The first mixed-language consumer can use the interpreter and existing ingress,
bounded detachment, roots, and dispatch. Full generated execution, resident
movement, and new term layouts need not precede it. A justified physical change
may proceed alongside it when measurements identify the cost.

## Conditional work and the wider queue

[First-class Rust/BEAM interop](first-class-rust-beam-interop.md) examines typed
value and call composition, service callbacks, native authoring, embedding,
and captured funs. It compares refinements on current owners with larger
callable designs and records the functional contracts that later optimization
must preserve. Its proposed APIs do not replace the active shipping sequence.

[Conditional runtime extensions](runtime-architecture-continuation.md) retains
unselected heap, term-family, mailbox, native-engine, and deployment candidates.
Promote one when a concrete consumer or attributed cost makes it useful. It is
not a requirement to implement every listed candidate.

The [backlog](../process/backlog.md) keeps smaller cross-cutting work and
conditional follow-ups. Crate scopes own local deferred work. Wider goals
remain there and in their designs: assembly/toolchains,
[Rust LiveView](../design/rust-liveview.md),
[compiler harvesting](../design/jit/compiler-observatory.md), virtual time,
overlays, invariant monitors, and the
[test veneer](../design/testing/testing-experience.md). The
[roadmap](../design/roadmap.md) retains deployment and later product goals.

Use small prototypes for expensive choices, focused checks while iterating,
and integrated validation at actual cutovers. Keep justified gains without a
fixed percentage threshold. Every abstraction, test, and procedural step needs
a purpose that pays for its cost.

## Current contracts and references

Completed capability guidance lives with the implementation contracts:

- [AOT compilation](../design/native/aot-compilation.md): private compilation
  and inspection; public activation remains conditional.
- [Boot archives and startup](../design/boot-startup.md): measured archive
  choice; dormant carriage cleanup remains in the backlog.
- [BIF authoring and costs](../design/native/bif-authoring-ergonomics.md):
  lexical declarations, provenance, and paused cost automation.
- [Conformance harness](../design/testing/conformance-harness.md): independent
  engines, acquisition, partial records, and current test tiers.

The [Rustler shim ledger](rustler-shim-ledger.md) is a tool-consumed surface
reference retained at its stable path. Its earlier source certification is not
a substitute for exact-generation activation and selected-runtime evidence.
The [runtime shim ledger](runtime-shim-ledger.toml) is the tool-consumed register
for temporary runtime adapters. It also keeps its stable path; neither ledger
is a separate implementation plan.
