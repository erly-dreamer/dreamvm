defmodule ExTokenize do
  @moduledoc """
  `ex_tokenize` 1.2 -- a NIF-backed document tokenizer.

  ## This file is the wedge

  Every line below is what a real hex package's NIF wrapper looks like on stock
  BEAM: an `@on_load` hook that calls `:erlang.load_nif/2` against a `.so` in
  `priv/`, and function bodies that are nothing but `:erlang.nif_error/1`
  stubs, which run only if the NIF failed to load.

  **Nothing in this file is DREAM-aware, and that is the entire point.** On
  stock BEAM, `load_nif` loads `priv/ex_tokenize.so` and the stubs are
  replaced. On DREAM there is no `.so` to load (ADR 0025: native code is
  compiled into the VM, never dlopened); instead:

    * `erlang:load_nif/2` is answered `:ok` for this package's `.so` basename,
      because `ex_tokenize` is registered in DREAM's NIF-interception registry
      (`dreamvm-code-server`'s `nif_interception.rs`). Without that entry the
      call would return the honest `{:error, {:load, :not_supported}}` and this
      module would be rolled back as `undef`, exactly as C BEAM treats a failed
      `on_load`.
    * The MFAs below resolve to native Rust bodies (`dreamvm-tokenboard`) when
      the loader lowers a cross-module call into them, so the `nif_error` stubs
      are never reached.

  If this module ever needed a DREAM-specific branch, the acceptance test it
  backs would be proving nothing.

  ## The 1.2 tokenization rule

  Tokens are separated by ASCII whitespace and nothing else. In particular a
  camelCase identifier is ONE token: `"parseHTTPResponse"` tokenizes to
  `["parseHTTPResponse"]`.

  Version 1.3 additionally splits camelCase boundaries, so the same input
  tokenizes to `["parse", "HTTP", "Response"]`. The acceptance demo rolls 1.2 ->
  1.3 across a live cluster, and this rule is the thing the dashboard visibly
  changes its mind about mid-roll.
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
  Split a document into a list of token binaries under the 1.2 rule.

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
  How many tokenizations have ABANDONED their document after seeing a cancel
  token flip, since boot.

  The demo's instrumentation rather than a real package API. It exists because a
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
  Fetch a config value from `:config_server`, synchronously, from inside the
  native call itself.

  A NIF that makes a `gen_server` call and WAITS for the answer. On DREAM the
  native body sends OTP's local-infinity `$gen_call` envelope and then parks the
  calling process on its mailbox watching the correlation reference, with a
  deadline -- the VM's native-await seam. No scheduler thread is blocked, and no
  other message in the mailbox is disturbed.

  Returns `{:ok, {ref, value}}` on a reply, or `:timeout` when `timeout_ms`
  elapses first. `timeout_ms` may also be `:infinity`.

  **The caller owns the reference.** It is both the reply tag and the monitor
  reference (OTP's local-infinity `gen:do_call/4` uses one ref for both), and a
  native await has no resume hook to demonitor it from -- so the caller must
  `Process.demonitor(ref, [:flush])`, exactly as it would after a hand-rolled
  `receive`-based call.
  """
  def config_fetch(_key, _timeout_ms), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  Score a document: tokenize it, then sum its tokens' weights under the LIVE
  Elixir scoring policy (`DreamAcceptance.Rules.weight/1`).

  A NIF that calls back into Elixir, once per token, on the caller's own
  reductions -- no process hop, no scheduling dance. A stock-BEAM NIF cannot do
  this; DREAM's typed imports can, and this is the hot path that uses one.
  """
  def score(_doc), do: :erlang.nif_error(:nif_not_loaded)

  @doc """
  The R6 fault probe: score a token through an inline import whose Elixir body
  SUSPENDS (it blocks in a `receive`).

  An inline callee runs on the caller's own stack and has nowhere to park, so the
  VM raises the catchable `{:inline_apply_suspended, {m, f, a}}` and this returns
  `{:error, :inline_apply_suspended}`. The contract is that the fault is NAMED
  and CATCHABLE -- not a deadlock, not an opaque kill.
  """
  def score_suspending(_token), do: :erlang.nif_error(:nif_not_loaded)
end
