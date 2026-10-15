# Independent stock Phoenix oracle. Native traffic never visits this route.
defmodule Tokenboard.StockCounterLive do
  use Phoenix.LiveView

  def mount(_, _, socket) do
    {:ok, assign(socket, count: 0, label: "<Rust & Phoenix>", owner: inspect(self()))}
  end

  def handle_event("increment", _, socket) do
    {:noreply, update(socket, :count, &(&1 + 1))}
  end

  def handle_event("push", _, socket) do
    {:noreply, push_event(socket, "counter-push", %{"count" => socket.assigns.count})}
  end

  def handle_info(:tick, socket) do
    socket = update(socket, :count, &(&1 + 1))
    {:noreply, push_event(socket, "server-push", %{"count" => socket.assigns.count})}
  end

  def render(assigns) do
    ~H"""
    <div id="counter">{@count}</div><div id="label">{@label}</div><div id="owner">{@owner}</div><button phx-click="increment">increment</button><button phx-click="push">push</button>
    """
  end
end
