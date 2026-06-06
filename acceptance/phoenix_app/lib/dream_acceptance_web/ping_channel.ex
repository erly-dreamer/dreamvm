defmodule DreamAcceptanceWeb.PingChannel do
  @moduledoc """
  Minimal Phoenix Channel for raw-WS acceptance probing.

  Topic: `ping:*` (any subtopic is accepted).

  Protocol:
    - phx_join   -> phx_reply status "ok", payload %{"joined" => true}
    - phx_event  {"type":"ping","event":"ping"} -> phx_reply %{"pong" => true}

  The channel is intentionally trivial: its job is to prove that the
  bandit WS upgrade path, Phoenix.Channel dispatch, and the
  join/handle_in round-trip all work against a running DREAM node.
  No PubSub, no Presence, no state beyond the socket assigns.
  """

  use Phoenix.Channel

  @impl true
  def join("ping:" <> _subtopic, _payload, socket) do
    {:ok, %{"joined" => true}, socket}
  end

  @impl true
  def handle_in("ping", _payload, socket) do
    {:reply, {:ok, %{"pong" => true}}, socket}
  end
end
