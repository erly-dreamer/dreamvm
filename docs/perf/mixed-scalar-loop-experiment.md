# Mixed scalar loop experiment

Status: rejected at the semantic gate. No CPU comparison was run.
Documentation effect: maintainer performance research.

The subject was the maintained `subsys_counters:add_loop/2` fixture, using a
separate private ABI 3.2 product to execute the whole loop between canonical
`counters:add/3` calls. This experiment did not meet its first semantic gate.

The ordinary scheduler control with one worker and eight iterations completed
with `{1, 8, 8}`. The scheduled candidate raised `MalformedLexicalOperand` at
the first loop move, `X1` to `Y0`, at BEAM instruction 47. No selected
`counters:add/3` callsite events were observed before the failure. The
diagnostic did not instrument product entry, so the empty callsite probe does
not establish whether generated entry occurred. The evidence does not establish
how lender frame and root publication contributed to the failure.

Reject and delete the ABI 3.2 product, its persistent identity, source plan,
manifest graph, and invocation path. ABI 3.0 remains unchanged. No performance
comparison was run after the semantic failure, and this experiment makes no CPU
claim. The result does not authorize a replacement loop experiment.

Any future generated-loop proposal first needs source-level proof of the
original lender's whole-entry refusal, frame growth, and frame and root
materialization at each source boundary. This record does not authorize that
work or a new experiment. Raw diagnostic output remains outside Git.
