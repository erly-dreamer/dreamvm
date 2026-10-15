defmodule Tokenboard.Router do
  use Phoenix.Router
  import Phoenix.LiveView.Router
  import Plug.Conn
  import Phoenix.Controller, only: [put_root_layout: 2, accepts: 2]

  pipeline :browser do
    plug(:accepts, ["html"])
    plug(Plug.Session, store: :cookie, key: "_tokenboard", signing_salt: "counter")
    plug(:fetch_session)
    plug(:put_root_layout, {Tokenboard.Layouts, :root})
  end

  scope "/" do
    pipe_through(:browser)

    live_session :rust_counter, session: %{"dreamvm_view" => "counter"} do
      live("/", DreamVM.LiveView.Adapter, :index, as: :rust_counter)
    end

    if Mix.env() == :test do
      live("/stock", Tokenboard.StockCounterLive, :index)
    end
  end
end
