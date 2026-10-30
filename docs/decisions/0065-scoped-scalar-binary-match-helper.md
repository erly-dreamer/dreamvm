# 0065: Evaluate scalar binary matches within the integer body

Status: Accepted (bounded default-off experiment only)
Amends: 0009, 0053
Related: 0064
Date: 2026-10-30

## Context

The selected integer body exits before each scalar binary-match instruction.
The original reader then reconstructs eligibility and destinations, evaluates
the instruction, updates the bank and reenters. A recurring field walk pays
that boundary for both start and match. ADR 0053 permits no helper callback,
and ADR 0064 extends its code context with pure BIF forwarding. Neither
authorizes a callback from generated integer code.

## Decision

Evaluate one default-off backend experiment with a distinct product, ABI and
layout fingerprint. Default builds retain ABI 2.1 and its entry work. The
experiment has no facade feature forwarding or ordinary runtime consumer.
Invocation requires completed safety checks and review; it is not a production
selection. The experiment admits bounded scalar `BsStartMatch3`, `BsStartMatch4` and
`BsMatch` together. It seals each site's source, operation, X registers,
command count and local successors from the original instruction and verified
body. Integer extraction remains unsigned, big-endian, at most 60 bits, and
the fixed result bank must fit. A missing local successor declines the site.
The original module retains the command list.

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

The experiment must match pinned OTP and interpretation for results, cursor,
failure, reductions, lifecycle and exception behavior. Qualification covers
slot ends, moving collection, tracing, reload, purge, stale bindings, panic and
close, as well as independent mutation of call and bank evidence. Observe
actual helper entry and the absence of host exits on admitted operations.
Commit the experiment source before decision-bearing measurement. Compare the
original parser and a field walk with matched builds, and measure
unrelated ring and server workloads and startup separately. Judge recovery on
the original workloads and metrics in the preserved pre-C1/C3 baseline. The canonical
evaluator may allocate a temporary BigInt even though the helper does not
collect. If the complete loop does not repay its proof and maintenance cost,
delete the feature, product, adapter and proof extension, and retain concise
findings in its owning record.
