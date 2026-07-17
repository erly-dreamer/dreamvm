defmodule DreamAcceptance.ReloadSentinel do
  @moduledoc """
  Tiny sentinel module exercised by `rolling_reload_keeps_sessions`.

  The cluster harness asks each daemon to load this module while a LiveView
  WebSocket session is open, then checks that the session remains usable.

  The body exposes a single `version/0` that returns a constant string so
  the harness can confirm the module is loadable and callable after
  each rolling reload step.
  """

  @spec version() :: binary()
  def version, do: "1"
end
