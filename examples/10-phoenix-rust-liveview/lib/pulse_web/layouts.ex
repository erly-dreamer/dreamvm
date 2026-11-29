defmodule PulseWeb.Layouts do
  # The HTML page around the dashboard: styles, Phoenix's JavaScript client,
  # and a listener for the `pulse-updated` event the Rust view pushes.
  use Phoenix.Component

  def root(assigns) do
    ~H"""
    <!DOCTYPE html>
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <meta name="csrf-token" content={Phoenix.Controller.get_csrf_token()} />
        <title>Pulse</title>
        <style>
          body { font-family: sans-serif; margin: 2rem; }
          td, th { padding: 0.25rem 0.75rem; text-align: left; }
          .degraded { color: #b3261e; font-weight: bold; }
          svg rect { fill: #4a78c2; }
        </style>
      </head>
      <body>
        {@inner_content}
        <script src="/phoenix/phoenix.js"></script>
        <script src="/liveview/phoenix_live_view.js"></script>
        <script>
          const csrfToken = document.querySelector("meta[name='csrf-token']").content;
          new LiveView.LiveSocket("/live", Phoenix.Socket, {params: {_csrf_token: csrfToken}}).connect();
          window.addEventListener("phx:pulse-updated", (e) => console.log("pulse-updated", e.detail));
        </script>
      </body>
    </html>
    """
  end
end

defmodule PulseWeb.ErrorHTML do
  # Plain error pages, such as "Internal Server Error". Tests still see the
  # original exception.
  def render(template, _assigns), do: Phoenix.Controller.status_message_from_template(template)
end
