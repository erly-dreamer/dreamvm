# 0065: Select scoped scalar binary matches within the integer body

Status: Accepted (bounded ABI 2.2 production selection)
Amends: 0009, 0053, 0064
Date: 2026-10-30

## Context

Before this selection, the integer body exits before each scalar match.
The original reader reconstructs eligibility and destinations, evaluates the
instruction, updates the bank and reenters. A recurring field walk pays
that boundary for both start and match. ADR 0053 previously permitted no helper callback, and ADR 0064 added pure
BIF forwarding without authorizing a generated callback.

## Decision

Select `ExecutionWordIntegerScalarBinaryAbi22`, persistent tag 12 and ABI 2.2,
as the sole integer product under the existing `execution-word-jit` default.
Delete the experiment feature and executable ABI 2.1 alternatives; reject
retired tag 10. Interpreter-only builds remain available. Compiler-only builds
use the same product, site metadata and completed-body qualification without
gaining runtime invocation authority.

This explicitly extends ADR 0053's bounded default JIT exception to ADR 0009
with the callback adapter in `scalar_binary_adapter.rs`. The existing host
projection is a safe alternative. Selection is a measured execution trade,
not a foundation representation necessity or general unsafe permission.
The entry transmute and callback pointer reconstruction are separate audited
seams. Actual invocation and the adapter remain behind `execution-word-jit`.

The 48-byte code context extends ADR 0064's forwarding context with the scoped
callback target. Exact product, ABI and layout fingerprints refuse older
contexts. Admit bounded scalar `BsStartMatch3`, `BsStartMatch4` and `BsMatch`
together. Seal each site's source, operation, X registers, command count and
local successors from the original instruction and verified body. Integer
extraction remains unsigned, big-endian, at most 60 bits, and the fixed result
bank must fit. A missing local successor retains the host projection. The
original module retains the command list.

One invocation-local target borrows the existing qualified reader. Generated
code passes its site ordinal and context word, plus disjoint fixed scalar
scratch, to one synchronous callback. The callback verifies its binding,
source, epoch and original owner and uses the canonical evaluator and cursor
lease. It cannot collect, suspend, reenter or retain those loans. It prepares
all Small results in scratch before the single cursor commit. Generated code
performs only audited infallible assignments after commit and before any exit,
poll or call. Mismatch changes neither cursor nor registers. Valid unsupported
inputs and invalidated epochs escape before the instruction. Malformed owner
or source data reports a protocol incident; contained panic reports a framework
panic. One invocation-local reason is consumed exactly once on the incident
exit. No panic crosses generated code.

Preserve zero instruction debit and the existing successor and call polls.
The completed-body verifier authenticates every callback, including unreachable
calls, against the sealed row, signature, target provenance, stores, reloads,
successors and all exits. The existing compiler transaction emits from that qualified CLIF and seals
the exact finished object and its closed relocation inventory. The loader
joins those bytes to the selected product before mapping. Cranelift lowering
is trusted; this is not independent machine-code disassembly. No unqualified
foreign call path or mutation between qualification and emission is admitted.
A source coordinate alone is not authority. The only new unsafe is pointer reconstruction at one
audited FFI adapter after exact binding and completed-object qualification.
Its loans end before settlement. CI runs focused property and fault tests and
strict-provenance Miri on the Rust adapter. Generated execution also requires
the completed-object audit and real scheduled controls.

An artifact with helper sites cannot enter as a machine child. Determine this
from its sealed sites before child admission and use the ordinary external
handoff. A nonhelper child retains the current path. This does not introduce a
native stack, child reader, helper catalog, or another cursor owner.

## Consequences

The selected path must match pinned OTP and interpretation for results, cursor,
failure, reductions, lifecycle and exceptions. Qualification covers slot ends,
moving collection, tracing, reload, purge, stale bindings, panic and close,
as well as mutation of call and bank evidence. CI retains property, fault,
strict-provenance Miri, generated controls and pinned-OTP differential checks
after deleting the experimental feature. The canonical evaluator may allocate
a temporary BigInt even though the helper does not collect.

The final 2026-10-30 ordinary comparison (historical run log retained in Git history)
lowers whole-command CPU about 43% on the retained parser workload and about
53% on the scalar field walk. Ring CPU costs about 1.7% and startup about 0.9%
(roughly 4.5 ms); a precise small server CPU cost remains unresolved. These
complete-consumer gains justify the bounded callback and its proof cost with
those explicit tradeoffs. The ordinary composition passes its integrated gate;
the workspace sweep finds only a stale fixture projection, whose independent
pinned-OTP regeneration and focused rerun pass. Original pre-C1/C3 recovery
remains open on its original workloads and metrics.
