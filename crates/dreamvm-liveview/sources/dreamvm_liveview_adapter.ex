defmodule DreamVM.LiveView.Adapter do
  @moduledoc false

  # Phoenix owns callback discovery, the socket, change tracking and diffs.
  # Plain remote calls keep this companion independently compilable.
  def __live__, do: Phoenix.LiveView.__live__([])

  def mount(params, session, socket) do
    key = Map.fetch!(session, "dreamvm_view")
    connected = Phoenix.LiveView.connected?(socket)
    {updates, pushes} = :dreamvm_liveview.mount(key, params, session, connected)
    socket = update_socket(socket, updates, pushes)
    {:ok, Phoenix.Component.assign(socket, :__dreamvm_view__, key)}
  end

  def render(assigns) do
    key = Map.fetch!(assigns, :__dreamvm_view__)
    {statics, fingerprint, root} = :dreamvm_liveview.template(key)

    %{
      __struct__: Phoenix.LiveView.Rendered,
      static: statics,
      dynamic: fn track -> :dreamvm_liveview.render_dynamics(key, assigns, track) end,
      fingerprint: fingerprint,
      root: root,
      caller: :not_available
    }
  end

  def handle_event(event, payload, socket) do
    key = Map.fetch!(socket.assigns, :__dreamvm_view__)
    {reply, updates, pushes} = :dreamvm_liveview.handle_event(key, event, payload, socket.assigns)
    socket = update_socket(socket, updates, pushes)

    case reply do
      nil -> {:noreply, socket}
      pairs when is_list(pairs) -> {:reply, Map.new(pairs), socket}
    end
  end

  def handle_info(message, socket) do
    key = Map.fetch!(socket.assigns, :__dreamvm_view__)
    {updates, pushes} = :dreamvm_liveview.handle_info(key, message, socket.assigns)
    {:noreply, update_socket(socket, updates, pushes)}
  end

  defp update_socket(socket, updates, pushes) when is_map(updates) and is_list(pushes) do
    # Route identity belongs to the adapter, not application assign updates.
    updates = Map.delete(updates, :__dreamvm_view__)
    socket = Phoenix.Component.assign(socket, updates)

    Enum.reduce(pushes, socket, fn {event, payload}, socket ->
      Phoenix.LiveView.push_event(socket, event, Map.new(payload))
    end)
  end
end
