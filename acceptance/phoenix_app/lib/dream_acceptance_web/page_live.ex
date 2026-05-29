defmodule DreamAcceptanceWeb.PageLive do
  @moduledoc """
  A minimal LiveView that subscribes to a PubSub topic and renders a counter.

  This is the smallest live surface that exercises the v0.5 headline path:
  a LiveView process, a PubSub subscription, and a broadcast-driven update.
  The G1 harness drives a broadcast from one node and asserts the LiveView on
  another node re-renders -- proving Phoenix.PubSub works across the DREAM
  cluster.
  """

  use Phoenix.LiveView

  @topic "acceptance:counter"

  @impl true
  def mount(_params, _session, socket) do
    if connected?(socket), do: Phoenix.PubSub.subscribe(DreamAcceptance.PubSub, @topic)
    {:ok, assign(socket, count: 0)}
  end

  @impl true
  def handle_info({:bump, by}, socket) do
    {:noreply, update(socket, :count, &(&1 + by))}
  end

  @impl true
  def render(assigns) do
    ~H"""
    <div id="counter">{@count}</div>
    """
  end
end
