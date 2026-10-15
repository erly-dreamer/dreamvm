defmodule Tokenboard.Router do
  use Phoenix.Router
  import Phoenix.LiveView.Router
  import Plug.Conn

  pipeline :browser do
    plug(:accepts, ["html"])
    plug(Plug.Session, store: :cookie, key: "_tokenboard", signing_salt: "counter")
    plug(:fetch_session)
  end

  scope "/" do
    pipe_through(:browser)
    live("/", DreamVM.LiveView.Adapter, :index, session: %{"dreamvm_view" => "counter"})

    if Mix.env() == :test do
      live("/stock", Tokenboard.StockCounterLive, :index)
    end
  end
end
