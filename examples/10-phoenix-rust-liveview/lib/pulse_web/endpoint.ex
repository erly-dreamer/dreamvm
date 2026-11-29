defmodule PulseWeb.Endpoint do
  # A standard Phoenix endpoint: signed session cookies, the LiveView
  # WebSocket at /live, Phoenix's own JavaScript, then the router.
  use Phoenix.Endpoint, otp_app: :pulse

  @session_options [store: :cookie, key: "_pulse_key", signing_salt: "pulse-session"]

  socket "/live", Phoenix.LiveView.Socket, websocket: [connect_info: [session: @session_options]]

  plug Plug.Static, at: "/phoenix", from: {:phoenix, "priv/static"}, only: ["phoenix.js"]

  plug Plug.Static,
    at: "/liveview",
    from: {:phoenix_live_view, "priv/static"},
    only: ["phoenix_live_view.js"]

  plug Plug.Session, @session_options
  plug PulseWeb.Router
end
