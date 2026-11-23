# Independent ordinary HEEx producer; no DREAM descriptors are shared here.
defmodule Tokenboard.StockStructuralLive do
  use Phoenix.LiveView

  def mount(_, _, socket) do
    {:ok,
     assign(socket,
       owner: List.to_string(:erlang.pid_to_list(self())),
       disabled: false,
       label: "<Rust & Phoenix>",
       draft: "initial",
       route: "default",
       opaque_destination: "/",
       opaque_value: "",
       opaque_fragment: "",
       detail: %{label: "detail & safe"},
       rows: [row(1), row(2)],
       notice: 0,
       nested_label: "",
       nested_count: 0,
       nested_note: "absent",
       x: 3.5,
       translation: "translate(2 4)",
       view_box: "0 0 100 50"
     )}
  end

  defp row(n),
    do: %{key: n, id: "row-#{n}", label: "row #{n}", input_id: "input-#{n}", draft: "draft #{n}"}

  def handle_params(params, uri, socket) do
    parsed = URI.parse(uri)

    destination =
      (parsed.path || "/") <>
        if(parsed.query, do: "?" <> parsed.query, else: "") <>
        if(parsed.fragment, do: "#" <> parsed.fragment, else: "")

    {:noreply,
     assign(socket,
       route: Map.get(params, "tab", "default"),
       opaque_destination: if(Map.has_key?(params, "opaque\\key"), do: destination, else: "/"),
       opaque_value: Map.get(params, "opaque\\key", ""),
       opaque_fragment: parsed.fragment || ""
     )}
  end

  def handle_event(
        "nested",
        %{"draft" => %{"label" => label, "limits" => %{"count" => count}} = draft},
        socket
      ) do
    {count, ""} = Integer.parse(count)
    true = byte_size(label) <= 256 and count >= 1 and count <= 10

    {:noreply,
     assign(socket,
       nested_label: label,
       nested_count: count,
       nested_note: Map.get(draft, "note", "absent")
     )}
  end

  def handle_event("toggle", _, socket),
    do: {:noreply, assign(socket, :disabled, !socket.assigns.disabled)}

  def handle_event("detail", _, socket),
    do:
      {:noreply,
       assign(
         socket,
         :detail,
         if(socket.assigns.detail, do: nil, else: %{label: "detail & safe"})
       )}

  def handle_event("reorder", _, socket), do: {:noreply, update(socket, :rows, &Enum.reverse/1)}
  def handle_event("insert", _, socket), do: {:noreply, update(socket, :rows, &[row(3) | &1])}

  def handle_event("delete", _, socket),
    do: {:noreply, update(socket, :rows, &Enum.reject(&1, fn row -> row.key == 1 end))}

  def handle_event("edit", %{"value" => value}, socket) when byte_size(value) <= 256,
    do: {:noreply, assign(socket, :draft, value)}

  def handle_event("host", %{"value" => value}, socket) when byte_size(value) <= 256 do
    {:reply, %{accepted: true}, assign(socket, :label, "host: " <> value)}
  end

  def handle_event("patch", _, socket),
    do: {:noreply, push_patch(socket, to: "/stock-structure?tab=details")}

  def handle_event("opaque_patch", %{"destination" => destination}, socket),
    do: {:noreply, push_patch(socket, to: destination)}

  def handle_event("opaque_navigate", %{"destination" => destination}, socket),
    do: {:noreply, push_navigate(socket, to: destination)}

  def handle_event("navigate", _, socket),
    do: {:noreply, push_navigate(socket, to: "/stock-structure-next")}

  def handle_info(:tick, socket), do: {:noreply, update(socket, :notice, &(&1 + 1))}

  defp detail(assigns), do: ~H|<aside id="detail">{@label}</aside>|

  defp shape(assigns),
    do: ~H|<g transform={@translation}><rect x={@x} y="0" width="10" height="10"/></g>|

  def render(assigns) do
    ~H|<section id="structure"><div id="structure-owner">{@owner}</div><button id="toggle" disabled={@disabled} phx-click="toggle">Toggle</button><button id="availability" phx-click="toggle">Availability</button><div id="label">{@label}</div><form id="form" phx-change="edit" phx-submit="host"><input id="draft" name="value" value={@draft}><button>Submit</button></form><div id="route">{@route}</div><a id="opaque-link" href={@opaque_destination}>Selected identity</a><form id="opaque-action" action={@opaque_destination}></form><pre id="opaque-value">{@opaque_value}</pre><span id="opaque-fragment">{@opaque_fragment}</span><form id="opaque-patch" phx-submit="opaque_patch"><input name="destination"><button>Patch identity</button></form><form id="opaque-navigate" phx-submit="opaque_navigate"><input name="destination"><button>Navigate identity</button></form><.detail :if={@detail} label={@detail.label}/><ul id="rows"><li :for={row <- @rows} :key={row.key} id={row.id}><span>{row.label}</span><input id={row.input_id} name="row" value={row.draft}></li></ul><div id="notice">{@notice}</div><svg viewBox={@view_box}><title>{@label}</title><.shape x={@x} translation={@translation}/><g id="svg-rows"><g :for={row <- @rows} :key={row.key} id={"svg-" <> row.id}><a href="/structure?selected=diagram"><title>{@label <> ": " <> row.label}</title><circle r="4"/><text>{@label <> ": " <> row.label}</text></a></g></g></svg><form id="nested-form" phx-submit="nested"><label>Nested label <input id="nested-label" name="draft[label]" required="required" maxlength="256"></label><label>Nested count <input id="nested-count" name="draft[limits][count]" type="number" min="1" max="10" value="2" required="required"></label><label><input id="nested-note" type="checkbox" name="draft[note]" value="remember">Remember</label><button>Submit nested form</button></form><span id="nested-result">{@nested_label}</span><span id="nested-result-count">{@nested_count}</span><span id="nested-result-note">{@nested_note}</span><button phx-click="detail">Detail</button><button phx-click="reorder">Reorder</button><button phx-click="insert">Insert</button><button phx-click="delete">Delete</button><button phx-click="patch">Patch</button><button phx-click="navigate">Navigate</button></section>|
  end
end

# Test-only observation uses the original Phoenix socket and both real renderers.
# It never synthesizes Rendered/Comprehension values or owns application state.
defmodule Tokenboard.StructuralProbe do
  def html(pid) do
    %{socket: socket} = :sys.get_state(pid)
    assigns = Map.put(socket.assigns, :__changed__, nil)

    socket.view.render(assigns)
    |> Phoenix.HTML.Safe.to_iodata()
    |> IO.iodata_to_binary()
    |> Base.encode64()
  end
end
