defmodule DreamAcceptanceWeb.Router do
  @moduledoc """
  Router for the acceptance app. Routes the root to a single LiveView so the
  3-node harness has a live page to drive PubSub/Presence assertions against.
  """

  use Phoenix.Router
  import Phoenix.LiveView.Router
  import Phoenix.LiveDashboard.Router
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

  # Plain JSON API pipeline -- exercises the non-LiveView Plug path:
  # Plug.Parsers (JSON decode via Jason), content negotiation, and the
  # Phoenix `:json` formatter. Drives FeatureController.
  pipeline :api do
    plug :accepts, ["json"]

    plug Plug.Parsers,
      parsers: [:json],
      pass: ["application/json"],
      json_decoder: Jason
  end

  scope "/", DreamAcceptanceWeb do
    pipe_through :browser

    live "/", PageLive, :index

    # The v0.8 Tokenboard acceptance demo (docs/rust-interop/09-acceptance.md).
    # Driven by crates/dreamvm-acceptance/tests/tokenboard_seams.rs.
    live "/tokenboard", TokenboardLive, :index
  end

  # Phoenix LiveDashboard. The OS-data page (`/dashboard/os_mon`) renders the
  # os_mon-backed CPU / memory / disk metrics that `dreamvm-bif-os-mon` serves
  # natively from /proc. The page fetches its metrics during `mount/2` (run on
  # the dead/static HTTP render too), so a plain GET produces fully-rendered
  # metrics -- no live socket needed. Driven by
  # `crates/dreamvm-acceptance/tests/live_dashboard_os_data.rs`.
  scope "/" do
    pipe_through :browser

    live_dashboard "/dashboard"
  end

  scope "/api", DreamAcceptanceWeb do
    pipe_through :api

    get "/feature", FeatureController, :show
    post "/echo", FeatureController, :echo
    get "/boom", FeatureController, :boom
    # Phase-0.5 mixed-workload endpoint: compute + GC + JSON serialize + ETS
    # on one request path (ADR 0019 aggregate-application gate).
    get "/work", FeatureController, :work
  end
end
