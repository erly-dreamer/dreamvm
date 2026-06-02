defmodule DreamAcceptanceWeb.Router do
  @moduledoc """
  Router for the acceptance app. Routes the root to a single LiveView so the
  3-node harness has a live page to drive PubSub/Presence assertions against.
  """

  use Phoenix.Router
  import Phoenix.LiveView.Router
  import Plug.Conn

  pipeline :browser do
    plug :accepts, ["html"]
    # LiveView.Plug:call/2 reads conn.private[:plug_session]; without a
    # session fetched plug the static render path raises ArgumentError
    # on conn.get_session/1. The cookie store is the minimal in-memory
    # backing that exercises the seam end-to-end.
    plug Plug.Session,
      store: :cookie,
      key: "_dream_acceptance_session",
      signing_salt: "acceptance"
    plug :fetch_session
  end

  scope "/", DreamAcceptanceWeb do
    pipe_through :browser

    live "/", PageLive, :index
  end
end
