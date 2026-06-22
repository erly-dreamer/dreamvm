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

  # Push a named event to the client without a diff, in response to a client
  # event. The event payload is bundled into the phx_reply diff under the "e"
  # key. Wire shape:
  #   phx_reply: {"response":{"diff":{"e":[["push-echo",{payload}]]}},"status":"ok"}
  @impl true
  def handle_event("push_echo", %{"value" => value}, socket) do
    {:noreply, push_event(socket, "push-echo", %{"echoed" => value})}
  end

  # Trigger a server-side push_event via handle_info by sending the LV process
  # a message. The handle_info callback below calls push_event; since it runs
  # from handle_info (no client ref), the event is delivered as a server-initiated
  # "diff" push with null ref. Wire shape:
  #   [join_ref, null, "lv:<id>", "diff", {"e":[["server-push",{payload}]]}]
  @impl true
  def handle_event("trigger_server_push", %{"value" => value}, socket) do
    send(self(), {:do_push_event, "server-push", %{"from_server" => value}})
    {:noreply, socket}
  end

  @impl true
  def handle_info({:do_push_event, name, payload}, socket) do
    {:noreply, push_event(socket, name, payload)}
  end

  # Crash the LiveView process deliberately so the harness can observe the
  # phx_error frame shape on the LV topic.
  @impl true
  def handle_event("crash_lv", _params, socket) do
    raise "deliberate LV crash for phx_error acceptance probe"
    {:noreply, socket}
  end

  # Push a named event and also update state in the same reply, so the client
  # sees both a diff push and an event push in the same interaction.
  @impl true
  def handle_event("push_and_bump", _params, socket) do
    new_socket =
      socket
      |> update(:count, &(&1 + 1))
      |> push_event("push-and-bump", %{"n" => socket.assigns.count + 1})

    {:noreply, new_socket}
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
