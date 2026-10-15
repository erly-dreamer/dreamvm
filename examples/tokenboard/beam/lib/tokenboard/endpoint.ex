defmodule Tokenboard.Endpoint do
  use Phoenix.Endpoint, otp_app: :tokenboard
  socket("/live", Phoenix.LiveView.Socket)
  plug(Tokenboard.Router)
end
