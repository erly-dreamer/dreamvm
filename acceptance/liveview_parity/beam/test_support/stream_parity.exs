Code.ensure_loaded!(DreamVM.LiveView.Adapter)

# Mock the DREAM NIF to return canned stream op sequences so we can exercise
# the adapter's real finish/apply_streams path against real Phoenix.LiveView
# without a running VM.
defmodule :dreamvm_liveview do
  @fp 12345

  def mount(_key, _params, _session, _connect, _assigns, _connected) do
    {:ready, nil, %{}, [], nil, 1, [], []}
  end

  def handle_event(_key, event, _payload, _assigns) do
    case event do
      "init" ->
        {:ready, nil, %{}, [], nil, 1, [],
         [{:stream, :items, @fp, [{"row-1", ["Alice"]}, {"row-2", ["Bob"]}], []}]}

      "append_limited" ->
        {:ready, nil, %{}, [], nil, 1, [],
         [{:stream, :items, @fp, [{"row-3", ["Carol"]}], [limit: 2]}]}

      "prepend" ->
        {:ready, nil, %{}, [], nil, 1, [],
         [{:stream, :items, @fp, [{"row-0", ["Zara"]}], [at: 0]}]}

      "insert_one" ->
        {:ready, nil, %{}, [], nil, 1, [],
         [{:insert, :items, @fp, "row-4", ["Dave"], [at: 1, limit: -3, update_only: true]}]}

      "nested" ->
        rows = {:rows, ["<span>", "</span>"], 54321, [{"part", :snapshot, ["Nested"]}]}
        {:ready, nil, %{}, [], nil, 1, [],
         [{:stream, :items, @fp, [{"row-nested", [rows]}], []}]}

      "escaped_id" ->
        {:ready, nil, %{}, [], nil, 1, [],
         [{:stream, :items, @fp, [{"row-&\"", ["Escaped"]}], []}]}

      "delete" ->
        {:ready, nil, %{}, [], nil, 1, [],
         [{:delete, :items, "row-2"}]}

      "reset" ->
        {:ready, nil, %{}, [], nil, 1, [],
         [{:stream, :items, @fp, [{"row-10", ["Reset"]}], [reset: true]}]}

      "empty_reset" ->
        {:ready, nil, %{}, [], nil, 1, [],
         [{:stream, :items, @fp, [], [reset: true]}]}

      "two_streams" ->
        {:ready, nil, %{}, [], nil, 1, [],
         [{:stream, :items, @fp, [{"row-a", ["A"]}], []},
          {:stream, :other, @fp, [{"o-1", ["X"]}], []}]}

      _ ->
        {:ready, nil, %{}, [], nil, 1, [], []}
    end
  end

  def handle_info(_key, _message, _assigns) do
    {:ready, nil, %{}, [], nil, 1, [], []}
  end

  def template_paired(_key, _gen), do: {["<ul id=\"items\" phx-update=\"stream\">", "</ul>"], 0, false}

  def render_dynamics_paired(_key, assigns, track, _gen) do
    if assigns[:probe_tracking], do: send(self(), {:tracking, track})
    if track and is_map(assigns[:__changed__]) and
         not Map.has_key?(assigns.__changed__, :streams) do
      [nil]
    else
      [{:stream, :items, ["<li", ">", "</li>"], @fp, 0}]
    end
  end
end

