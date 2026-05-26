defmodule SimpleElixirQuoted do
  use GenServer

  import Enum

  alias MyApp.Repo

  require Logger

  def start_link(opts) do
    GenServer.start_link(__MODULE__, opts)
  end

  defp init_state(opts) do
    %{opts: opts}
  end
end
