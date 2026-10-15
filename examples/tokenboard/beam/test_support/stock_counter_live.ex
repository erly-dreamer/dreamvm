# Independent stock Phoenix oracle. Native traffic never visits this route.
defmodule Tokenboard.StockCounterLive do
  use Phoenix.LiveView

  def mount(_, _, socket) do
    {:ok,
     assign(socket,
       count: 0,
       label: "<Rust & Phoenix>",
       owner: List.to_string(:erlang.pid_to_list(self()))
     )}
  end

  def handle_event("increment", _, socket) do
    assert_owner(socket)
    {:noreply, update(socket, :count, &(&1 + 1))}
  end

  def handle_event("rename", %{"label" => label}, socket) do
    assert_owner(socket)
    {:noreply, assign(socket, :label, label)}
  end

  def handle_event("push", _, socket) do
    assert_owner(socket)
    {:noreply, push_event(socket, "counter-push", %{"count" => socket.assigns.count})}
  end

  def handle_info(:tick, socket) do
    assert_owner(socket)
    socket = update(socket, :count, &(&1 + 1))
    {:noreply, push_event(socket, "server-push", %{"count" => socket.assigns.count})}
  end

  defp assert_owner(socket) do
    true = socket.assigns.owner == List.to_string(:erlang.pid_to_list(self()))
  end

  def render(assigns) do
    ~H"""
    <div id="counter">{@count}</div><div id="label">{@label}</div><div id="owner">{@owner}</div><button phx-click="increment">increment</button><button phx-click="push">push</button>
    """
  end
end
