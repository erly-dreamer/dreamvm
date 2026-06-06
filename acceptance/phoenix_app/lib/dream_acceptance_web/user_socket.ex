defmodule DreamAcceptanceWeb.UserSocket do
  @moduledoc """
  Phoenix socket for raw-channel acceptance testing.

  Mounted on `/socket` (see `endpoint.ex`). Provides a single channel,
  `DreamAcceptanceWeb.PingChannel`, reachable via the topic `ping:*`.

  No authentication: the acceptance harness connects anonymously. This
  is intentional -- the goal is to exercise the bandit/cowboy WS-upgrade
  path and the Phoenix.Channel substrate, not the auth layer.
  """

  use Phoenix.Socket

  channel "ping:*", DreamAcceptanceWeb.PingChannel

  @impl true
  def connect(_params, socket, _connect_info) do
    {:ok, socket}
  end

  @impl true
  def id(_socket), do: nil
end
