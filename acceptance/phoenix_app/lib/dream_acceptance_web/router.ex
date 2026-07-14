defmodule DreamAcceptanceWeb.Router do
  @moduledoc """
  Browser, LiveDashboard, and JSON routes for the acceptance application.
  """

  use Phoenix.Router
  import Phoenix.LiveView.Router
  import Phoenix.LiveDashboard.Router
  import Plug.Conn

  pipeline :browser do
    plug(:accepts, ["html"])
    # LiveView's static render reads the session before the socket connects.
    # A signed cookie is enough for the fixture; it needs no server-side store.
    plug(Plug.Session,
      store: :cookie,
      key: "_dream_acceptance_session",
      signing_salt: "acceptance"
    )

    plug(:fetch_session)
  end

  # Keep a plain Plug pipeline alongside LiveView so the suite also covers
  # JSON parsing, content negotiation, and controller responses.
  pipeline :api do
    plug(:accepts, ["json"])

    plug(Plug.Parsers,
      parsers: [:json],
      pass: ["application/json"],
      json_decoder: Jason
    )
  end

  scope "/", DreamAcceptanceWeb do
    pipe_through(:browser)

    live("/", PageLive, :index)

    # See docs/rust-interop/09-acceptance.md for the Tokenboard walkthrough.
    live("/tokenboard", TokenboardLive, :index)
  end

  # The OS-data page reads the CPU, memory, and disk metrics supplied by
  # dreamvm-bif-os-mon. LiveDashboard fetches them during the static mount, so
  # the test can inspect a normal HTTP response without opening a live socket.
  scope "/" do
    pipe_through(:browser)

    live_dashboard("/dashboard")
  end

  scope "/api", DreamAcceptanceWeb do
    pipe_through(:api)

    get("/feature", FeatureController, :show)
    get("/reload", FeatureController, :reload)
    post("/echo", FeatureController, :echo)
    get("/boom", FeatureController, :boom)
    # One bounded request combines computation, allocation, JSON, and ETS.
    get("/work", FeatureController, :work)
  end
end
