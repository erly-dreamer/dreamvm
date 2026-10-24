# Retired integer artifact input

The object and canonical manifest named `integer-v4-code-prefix32` come from
the owning integer producer with `execution-word-jit` enabled and repeated
forwarding disabled. The input is the committed `callext_bif_loop` fixture,
including its `run/2` loop, targeting Linux x86_64.

The pair uses admission schema 4 and the former 32-byte code prefix. It serves
only rejection tests for stale artifacts. It is not executable product input
or a performance capture.
