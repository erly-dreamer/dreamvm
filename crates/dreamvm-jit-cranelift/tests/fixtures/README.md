# Rejected integer manifest

`integer-v4-code-prefix32.manifest` is a canonical manifest emitted by the
previous ABI 2.1 integer provider from the committed `callext_bif_loop` BEAM
for Linux x86_64. It records admission schema 4 and the former 32-byte code
context.

The current decoder retains this small manifest only to verify that the old
integer layout is rejected as an invalid product graph. Rejection occurs
before object validation or physical loading, so the former object is not
retained.
