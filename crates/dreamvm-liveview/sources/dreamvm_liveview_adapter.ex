defmodule DreamVM.LiveView do
  @moduledoc """
  Define a Phoenix LiveView module backed by a registered Rust `LiveView`.

  ```elixir
  defmodule MyAppWeb.DashboardLive do
    use DreamVM.LiveView, view: "pulse_dashboard"
  end
  ```

  Each module binds its registered Rust view name at compile time, so multiple
  Rust and Elixir LiveViews can share a single Phoenix `live_session` without
  per-view session maps.
  """

  @doc false
  defmacro __using__(opts) do
    quote bind_quoted: [opts: opts] do
      view = Keyword.fetch!(opts, :view)

      if not is_binary(view) or byte_size(view) == 0 do
        raise ArgumentError,
              "expected :view to be a non-empty binary string, got: #{inspect(view)}"
      end

      @dreamvm_view view
      @dreamvm_live_opts Keyword.drop(opts, [:view])

      def __live__, do: DreamVM.LiveView.Adapter.__live__(@dreamvm_live_opts)

      def mount(params, session, socket) do
        DreamVM.LiveView.Adapter.__mount__(@dreamvm_view, params, session, socket)
      end

      def render(assigns) do
        DreamVM.LiveView.Adapter.render(assigns)
      end

      def handle_event(event, payload, socket) do
        DreamVM.LiveView.Adapter.handle_event(event, payload, socket)
      end

      def handle_info(message, socket) do
        DreamVM.LiveView.Adapter.handle_info(message, socket)
      end

      def handle_params(params, uri, socket) do
        DreamVM.LiveView.Adapter.handle_params(params, uri, socket)
      end
    end
  end
end

defmodule DreamVM.LiveView.Adapter do
  @moduledoc """
  Backing Phoenix LiveView adapter for Rust `LiveView` modules.

  Prefer `use DreamVM.LiveView, view: "my_view"` in a dedicated Phoenix LiveView
  module so multiple views can share one `live_session`. Mounting
  `DreamVM.LiveView.Adapter` directly in the router with
  `session: %{"dreamvm_view" => "my_view"}` remains supported as a fallback.
  """
  @compile {:no_warn_undefined, [:dreamvm_liveview, Phoenix.LiveView, Phoenix.Component]}

  # Phoenix remains the sole socket, callback-process and diff owner.
  @doc false
  def __live__(opts \\ []), do: Phoenix.LiveView.__live__(opts)

  def mount(params, session, socket) do
    key = Map.fetch!(session, "dreamvm_view")
    __mount__(key, params, session, socket)
  end

  @doc false
  def __mount__(key, params, session, socket) do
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
  defp prepare_dynamic({:static_rows, statics, fingerprint, rows}) do
    entries = Enum.map(rows, fn dynamics ->
      prepared = Enum.map(dynamics, &prepare_dynamic/1)
      {nil, %{}, fn _vars_changed, _track -> prepared end}
    end)
    %{__struct__: Phoenix.LiveView.Comprehension, static: statics, fingerprint: fingerprint,
      has_key?: false, entries: entries, stream: nil}
  end
  defp prepare_dynamic(value) when is_binary(value) or is_nil(value), do: value
end
