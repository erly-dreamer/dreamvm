defmodule DreamVM.LiveView.Adapter do
  @moduledoc false
  @compile {:no_warn_undefined, [:dreamvm_liveview, Phoenix.LiveView, Phoenix.Component]}

  # Phoenix remains the sole socket, callback-process and diff owner.
  def __live__, do: Phoenix.LiveView.__live__([])

  def mount(params, session, socket) do
    key = Map.fetch!(session, "dreamvm_view")
    connected = Phoenix.LiveView.connected?(socket)
    connect_params = Phoenix.LiveView.get_connect_params(socket) || %{}
    action = :dreamvm_liveview.mount(key, params, session, connect_params, connected)
    {nil, updates, pushes, navigation} = finish(key, action, nil, connected, false)
    socket = update_socket(socket, updates, pushes, navigation)
    {:ok, Phoenix.Component.assign(socket, %{__dreamvm_view__: key, __dreamvm_connected__: connected})}
  end

  def render(assigns) do
    key = Map.fetch!(assigns, :__dreamvm_view__)
    {statics, fingerprint, root} = :dreamvm_liveview.template(key)
    rendered(statics, fingerprint, root, fn track ->
      # One native preparation owns every selected nested subtree and row.
      :dreamvm_liveview.render_dynamics(key, assigns, track)
      |> Enum.map(&prepare_dynamic/1)
    end)
  end

  def handle_event(event, payload, socket) do
    key = Map.fetch!(socket.assigns, :__dreamvm_view__)
    action = :dreamvm_liveview.handle_event(key, event, payload, socket.assigns)
    {reply, updates, pushes, navigation} = finish(key, action, socket.assigns, true, true)
    socket = update_socket(socket, updates, pushes, navigation)
    case reply do
      nil -> {:noreply, socket}
      pairs when is_list(pairs) -> {:reply, Map.new(pairs), socket}
    end
  end

  def handle_info(message, socket) do
    key = Map.fetch!(socket.assigns, :__dreamvm_view__)
    action = :dreamvm_liveview.handle_info(key, %{__dreamvm_value__: message}, socket.assigns)
    {nil, updates, pushes, navigation} = finish(key, action, socket.assigns, true, false)
    {:noreply, update_socket(socket, updates, pushes, navigation)}
  end

  def handle_params(params, uri, socket) do
    key = Map.fetch!(socket.assigns, :__dreamvm_view__)
    connected = Map.fetch!(socket.assigns, :__dreamvm_connected__)
    parsed = URI.parse(uri)
    route = (parsed.path || "/") <>
      if(parsed.query, do: "?" <> parsed.query, else: "") <>
      if(parsed.fragment, do: "#" <> parsed.fragment, else: "")
    action = :dreamvm_liveview.handle_params(key, params, route, socket.assigns, connected)
    {nil, updates, pushes, navigation} = finish(key, action, socket.assigns, connected, false)
    {:noreply, update_socket(socket, updates, pushes, navigation)}
  end

  defp finish(_key, {:ready, reply, updates, pushes, navigation}, _original, _connected, allow_reply) do
    if !allow_reply && reply != nil, do: raise(ArgumentError, "only event callbacks may acknowledge an event")
    {reply, updates, pushes, navigation}
  end
  defp finish(key, {:host, service, timeout, request, continuation}, original, connected, allow_reply)
       when is_atom(service) and is_integer(timeout) and timeout > 0 do
    # The subscriber comes from the actual callback process, never client input.
    result = try do
      %{__dreamvm_value__: GenServer.call(service, {self(), request}, timeout)}
    catch
      :exit, {:timeout, _} -> %{__dreamvm_error__: :timeout}
      :exit, _ -> %{__dreamvm_error__: :server_down}
    end
    # This call is outside try: a failed Rust continuation follows Phoenix lifecycle.
    # Its return must be Ready, so one callback cannot recursively issue host calls.
    {:ready, reply, updates, pushes, navigation} =
      :dreamvm_liveview.resume_host(key, %{__dreamvm_value__: continuation}, result,
        original, connected, allow_reply)
    finish(key, {:ready, reply, updates, pushes, navigation}, original, connected, allow_reply)
  end

  defp update_socket(socket, updates, pushes, navigation) when is_map(updates) and is_list(pushes) do
    updates = Map.drop(updates, [:__dreamvm_view__, :__dreamvm_connected__])
    socket = Phoenix.Component.assign(socket, updates)
    socket = Enum.reduce(pushes, socket, fn {event, payload}, socket ->
      Phoenix.LiveView.push_event(socket, event, Map.new(payload))
    end)
    case navigation do
      nil -> socket
      {:patch, to, replace} -> Phoenix.LiveView.push_patch(socket, to: to, replace: replace)
      {:navigate, to, replace} -> Phoenix.LiveView.push_navigate(socket, to: to, replace: replace)
    end
  end

  defp rendered(statics, fingerprint, root, dynamic) do
    %{__struct__: Phoenix.LiveView.Rendered, static: statics, fingerprint: fingerprint,
      root: root, dynamic: dynamic, caller: :not_available}
  end

  defp prepare_dynamic({:rendered, statics, fingerprint, root, dynamics}) do
    prepared = Enum.map(dynamics, &prepare_dynamic/1)
    rendered(statics, fingerprint, root, fn _track -> prepared end)
  end
  defp prepare_dynamic({:rows, statics, fingerprint, entries}) do
    entries = Enum.map(entries, fn {key, snapshot, dynamics} ->
      prepared = Enum.map(dynamics, &prepare_dynamic/1)
      unchanged = List.duplicate(nil, length(prepared))
      render = fn vars_changed, track ->
        if !track || Map.has_key?(vars_changed, :row), do: prepared, else: unchanged
      end
      {key, %{row: snapshot}, render}
    end)
    %{__struct__: Phoenix.LiveView.Comprehension, static: statics, fingerprint: fingerprint,
      has_key?: true, entries: entries, stream: nil}
  end
  defp prepare_dynamic(value) when is_binary(value) or is_nil(value), do: value
end
