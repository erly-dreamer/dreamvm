# Short-form (one-liner) module. Kernel.defmodule/2 accepts both
# `defmodule(alias, do_block)` (long-form `do ... end`) and
# `defmodule(alias, do: block)` (short-form keyword body). tree-sitter
# only emits a `do_block` node for the long-form; the short-form body is
# the value of the `do:` pair inside the call's `keywords`.
defmodule ShortForm.Leaf, do: :ok

# Short-form module with a parenthesised block body holding multiple forms.
defmodule ShortForm.Rich,
  do:
    (use GenServer
     def init(_), do: {:ok, nil}
     alias ShortForm.Leaf)
