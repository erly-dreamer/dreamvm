# The DREAM-shipped generic LiveView adapter.
#
# One module serves every registered Rust view: Phoenix invokes the
# LiveView behaviour callbacks here, and each callback delegates to the
# :dreamvm_liveview dispatch module (Rust `#[bif]`s; see
# docs/design/rust-liveview.md). The app developer writes no Elixir; a
# route selects its Rust view through the session:
#
#   live "/counter", DreamVM.LiveView.Adapter,
#     session: %{"dreamvm_view" => "counter"}
#
# This module exists because DREAM has no native closures: the
# Rendered.dynamic fun must be minted by BEAM code (native module export,
# layer 3). Everything else it does is delegate:
#
#   * assign semantics go through Phoenix.Component.assign/3 so
#     __changed__ bookkeeping stays Phoenix-owned and version-exact
#     (assign/3 no-ops on an equal value);
#   * __live__/0 goes through Phoenix.LiveView.__live__/1 so the
#     view-config shape stays version-exact.
#
# Deliberately NOT `use Phoenix.LiveView`: every Phoenix call here is a
# plain runtime remote call, so this file compiles with the pinned elixirc
# alone (no Hex dependencies) and the committed fixture stays decoupled
# from the pinned phoenix_live_view version.
defmodule DreamVM.LiveView.Adapter do
  @doc false
  def __live__ do
    Phoenix.LiveView.__live__([])
  end

  def mount(params, session, socket) do
    view_key = Map.fetch!(session, "dreamvm_view")
    assigns = :dreamvm_liveview.mount(view_key, params, session)

    socket =
      merge_assigns(
        socket,
        Map.put(assigns, :__dreamvm_view__, view_key)
      )

    {:ok, socket}
  end

  def render(assigns) do
    view_key = Map.fetch!(assigns, :__dreamvm_view__)
    {statics, fingerprint, root} = :dreamvm_liveview.template(view_key)

    dynamic = fn track_changes ->
      :dreamvm_liveview.render_dynamics(view_key, assigns, track_changes)
    end

    %{
      __struct__: Phoenix.LiveView.Rendered,
      static: statics,
      dynamic: dynamic,
      fingerprint: fingerprint,
      root: root,
      caller: :not_available
    }
  end

  def handle_event(event, payload, socket) do
    case :dreamvm_liveview.handle_event(view_key(socket), event, payload, socket.assigns) do
      {nil, new_assigns} ->
        {:noreply, merge_assigns(socket, new_assigns)}

      {reply, new_assigns} ->
        {:reply, reply, merge_assigns(socket, new_assigns)}
    end
  end

  def handle_info(msg, socket) do
    new_assigns = :dreamvm_liveview.handle_info(view_key(socket), msg, socket.assigns)
    {:noreply, merge_assigns(socket, new_assigns)}
  end

  # Merge Rust-returned assigns through Phoenix.Component.assign/3, which
  # no-ops when a value is unchanged and records __changed__ otherwise.
  defp merge_assigns(socket, assigns) do
    Enum.reduce(assigns, socket, fn {key, value}, acc ->
      Phoenix.Component.assign(acc, key, value)
    end)
  end

  defp view_key(socket) do
    Map.fetch!(socket.assigns, :__dreamvm_view__)
  end
end
