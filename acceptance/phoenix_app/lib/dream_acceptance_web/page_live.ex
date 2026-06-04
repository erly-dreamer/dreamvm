defmodule DreamAcceptanceWeb.PageLive do
  @moduledoc """
  The acceptance LiveView: a shared counter plus a present-user roster.

  This is the smallest live surface that exercises both v0.5 cluster
  headlines:

    * Phoenix.PubSub -- clicking "increment" (or a harness-driven broadcast)
      publishes a `{:bump, by}` message on `@topic`; every LiveView
      subscribed to that topic, on any node, re-renders with the new count.
      The G1 harness bumps on one node and asserts a LiveView on another
      node updates, proving PubSub spans the DREAM cluster.

    * Phoenix.Presence -- on connect, each LiveView tracks itself under a
      per-connection key on `@topic`. Presence replicates that membership
      over PubSub, so a user connecting on node B appears in the present
      list rendered on node A. The harness connects on one node and asserts
      the present-user count rises on another.

  DB-free: state is the assigns plus PubSub/Presence; no Ecto, no repo.
  """

  use Phoenix.LiveView

  alias DreamAcceptanceWeb.Presence

  @topic "acceptance:counter"

  @impl true
  def mount(_params, _session, socket) do
    # Cluster-unique key: include the node name so users on different nodes
    # can never collide. `System.unique_integer([:positive])` is per-VM, so
    # two daemons spawning their first LV at the same time both produce the
    # SAME integer -- which would group both presences under one Presence.list
    # key and the cross-node join would not surface as a `:present` change.
    user_id = "user-#{node()}-#{System.unique_integer([:positive])}"

    if connected?(socket) do
      Phoenix.PubSub.subscribe(DreamAcceptance.PubSub, @topic)

      {:ok, _ref} =
        Presence.track(self(), @topic, user_id, %{
          node: to_string(node()),
          online_at: System.system_time(:second)
        })
    end

    {:ok,
     socket
     |> assign(count: 0, user_id: user_id)
     |> assign(present: present_list())}
  end

  @impl true
  def handle_event("increment", _params, socket) do
    Phoenix.PubSub.broadcast(DreamAcceptance.PubSub, @topic, {:bump, 1})
    {:noreply, socket}
  end

  # G1b rolling-reload assertion (`g1b_rolling_reload_keeps_sessions`).
  # The harness sends this phx_event on each daemon's WS in turn, forcing
  # the local node to `code:load_file/1` a sentinel module while the LV
  # session is open. Surviving WS + a subsequent "increment" round-trip
  # proves the WebSocket session and the LV process state both survive
  # the reload.
  @impl true
  def handle_event("reload_sentinel", _params, socket) do
    reply =
      case :code.load_file(DreamAcceptance.ReloadSentinel) do
        {:module, _mod} -> "ok"
        {:error, reason} -> "error:#{inspect(reason)}"
      end

    {:reply, %{"reload" => reply, "version" => DreamAcceptance.ReloadSentinel.version()}, socket}
  end

  @impl true
  def handle_info({:bump, by}, socket) do
    {:noreply, update(socket, :count, &(&1 + by))}
  end

  @impl true
  def handle_info(%Phoenix.Socket.Broadcast{event: "presence_diff"}, socket) do
    {:noreply, assign(socket, present: present_list())}
  end

  @impl true
  def render(assigns) do
    ~H"""
    <div id="counter">{@count}</div>
    <button id="increment" phx-click="increment">increment</button>
    <div id="present-count">{length(@present)}</div>
    <ul id="present-list">
      <li :for={user_id <- @present}>{user_id}</li>
    </ul>
    """
  end

  defp present_list do
    Presence.list(@topic) |> Map.keys() |> Enum.sort()
  end
end
