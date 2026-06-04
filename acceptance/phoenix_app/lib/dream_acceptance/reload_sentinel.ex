defmodule DreamAcceptance.ReloadSentinel do
  @moduledoc """
  Tiny sentinel module exercised by `g1b_rolling_reload_keeps_sessions`.

  The G1b harness drives each daemon to `:code.load_file/1` THIS module
  while a LiveView WebSocket session is open, then asserts the WS
  connection survives the reload and the LV process state stays usable.

  The body exposes a single `version/0` that returns a constant string so
  the harness can confirm the module is loadable and call-able after
  each rolling reload step.
  """

  @spec version() :: binary()
  def version, do: "1"
end
