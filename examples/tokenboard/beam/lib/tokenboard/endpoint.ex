defmodule Tokenboard.Endpoint do
  use Phoenix.Endpoint, otp_app: :tokenboard
  socket("/live", Phoenix.LiveView.Socket, longpoll: true)
  plug(Plug.Static, at: "/phoenix", from: {:phoenix, "priv/static"}, only: ["phoenix.js"])

  plug(Plug.Static,
    at: "/liveview",
    from: {:phoenix_live_view, "priv/static"},
    only: ["phoenix_live_view.js"]
  )

  plug(Tokenboard.Router)
end
