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

    live_session :default do
      live("/", Tokenboard.CounterLive, :index, as: :rust_counter)
      live("/structure", Tokenboard.StructuralLive, :index, as: :rust_structure)
      live("/structure-next", Tokenboard.StructuralLive, :next, as: :rust_structure_next)
    end

    if Mix.env() == :test do
      live_session :host_first, session: %{"dreamvm_view" => "host_fixture_first"} do
        live("/host-first", DreamVM.LiveView.Adapter, :index, as: :host_first)
      end

      live_session :host_second, session: %{"dreamvm_view" => "host_fixture_second"} do
        live("/host-second", DreamVM.LiveView.Adapter, :index, as: :host_second)
      end

      live_session :leaf, session: %{"dreamvm_view" => "leaf_contract"} do
        live("/leaf", DreamVM.LiveView.Adapter, :index, as: :leaf)
      end

      live("/stock", Tokenboard.StockCounterLive, :index)
      live("/stock-structure", Tokenboard.StockStructuralLive, :index)
      live("/stock-structure-next", Tokenboard.StockStructuralLive, :next)
    end
  end
end