defmodule StreamParity do
  @moduledoc false

  def run do
    IO.puts("STREAM_PARITY_START")

    test_initial_stream_rows()
    test_append_with_limit()
    test_prepend()
    test_single_insert()
    test_delete()
    test_reset_with_rows()
    test_empty_reset()
    test_two_streams_in_one_callback()
    test_dom_id_identity()
    test_configured_streams()
    test_invalid_stream_value()
    test_reload_propagates_into_nested_rows()

    IO.puts("STREAM_PARITY_PASS")
  end

  defp make_socket(assigns, private \\ %{}) do
    base = %{
      __changed__: %{},
      __dreamvm_view__: "test",
      __dreamvm_connected__: true,
      __dreamvm_render_gen__: 1
    }

    private = Map.put_new(private, :lifecycle, %Phoenix.LiveView.Lifecycle{})

    %Phoenix.LiveView.Socket{
      id: "test",
      endpoint: nil,
      view: __MODULE__,
      parent_pid: nil,
      root_pid: nil,
      router: nil,
      assigns: Map.merge(base, assigns),
      private: private,
      transport_pid: self(),
      redirected: nil,
      host_uri: %URI{scheme: "http", host: "localhost", port: 4000}
    }
  end

  defp init_socket do
    socket = make_socket(%{flash: %{}})
    {:noreply, socket} = DreamVM.LiveView.Adapter.handle_event("init", %{}, socket)
    socket
  end

  defp insert_ids(%Phoenix.LiveView.LiveStream{inserts: inserts}) do
    {ids, _} =
      for {id, _, _, _, _} <- inserts, reduce: {[], MapSet.new()} do
        {acc, seen} ->
          if MapSet.member?(seen, id), do: {acc, seen}, else: {[id | acc], MapSet.put(seen, id)}
      end
    ids
  end

  defp delete_ids(%Phoenix.LiveView.LiveStream{deletes: deletes}), do: deletes

  defp test_initial_stream_rows do
    socket = init_socket()
    stream = socket.assigns.streams[:items]
    true = match?(%Phoenix.LiveView.LiveStream{}, stream)
    ids = insert_ids(stream)
    true = ids == ["row-1", "row-2"]
    IO.puts("  initial_stream_rows: ok")
  end

  defp test_append_with_limit do
    socket = init_socket()
    {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("append_limited", %{}, socket)
    stream = result.assigns.streams[:items]
    %Phoenix.LiveView.LiveStream{inserts: [{"row-3", -1, _, 2, false} | _], reset?: false} = stream
    IO.puts("  append_with_limit: ok")
  end

  defp test_prepend do
    socket = init_socket()
    {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("prepend", %{}, socket)
    stream = result.assigns.streams[:items]
    %Phoenix.LiveView.LiveStream{inserts: [{"row-0", 0, _, nil, false} | _], reset?: false} = stream
    IO.puts("  prepend: ok")
  end

  defp test_single_insert do
    socket = init_socket()
    {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("insert_one", %{}, socket)
    stream = result.assigns.streams[:items]
    %Phoenix.LiveView.LiveStream{inserts: [{"row-4", 1, _, -3, true} | _], reset?: false} = stream
    IO.puts("  single_insert: ok")
  end

  defp test_delete do
    socket = init_socket()
    {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("delete", %{}, socket)
    stream = result.assigns.streams[:items]
    deleted = delete_ids(stream)
    true = "row-2" in deleted
    IO.puts("  delete: ok")
  end

  defp test_reset_with_rows do
    socket = init_socket()
    {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("reset", %{}, socket)
    stream = result.assigns.streams[:items]
    %Phoenix.LiveView.LiveStream{inserts: [{"row-10", -1, _, nil, false} | _], reset?: true} = stream
    IO.puts("  reset_with_rows: ok")
  end

  defp test_empty_reset do
    socket = init_socket()
    {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("empty_reset", %{}, socket)
    stream = result.assigns.streams[:items]
    %Phoenix.LiveView.LiveStream{reset?: true} = stream
    IO.puts("  empty_reset: ok")
  end

  defp test_two_streams_in_one_callback do
    socket = init_socket()
    {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("two_streams", %{}, socket)
    items_ids = insert_ids(result.assigns.streams[:items])
    other_ids = insert_ids(result.assigns.streams[:other])
    true = "row-a" in items_ids
    true = "o-1" in other_ids
    IO.puts("  two_streams_in_one_callback: ok")
  end

  defp test_dom_id_identity do
    socket = init_socket()
    {:noreply, socket} = DreamVM.LiveView.Adapter.handle_event("escaped_id", %{}, socket)
    stream = socket.assigns.streams.items
    rendered = DreamVM.LiveView.Adapter.render(socket.assigns)
    [%Phoenix.LiveView.Comprehension{stream: [ref, tracked, []]}] = rendered.dynamic.(true)
    ^ref = stream.ref
    tracked_ids = Enum.map(tracked, &hd/1)

    html = rendered |> Phoenix.HTML.Safe.to_iodata() |> IO.iodata_to_binary()
    html_rows = for [_, id, body] <- Regex.scan(~r/<li id="([^"]+)">([^<]+)<\/li>/, html),
      do: {id, body}
    row_ids = Enum.map(html_rows, &elem(&1, 0))
    true = Enum.sort(row_ids) == Enum.sort(Enum.map(tracked_ids, &escape/1))
    true = Enum.sort(tracked_ids) == Enum.sort(insert_ids(stream))
    [{"row-1", "Alice"}, {"row-2", "Bob"}, {"row-&amp;&quot;", "Escaped"}] = html_rows
    IO.puts("  dom_id_identity: ok")
  end

  defp escape(id), do: id |> Phoenix.HTML.html_escape() |> Phoenix.HTML.safe_to_string()

  defp test_configured_streams do
    callback = &DreamVM.LiveView.Adapter.__stream_dom_id__/1

    for opts <- [[], [dom_id: callback]] do
      socket = make_socket(%{flash: %{}}) |> Phoenix.LiveView.stream_configure(:items, opts)
      {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("init", %{}, socket)
      %{dom_id: ^callback} = result.assigns.streams.items
      ["row-1", "row-2"] = insert_ids(result.assigns.streams.items)
    end

    configured = make_socket(%{flash: %{}})
      |> Phoenix.LiveView.stream_configure(:items, dom_id: fn _ -> "custom-id" end)
    existing = make_socket(%{flash: %{}})
      |> Phoenix.LiveView.stream(:items, [%{id: "foreign"}])

    for socket <- [configured, existing] do
      assert_argument_error("incompatible :dom_id", fn ->
        DreamVM.LiveView.Adapter.handle_event("init", %{}, socket)
      end)
    end
    IO.puts("  configured_streams: ok")
  end

  defp test_invalid_stream_value do
    socket = make_socket(%{streams: %{items: []}})
    assert_argument_error("expected a Phoenix.LiveView.LiveStream", fn ->
      DreamVM.LiveView.Adapter.render(socket.assigns).dynamic.(false)
    end)
    IO.puts("  invalid_stream_value: ok")
  end

  defp test_reload_propagates_into_nested_rows do
    {:noreply, socket} = DreamVM.LiveView.Adapter.handle_event("nested", %{}, make_socket(%{}))
    for reloaded <- [false, true] do
      changed = if reloaded, do: %{__dreamvm_render_gen__: 1}, else: %{streams: true}
      assigns = Map.merge(socket.assigns, %{__changed__: changed, probe_tracking: true})
      [%Phoenix.LiveView.Comprehension{entries: [{_, _, row}]}] =
        DreamVM.LiveView.Adapter.render(assigns).dynamic.(true)
      expected_tracking = not reloaded
      receive do
        {:tracking, ^expected_tracking} -> :ok
      after
        0 -> raise "unexpected change tracking after reload"
      end
      [~s( id="row-nested"), %Phoenix.LiveView.Comprehension{entries: [{_, _, nested}]}] =
        row.(%{}, true)
      expected = if reloaded, do: "Nested", else: nil
      [^expected] = nested.(%{}, true)
    end
    IO.puts("  reload_propagation: ok")
  end

  defp assert_argument_error(message, fun) do
    fun.()
    raise "expected an ArgumentError containing #{inspect(message)}"
  rescue
    error in ArgumentError ->
      true = String.contains?(Exception.message(error), message)
  end
end

StreamParity.run()
