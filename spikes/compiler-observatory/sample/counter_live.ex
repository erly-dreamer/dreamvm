# THROWAWAY SPIKE CODE — see spikes/compiler-observatory/README.md.
#
# The Elixir twin of the Rust counter view
# (examples/tokenboard/native/liveview): same assigns (count, label, ticks),
# same events (inc, set with a value payload), same 200ms tick server push,
# same template shape. This is the module the observatory compiles and
# harvests.
defmodule Spike.CounterLive do
  use Phoenix.LiveView

  @tick_period 200

  def mount(_params, _session, socket) do
    Process.send_after(self(), :tick, @tick_period)
    {:ok, assign(socket, count: 0, label: "Count", ticks: 0)}
  end

  def render(assigns) do
    ~H"""
    <div id="rust-counter"><span id="rc-count">{@label}: {@count}</span><span id="rc-ticks">ticks: {@ticks}</span><button phx-click="inc">+</button></div>
    """
  end

  def handle_event("inc", _params, socket) do
    {:noreply, update(socket, :count, &(&1 + 1))}
  end

  def handle_event("set", %{"value" => value}, socket) do
    {:noreply, assign(socket, count: value)}
  end

  def handle_info(:tick, socket) do
    Process.send_after(self(), :tick, @tick_period)
    {:noreply, update(socket, :ticks, &(&1 + 1))}
  end
end
