defmodule DreamAcceptance.ConfigServer do
  @moduledoc """
  The config server the Tokenboard's native tier calls -- acceptance element 4.

  ## The point of this module is how ORDINARY it is

  This is a plain Elixir `GenServer`. It has no idea that its callers are Rust,
  and nothing below is DREAM-aware. Element 4 asks for the same synchronous call
  made under both physics, and BOTH of them arrive here as an ordinary
  `handle_call/3`:

    * **The scheduler-owned fiber caller.** `ExTokenize.config_fetch/2` routes
      through the supervised Rust `:doc_watcher`. Its `Fiber::call` sends the
      ordinary monitored `{:"$gen_call", From, {:get, key}}` envelope, then
      parks the VM-owned coroutine. This module replies with a plain
      `{:reply, value, state}` and the fiber decodes that reply.

  A DREAM-aware branch in this file would mean the element proved nothing.

  ## The black hole

  `"black_hole"` is answered with `{:noreply, state}` -- a legal OTP deferred
  reply that is simply never completed. It exists so the acceptance test can
  drive the deadline arm of `Fiber::call`: a coroutine parked for a reply that
  will never arrive must resolve as `timeout` when its deadline elapses, not
  wait forever. Testing a timeout by killing the server would prove the monitor
  path instead, so the server stays alive and merely says nothing.
  """

  use GenServer

  @defaults %{
    # The largest document the Tokenboard will admit, in bytes.
    "max_doc_bytes" => 8_388_608,
    # The tokenizer's cancel-check chunk size (mirrors CANCEL_CHECK_BYTES).
    "chunk_bytes" => 65_536
  }

  def start_link(_opts) do
    GenServer.start_link(__MODULE__, @defaults, name: :config_server)
  end

  @impl true
  def init(defaults), do: {:ok, defaults}

  # The deadline arm: accept the call, never answer it. See the moduledoc.
  @impl true
  def handle_call({:get, "black_hole"}, _from, state) do
    {:noreply, state}
  end

  # The ordinary path. `-1` for an unknown key, so a typo is a value the caller
  # can see rather than a crash that takes the caller down with it.
  @impl true
  def handle_call({:get, key}, _from, state) do
    {:reply, Map.get(state, key, -1), state}
  end
end
