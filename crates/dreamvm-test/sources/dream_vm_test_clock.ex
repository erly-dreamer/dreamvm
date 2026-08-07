# The DREAM-shipped Elixir companion for testing-experience pillar 3 (virtual
# time). `DreamVM.Test.Clock` is the ExUnit-idiomatic door onto the
# `dreamvm_test` native module (Rust `#[bif]`s; see
# docs/design/testing/beam-test-veneer.md). Each verb delegates to `:dreamvm_test`,
# whose functions are present only on a VM constructed with the `clock` test
# capability (ADR 0036) -- absent, raising `undef`, on a production VM.
#
# Deliberately no `use`/framework macros: every call is a plain runtime remote
# call, so this file compiles with the pinned `elixirc` alone (no Hex
# dependency) and the committed fixture stays decoupled.
defmodule DreamVM.Test.Clock do
  @moduledoc "Freeze, advance, and compress virtual time in a DREAM test VM."

  @doc "Freeze virtual time at the current instant. Returns `:ok`."
  def freeze, do: :dreamvm_test.freeze()

  @doc """
  Advance virtual time by `duration_ms` milliseconds (a non-negative integer).
  A parked `receive ... after` whose virtual deadline this crosses fires on its
  next scheduler slot. Returns `:ok`.
  """
  def advance(duration_ms) when is_integer(duration_ms) and duration_ms >= 0 do
    :dreamvm_test.advance(duration_ms)
  end

  @doc "Release the freeze; time resumes from the real monotonic clock. Returns `:ok`."
  def unfreeze, do: :dreamvm_test.unfreeze()

  @doc """
  Engage timeout compression: an idle scheduler jumps virtual now straight to
  the next timer deadline, so a retry loop's backoffs collapse to milliseconds
  with no explicit `advance`. Returns `:ok`.
  """
  def compress, do: :dreamvm_test.compress()

  @doc """
  Call the Rust double registered under `name` (an atom) with `args` (a list),
  returning its result term. The inverse of a typed import: a Rust fixture
  standing in for BEAM code, callable from an ExUnit test with one line. Present
  only on a VM with the `doubles` test capability (testing-experience pillar 9);
  raises `undef` on a production VM.
  """
  def rust(name, args) when is_atom(name) and is_list(args) do
    :dreamvm_test.rust(name, args)
  end
end
