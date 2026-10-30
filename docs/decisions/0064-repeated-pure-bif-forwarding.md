# 0064: Continue qualified pure BIF forwarding in the integer body

Status: Accepted (code context extended by ADR 0065)
Date: 2026-10-24

## Context

The selected integer product already uses the canonical `erlang:++/2`
provider to return an original argument for the bounded singleton and empty
left-list cases. These cases do no list copying, but returning from generated
code to the host for every successful `CallExt` repeats dispatch work.

## Decision

The ordinary integer product may continue a successful canonical forwarding
case in generated code after its first host projection. The reader binds an
opaque target to the exact BIF, CallExt source, successor, original argument
words and selected ordinal. The existing BIF probe remains the sole source of
forwarding semantics. The generated continuation selects the current operand
again; it does not inspect list cells or duplicate the append implementation.

The continuation applies only when the BIF row resolves to a constant cost and
the original Dispatcher qualifies inactive call recording, saved-call
refresh, paid-call settlement, stateless BIF work, call tracing and lexical
semantic work. Dynamic cost models retain the original host projection;
observer misses retain ordinary dispatch. Before continuing, generated code
checks the exact source,
successor, current tagged operands, callable epoch, live trace generation,
actual debugger attachment, and remaining reductions strictly greater than
the original entry-plus-body debit. It charges that debit once. Equality or a
failed check returns through the original unpaid CallExt and its canonical
fallback.

The binding borrows the existing reader and cannot outlive it. It is retired
before refill, collection, suspension, publication or owner transfer. The
CallReturn edge defines X0 and invalidates higher X words. The generated edge
therefore writes the selected current operand to X0 and canonical nil to X1
through X3 before entering its sealed successor.

ADR 0065 extends the selected code context to 48 bytes under integer
admission schema 5, adding its bounded scalar callback beside forwarding. The
provider fingerprint binds that prefix and its guard/debit meaning. Other
integer admission schemas and code layouts are rejected. Completed-object
qualification checks the observer loads, debit, operand selection and
successor edge. Argument-dependent costs, observer changes, exact-budget
refusal, collection and resume, artifact rejection, reload and machine-child
composition retain their original consumer boundaries.

## Consequences

There is one ordinary integer layout and no forwarding feature or runtime
selector. First projections, dynamic costs, changed operands, observer
publication and other refusals continue through canonical host dispatch. No
public SDK surface or second BIF provider is introduced.
