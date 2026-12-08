Code.ensure_loaded!(DreamVM.LiveView.Adapter)

# Mock the DREAM NIF to return canned flash op sequences so we can exercise
# the adapter's real finish/apply_flashes/normalize_flash_containers path
# against real Phoenix.LiveView without a running VM.
defmodule :dreamvm_liveview do
  def mount(_key, _params, _session, _connect, _assigns, _connected) do
    {:ready, nil, %{}, [], nil, 1, [], []}
  end

  def handle_event(_key, event, _payload, _assigns) do
    case event do
      "put_flash" ->
        {:ready, nil, %{}, [], nil, 1, [{"info", "hello"}], []}

      "keyed_clear" ->
        {:ready, nil, %{}, [], nil, 1, [{:clear, "error"}], []}

      "clear_all" ->
        {:ready, nil, %{}, [], nil, 1, [:clear], []}

      "put_clear_put" ->
        {:ready, nil, %{}, [], {:navigate, "/next", false}, 1,
         [{"info", "first"}, :clear, {"info", "final"}], []}

      _ ->
        {:ready, nil, %{}, [], nil, 1, [], []}
    end
  end

  def handle_info(_key, _message, _assigns) do
    {:ready, nil, %{}, [], nil, 1, [{"info", "from_info"}], []}
  end

  def template_paired(_key, _gen), do: {[""], 0, false}
  def render_dynamics_paired(_key, _assigns, _track, _gen), do: []
end

defmodule FlashParity do
  @moduledoc false

  def run do
    IO.puts("FLASH_PARITY_START")

    test_nil_flash_normalization()
    test_missing_live_temp()
    test_clear_private_only_key()
    test_put_clear_put_navigate()

    IO.puts("FLASH_PARITY_PASS")
  end

  defp make_socket(assigns, private) do
    base = %{
      __changed__: %{},
      __dreamvm_view__: "test",
      __dreamvm_connected__: true,
      __dreamvm_render_gen__: 1
    }

    %{
      __struct__: Phoenix.LiveView.Socket,
      id: "test",
      endpoint: nil,
      view: __MODULE__,
      parent_pid: nil,
      root_pid: nil,
      router: nil,
      assigns: Map.merge(base, assigns),
      private: private,
      transport_pid: self(),
      fingerprints: {nil, %{}},
      redirected: nil,
      host_uri: %URI{scheme: "http", host: "localhost", port: 4000}
    }
  end

  defp test_nil_flash_normalization do
    socket = make_socket(%{flash: nil}, %{})
    {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("put_flash", %{}, socket)
    "hello" = result.assigns.flash["info"]
    IO.puts("  nil_flash_normalization: ok")
  end

  defp test_missing_live_temp do
    socket = make_socket(%{flash: %{}}, %{})
    {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("put_flash", %{}, socket)
    "hello" = result.assigns.flash["info"]
    IO.puts("  missing_live_temp: ok")
  end

  defp test_clear_private_only_key do
    # clear_all removes all keys from both containers
    socket = make_socket(%{flash: %{"info" => "hi"}}, %{live_temp: %{flash: %{"error" => "stale"}}})
    {:noreply, r1} = DreamVM.LiveView.Adapter.handle_event("clear_all", %{}, socket)
    true = r1.assigns.flash == %{}
    true = r1.private.live_temp.flash == %{}

    # keyed_clear removes "error" present only in private.live_temp.flash
    socket =
      make_socket(%{flash: %{"info" => "keep"}}, %{
        live_temp: %{flash: %{"error" => "temp_err"}}
      })

    {:noreply, r2} = DreamVM.LiveView.Adapter.handle_event("keyed_clear", %{}, socket)
    nil = Map.get(r2.assigns.flash, "error")
    "keep" = r2.assigns.flash["info"]
    nil = Map.get(r2.private.live_temp.flash, "error")
    IO.puts("  clear_private_only_key: ok")
  end

  defp test_put_clear_put_navigate do
    socket =
      make_socket(%{flash: %{"error" => "old"}}, %{
        live_temp: %{flash: %{"warn" => "old_temp"}}
      })

    {:noreply, result} = DreamVM.LiveView.Adapter.handle_event("put_clear_put", %{}, socket)
    true = result.assigns.flash == %{"info" => "final"}
    true = result.private.live_temp.flash == %{"info" => "final"}
    {:live, :redirect, %{to: "/next", kind: :push}} = result.redirected
    IO.puts("  put_clear_put_navigate: ok")
  end
end

FlashParity.run()
