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

    # See docs/reference/rust-sdk/acceptance.md for the Tokenboard walkthrough.
    live("/tokenboard", TokenboardLive, :index)
  end

  # The Rust counter LiveView (dreamvm-tokenboard-liveview). One generic
  # DREAM-shipped adapter module serves every registered Rust view; the route
  # selects its view through the live_session session map (`live/4` itself
  # accepts no :session option). The adapter `.beam` ships inside the DREAM
  # runtime and is loaded at application start (see
  # DreamAcceptance.Application), so it is deliberately not compiled into
  # this app. This scope has no alias: the adapter module name must not be
  # scoped under DreamAcceptanceWeb.
  scope "/" do
    pipe_through(:browser)

    live_session :dreamvm_counter, session: %{"dreamvm_view" => "counter"} do
      live("/counter", DreamVM.LiveView.Adapter)
    end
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
