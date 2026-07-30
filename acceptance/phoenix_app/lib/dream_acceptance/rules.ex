defmodule DreamAcceptance.Rules do
  @moduledoc """
  The Tokenboard's scoring POLICY -- acceptance element 6's Elixir half.

  The tokenizer is Rust and the policy is Elixir, and that is the whole point:
  scoring is the thing you want to change on a Tuesday afternoon on a running
  node, and native code is the thing you do not. `ExTokenize.score/1` tokenizes
  natively and then calls `weight/1` ONCE PER TOKEN through an
  `#[import(inline)]` -- the callee runs on the caller's own process and
  reductions, with no process hop. The native boundary limits each scoring
  call to a scheduler-safe document and token count.

  A stock-BEAM NIF cannot do this at all: it has no way to call back into Erlang
  without scheduling a separate call. This module is what that gap looks like
  once it is closed.

  ## `suspending_weight/1` is deliberately broken

  It blocks in a `receive` that nothing will ever satisfy. An inline callee runs
  on the CALLER's stack and has nowhere to park, so DREAM raises the catchable
  `error:{inline_apply_suspended, {M, F, A}}` (the R6 fault). It exists so the
  acceptance test can watch that contract FIRE -- a fault contract that nothing
  exercises is a comment, and the failure modes it rules out (a deadlocked
  scheduler, or a caller killed with an opaque reason) are exactly the ones worth
  ruling out.
  """

  @doc """
  A token's weight. Long tokens are worth more; stopwords are worth nothing.

  Called from Rust, once per token, on the caller's own reductions.
  """
  def weight(token) when is_binary(token) do
    cond do
      token in ["the", "a", "an", "and", "of", "to"] -> 0
      byte_size(token) > 8 -> 3
      byte_size(token) > 4 -> 2
      true -> 1
    end
  end

  @doc """
  A weight function that SUSPENDS. See the moduledoc: this is the R6 fault probe,
  and it is supposed to be unusable as an inline import.
  """
  def suspending_weight(token) when is_binary(token) do
    receive do
      {:never, ^token} -> 0
    end
  end
end
