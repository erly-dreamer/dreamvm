# 0064: Compare generated continuation for repeated pure BIF forwarding

Status: Accepted as a default-off experiment under ADR 0051
Date: 2026-10-24

## Context

The selected integer product already uses the canonical `erlang:++/2`
provider to return an original argument for the bounded singleton and empty
left-list cases. The real append loop still returns from generated code to the
host for each successful `CallExt`, even though the BIF does no list copying
for those cases. This experiment asks one question: does continuing repeated
qualified forwarding in the generated integer body improve the existing append
workload enough to keep the added guard and layout costs?

## Decision

Run the comparison only in `dreamvm-jit-cranelift`, behind its direct,
default-off `repeated-pure-forwarding-jit` feature. Do not forward the feature
through a facade or add a runtime selector.

The candidate may bind an opaque reader-scoped token after the ordinary
canonical forwarding probe succeeds. The token binds the exact BIF, source,
successor, original argument words, selected ordinal, constant resolved debit,
callable epoch and inactive trace/debugger observer state. Generated code may
continue only after checking those facts against the current source, current
tagged operands and live VM atomics, with remaining reductions strictly above
the original entry plus body debit. Dynamic cost models and observer misses
keep the existing unpaid host/interpreter path. The token ends with its reader,
before collection, refill, suspension, publication or owner transfer.
The source's CallReturn transfer defines X0 and invalidates higher X words, so
the accepted edge writes the selected current operand to X0 and canonical nil
to X1 through X3 before entering the sealed successor.

The ordinary product keeps admission schema 4 with its exact 32-byte code
prefix. The candidate uses admission schema 5 with its exact 40-byte code
prefix. The manifest rejects unknown schemas and either cross-pair; the key's
provider fingerprint also binds the candidate field layout and guard/debit
meaning. Artifacts from the other layout therefore fail artifact admission
before reload or ready binding. The existing canonical BIF probe remains the
only source of append semantics; this candidate does not inspect list cells or
add a second append implementation.

Before the decision-bearing measurement, commit one coherent candidate source
revision. Compare ordinary default and candidate on the existing
`callext_bif_loop:run/2` short and long append rows, with matched output,
exit-status, whole-call reductions, CPU and instruction measurements. The
source control also changes the two current words at one `CallExt` site from
ordinal zero to ordinal one, with a distinct right operand, then repeats the
same pair. Keep the existing arithmetic and link controls. Run the targeted
source, budget, observer, reload and ownership tests on the same candidate.
The runtime observer control must change the selected `erlang:++/2` call-count
pattern after a successful binding, verify fallback at the original BIF source,
and read the remaining append count through the real `trace_info` path. The
existing native trace interrupt control covers the full `run/2` trace barrier.
A separate control must attach the actual debugger between binding and
generated reentry. Exercise a real scheduler-visible budget yield followed by
committed major collection and resume, requiring a fresh forwarding binding
after collection. The exact-budget refusal must reach equality between the
remaining body budget and the original BIF debit and retain its source and
reduction result.
Do not use a win against an intermediate regression as evidence of recovery
against the pre-C1/C3 reference.

The candidate stops if it changes BEAM output or reductions, weakens exact
source/refusal behavior, cannot safely retire before an observer or owner
boundary, loses its artifact proof, costs more on the append comparison, or
adds machinery whose measured gain does not justify its maintenance cost.

The runtime controls also cover argument-dependent BIF costs and artifact
replacement. A test-only cost callback on the canonical `++/2` row returns a
different debit for nil and non-nil left operands. All three original
`CallExt` sources must remain host projections, and the native result and
whole-call reductions must match an independent interpreter using that same
callback. A previous schema 4 artifact with a 32-byte code prefix is passed
through the current physical loader and store worker. It must fail with the
integer product commitment before creating a map, and it cannot publish a
ready entry. The existing BIF ABI fingerprint contract remains unchanged;
this control recomputes row facts after replacing the test cost model.

## Consequences

If the candidate wins, remove the experiment feature and make the reviewed
implementation the ordinary direct JIT path, retaining only the existing
canonical host fallback for first, dynamic, changed-word or refused cases. If
it loses, delete the candidate target, guards, layout and feature, and retain
the existing host projection. In either outcome, no second BIF provider,
public SDK API, facade feature or permanent product selector remains.
