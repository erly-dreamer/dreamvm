defmodule Tokenboard.Layouts do
  use Phoenix.Component

  def root(assigns) do
    ~H"""
    <!DOCTYPE html>
    <html lang="en">
      <head><meta charset="utf-8"/><title>Rust counter</title></head>
      <body>
        {@inner_content}
        <script src="/phoenix/phoenix.js"></script>
        <script src="/liveview/phoenix_live_view.js"></script>
        <script>
          window.liveSocket = new LiveView.LiveSocket("/live", Phoenix.Socket, {
            params: {_csrf_token: ""}
          });
          window.liveSocket.connect();
        </script>
      </body>
    </html>
    """
  end
end
