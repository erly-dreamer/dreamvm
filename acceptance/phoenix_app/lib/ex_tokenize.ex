defmodule ExTokenize do
  @moduledoc """
  A NIF-shaped document tokenizer used by Tokenboard.

  This module has the same shape as a conventional Hex package's Elixir NIF
  wrapper: `@on_load` calls `:erlang.load_nif/2`, and each public function has a
  `:erlang.nif_error/1` fallback.

  On stock BEAM, `load_nif/2` would load `priv/ex_tokenize.so` and replace the
  fallbacks. DREAM does not dynamically load native libraries. The assembled
  executable instead:

    * acknowledges this package's registered `load_nif/2` request; and
    * dispatches the functions below to bodies linked from `dreamvm-tokenboard`.

  The wrapper contains no DREAM-specific branch. If the native registration is
  absent, module loading fails instead of silently running a different path.

  ## Tokenization rules

  The normal Tokenboard build carries rule 1.2, where ASCII whitespace is the
  only separator. The rolling-deployment acceptance replaces one node with a
  rule 1.3 build, which also splits camel-case and acronym transitions.
  """

  @on_load :load_nif

  @doc false
  def load_nif do
    :ex_tokenize
    |> nif_path()
    |> :erlang.load_nif(0)
  end

  # The package's `.so` lives in its own `priv/`. The demo's wrapper is compiled
  # into the acceptance app rather than shipped as a separate hex package, so it
  # reads that app's `priv/` -- the BASENAME (`ex_tokenize`) is what DREAM's
  # interception registry and a stock-BEAM dlopen both key on.
  defp nif_path(_app) do
    :filename.join(:code.priv_dir(:dream_acceptance), ~c"ex_tokenize")
  end

  @doc """
  Split a document into a list of token binaries under this node's native rule.

  Native (dirty-CPU on DREAM): a document is however large the caller says it
  is, so the body runs off the scheduler thread.
  """
  def tokenize(_doc), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Token -> occurrence count over a document, case-folded.

  This is the heavy call: compute scales with the document, but the result is
  small (a map of distinct terms), so a multi-megabyte request does not also
  mint millions of terms on the caller's heap.
  """
  def term_frequency(_doc), do: :erlang.nif_error(:nif_not_loaded)

  @doc "The tokenization rule this node's native half carries."
  def version, do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  How many tokenizations have stopped after observing cancellation since boot.

  This is test instrumentation rather than application API. It exists because a
  cancelled body's return value never reaches BEAM -- killing the caller
  abandons the trap, so the caller resumes with the interrupt's own error rather
  than anything the native produced. Without this counter, "the blocking-pool
  thread was freed" cannot be attributed to cancellation rather than to the job
  simply finishing.
  """
  def cancelled_jobs, do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Arm a reap timer against `dest`, firing `:reap` after `delay_ms`.

  A NIF that arms a BEAM timer. On stock BEAM this is `enif_send` from a timer
  the NIF owns; on DREAM the native body holds an `Env` and calls the VM's own
  `send_after` verb, so the message rides the same timer wheel every
  `erlang:send_after/3` rides. Returns the timer reference, so the caller can
  `:erlang.cancel_timer/1` it like any other.

  The pool manager treats `:reap` as "the slot you handed out was never given
  back -- take it back", which is why this is a real API and not a demo hook:
  without it, a crashed tokenizer leaks its admission slot forever.
  """
  def arm_reap(_dest, _delay_ms), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Fetch a config value from `:config_server` through the supervised Rust fiber.

  The Elixir caller sends a typed request to `:doc_watcher`. Its Rust body uses
  `Fiber::call` to send an ordinary monitored `gen_server` call and parks its
  VM-owned coroutine until the reply or deadline arrives. No scheduler thread
  is blocked.

  Returns `{:ok, value}` on a reply, `{:error, reason}` if the monitored server
  exits, or `:timeout` when `timeout_ms` elapses first. `timeout_ms` may be a
  non-negative integer or `:infinity`.
  """
  def config_fetch(key, timeout_ms) when is_binary(key) do
    deadline =
      case timeout_ms do
        milliseconds when is_integer(milliseconds) and milliseconds >= 0 ->
          {:finite, milliseconds}

        :infinity ->
          :infinity

        _ ->
          raise ArgumentError, "timeout must be a non-negative integer or :infinity"
      end

    case GenServer.call(:doc_watcher, {:config_fetch, key, deadline}, :infinity) do
      {:config_ok, value} -> {:ok, value}
      :config_timeout -> :timeout
      {:config_error, reason} -> {:error, reason}
    end
  end

  def config_fetch(_key, _timeout_ms) do
    raise ArgumentError, "config key must be a binary"
  end

  @doc """
  Score a document: tokenize it, then sum its tokens' weights under the LIVE
  Elixir scoring policy (`DreamAcceptance.Rules.weight/1`).

  A NIF that calls back into Elixir, once per token, on the caller's own
  reductions -- no process hop, no scheduling dance. A stock-BEAM NIF cannot do
  this; DREAM's typed imports can, and this is the hot path that uses one.

  Documents larger than 16 KiB or containing more than 128 tokens raise
  `system_limit` before any policy call.
  """
  def score(_doc), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Score a token through an inline import whose Elixir body blocks in a
  `receive`.

  An inline callee runs on the caller's own stack and has nowhere to park, so the
  VM raises the catchable `{:inline_apply_suspended, {m, f, a}}` and this returns
  `{:error, :inline_apply_suspended}` instead of blocking the scheduler.
  """
  def score_suspending(_token), do: :erlang.nif_error(:nif_not_loaded)
end
