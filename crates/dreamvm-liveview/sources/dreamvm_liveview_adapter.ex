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
  @compile {:no_warn_undefined,
            [:dreamvm_liveview, Phoenix.LiveView, Phoenix.Component, Phoenix.HTML,
             Phoenix.LiveView.LiveStream]}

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
    ready = :dreamvm_liveview.mount(key, params, session, connect_params, socket.assigns, connected)
    {nil, socket} = finish(socket, ready)
    {:ok, Phoenix.Component.assign(socket, %{__dreamvm_view__: key, __dreamvm_connected__: connected})}
  end

  def render(assigns) do
    key = Map.fetch!(assigns, :__dreamvm_view__)
    # A code reload can land between a callback and its render. `render_gen`
    # selects the native code that produced these assigns.
    render_gen = Map.fetch!(assigns, :__dreamvm_render_gen__)
    {statics, fingerprint, root} = :dreamvm_liveview.template_paired(key, render_gen)
    # `{@count}` and `{@total}` in the same markup share a fingerprint, so the
    # first render after a reload sends every value again.
    reloaded = is_map_key(assigns[:__changed__] || %{}, :__dreamvm_render_gen__)
    rendered(statics, fingerprint, root, fn track ->
      # One native preparation owns every selected nested subtree and row.
      effective_track = track and not reloaded
      :dreamvm_liveview.render_dynamics_paired(key, assigns, effective_track, render_gen)
      |> Enum.map(fn
        {:stream, name, row_statics, row_fingerprint, id_slot} ->
          stream_comprehension(assigns, name, row_statics, row_fingerprint, id_slot, reloaded)
        dynamic ->
          prepare_dynamic(dynamic, reloaded)
      end)
    end)
  end

  def handle_event(event, payload, socket) do
    key = Map.fetch!(socket.assigns, :__dreamvm_view__)
    ready = :dreamvm_liveview.handle_event(key, event, payload, socket.assigns)
    {reply, socket} = finish(socket, ready)
    case reply do
      nil -> {:noreply, socket}
      pairs when is_list(pairs) -> {:reply, Map.new(pairs), socket}
    end
  end

  def handle_info(message, socket) do
    key = Map.fetch!(socket.assigns, :__dreamvm_view__)
    ready = :dreamvm_liveview.handle_info(key, %{__dreamvm_value__: message}, socket.assigns)
    {nil, socket} = finish(socket, ready)
    {:noreply, socket}
  end

  def handle_params(params, uri, socket) do
    key = Map.fetch!(socket.assigns, :__dreamvm_view__)
    connected = Map.fetch!(socket.assigns, :__dreamvm_connected__)
    parsed = URI.parse(uri)
    route = (parsed.path || "/") <>
      if(parsed.query, do: "?" <> parsed.query, else: "") <>
      if(parsed.fragment, do: "#" <> parsed.fragment, else: "")
    ready = :dreamvm_liveview.handle_params(key, params, route, socket.assigns, connected)
    {nil, socket} = finish(socket, ready)
    {:noreply, socket}
  end

  defp finish(socket, {:ready, reply, updates, pushes, navigation, render_gen, flashes, streams})
       when is_map(updates) and is_list(pushes) and is_list(flashes) and is_list(streams) do
    updates = Map.drop(updates, [:flash, :live_action, :streams,
                                  :__dreamvm_view__, :__dreamvm_connected__, :__dreamvm_render_gen__])
    socket = Phoenix.Component.assign(socket, updates)
    socket =
      if render_gen,
        do: Phoenix.Component.assign(socket, :__dreamvm_render_gen__, render_gen),
        else: socket
    socket = Enum.reduce(streams, socket, fn
      {:stream, name, fingerprint, rows, opts}, socket ->
        reject_incompatible_stream_configure(socket, name)
        rows = for {dom_id, dynamics} <- rows, do: stream_row(dom_id, fingerprint, dynamics)
        Phoenix.LiveView.stream(socket, name, rows,
          [dom_id: &__MODULE__.__stream_dom_id__/1] ++ opts)
      {:insert, name, fingerprint, dom_id, dynamics, opts}, socket ->
        reject_incompatible_stream_configure(socket, name)
        Phoenix.LiveView.stream_insert(socket, name,
          stream_row(dom_id, fingerprint, dynamics), opts)
      {:delete, name, dom_id}, socket ->
        reject_incompatible_stream_configure(socket, name)
        Phoenix.LiveView.stream_delete_by_dom_id(socket, name, dom_id)
    end)
    socket = Enum.reduce(pushes, socket, fn {event, payload}, socket ->
      Phoenix.LiveView.push_event(socket, event, Map.new(payload))
    end)
    socket = apply_flashes(socket, flashes)
    socket = case navigation do
      nil -> socket
      {:patch, to, replace} -> Phoenix.LiveView.push_patch(socket, to: to, replace: replace)
      {:navigate, to, replace} -> Phoenix.LiveView.push_navigate(socket, to: to, replace: replace)
    end
    {reply, socket}
  end

  defp apply_flashes(socket, []), do: socket
  defp apply_flashes(socket, flashes) do
    socket = normalize_flash_containers(socket)
    Enum.reduce(flashes, socket, fn
      {kind, msg}, socket when is_binary(kind) and is_binary(msg) ->
        Phoenix.LiveView.put_flash(socket, kind, msg)
      :clear, socket ->
        clear_all_flash(socket)
      {:clear, kind}, socket when is_binary(kind) ->
        Phoenix.LiveView.clear_flash(socket, kind)
      _, socket ->
        socket
    end)
  end

  defp normalize_flash_containers(socket) do
    assigns =
      case socket.assigns do
        %{flash: %{} = _} -> socket.assigns
        %{} -> Map.put(socket.assigns, :flash, %{})
      end

    live_temp =
      case socket.private do
        %{live_temp: %{} = lt} -> lt
        _ -> %{}
      end

    live_temp =
      case live_temp do
        %{flash: %{} = _} -> live_temp
        _ -> Map.put(live_temp, :flash, %{})
      end

    private = Map.put(socket.private, :live_temp, live_temp)
    %{socket | assigns: assigns, private: private}
  end

  defp clear_all_flash(socket) do
    assign_flash =
      case socket.assigns do
        %{flash: %{} = f} -> f
        _ -> %{}
      end

    temp_flash =
      case socket.private do
        %{live_temp: %{flash: %{} = f}} -> f
        _ -> %{}
      end

    keys = Map.keys(assign_flash) ++ Map.keys(temp_flash)
    keys |> Enum.uniq() |> Enum.reduce(socket, &Phoenix.LiveView.clear_flash(&2, &1))
  end

  defp reject_incompatible_stream_configure(socket, name) do
    our_dom_id = &__MODULE__.__stream_dom_id__/1
    streams = socket.assigns[:streams] || %{}
    configured = get_in(streams, [:__configured__, name])
    configured_ok? =
      case configured do
        nil -> true
        opts when is_list(opts) -> Keyword.fetch(opts, :dom_id) in [:error, {:ok, our_dom_id}]
        _ -> false
      end
    stream_ok? =
      case Map.fetch(streams, name) do
        :error -> true
        {:ok, %{__struct__: Phoenix.LiveView.LiveStream, dom_id: ^our_dom_id}} -> true
        _ -> false
      end

    unless configured_ok? and stream_ok? do
      raise ArgumentError,
        "stream #{inspect(name)} has an incompatible :dom_id; " <>
        "DREAM owns the DOM ID mapping and stream_configure must not override it"
    end
  end

  defp stream_row(dom_id, fingerprint, dynamics),
    do: %{id: dom_id, fingerprint: fingerprint, dynamics: dynamics}

  @doc false
  def __stream_dom_id__(%{id: dom_id}), do: dom_id

  defp stream_comprehension(assigns, name, statics, fingerprint, id_slot, reloaded) do
    stream =
      case assigns do
        %{streams: %{^name => %{__struct__: Phoenix.LiveView.LiveStream} = stream}} -> stream
        %{streams: %{^name => other}} ->
          raise ArgumentError,
            "expected a Phoenix.LiveView.LiveStream for stream #{inspect(name)}, " <>
            "got: #{inspect(other)}"
        _ -> raise ArgumentError, "no stream with name #{inspect(name)} previously defined"
      end
    stream = Phoenix.LiveView.LiveStream.mark_consumable(stream)
    entries = for {dom_id, row} <- stream do
      prepared = case row do
        %{fingerprint: ^fingerprint, dynamics: dynamics} ->
          escaped_id = dom_id |> Phoenix.HTML.html_escape() |> Phoenix.HTML.safe_to_string()
          dynamics
          |> Enum.map(&prepare_dynamic(&1, reloaded))
          |> List.insert_at(id_slot, " id=\"" <> escaped_id <> "\"")
        _ -> raise ArgumentError,
               "stream #{inspect(name)} row #{inspect(dom_id)} was not rendered by its row template"
      end
      {nil, %{}, fn _vars_changed, _track -> prepared end}
    end
    Phoenix.LiveView.LiveStream.annotate_comprehension(
      %{__struct__: Phoenix.LiveView.Comprehension, static: statics, fingerprint: fingerprint,
        has_key?: false, entries: entries, stream: nil},
      stream)
  end

  defp rendered(statics, fingerprint, root, dynamic) do
    %{__struct__: Phoenix.LiveView.Rendered, static: statics, fingerprint: fingerprint,
      root: root, dynamic: dynamic, caller: :not_available}
  end

  defp prepare_dynamic({:rendered, statics, fingerprint, root, dynamics}, reloaded) do
    prepared = Enum.map(dynamics, &prepare_dynamic(&1, reloaded))
    rendered(statics, fingerprint, root, fn _track -> prepared end)
  end
  defp prepare_dynamic({:rows, statics, fingerprint, entries}, reloaded) do
    entries = Enum.map(entries, fn {key, snapshot, dynamics} ->
      prepared = Enum.map(dynamics, &prepare_dynamic(&1, reloaded))
      unchanged = List.duplicate(nil, length(prepared))
      render = fn vars_changed, track ->
        if reloaded || !track || Map.has_key?(vars_changed, :row), do: prepared, else: unchanged
      end
      {key, %{row: snapshot}, render}
    end)
    %{__struct__: Phoenix.LiveView.Comprehension, static: statics, fingerprint: fingerprint,
      has_key?: true, entries: entries, stream: nil}
  end
  defp prepare_dynamic({:static_rows, statics, fingerprint, rows}, reloaded) do
    entries = Enum.map(rows, fn dynamics ->
      prepared = Enum.map(dynamics, &prepare_dynamic(&1, reloaded))
      {nil, %{}, fn _vars_changed, _track -> prepared end}
    end)
    %{__struct__: Phoenix.LiveView.Comprehension, static: statics, fingerprint: fingerprint,
      has_key?: false, entries: entries, stream: nil}
  end
  defp prepare_dynamic(value, _reloaded) when is_binary(value) or is_nil(value), do: value
end
