defmodule DreamAcceptanceWeb.Endpoint do
  @moduledoc """
  Phoenix endpoint for the acceptance app.

  Skeleton-stage: the endpoint and a single LiveView (see `page_live.ex`)
  give the acceptance harness a real Phoenix surface to boot. The socket /
  router wiring is deliberately thin here; G1 expands it to exercise
  Phoenix.PubSub + Phoenix.Presence across the 3-node cluster.
  """

  use Phoenix.Endpoint, otp_app: :dream_acceptance

  socket "/live", Phoenix.LiveView.Socket
  socket "/socket", DreamAcceptanceWeb.UserSocket, websocket: true, longpoll: false

  plug DreamAcceptanceWeb.Router
end
