defmodule PortedNif.Native do
  @moduledoc false
  @on_load :load_nif
  @vsn "0.1.0"

  def load_nif do
    :ported_nif
    |> :code.priv_dir()
    |> :filename.join(~c"libported_nif")
    |> :erlang.load_nif(0)
  end

  def checksum(_binary), do: :erlang.nif_error(:nif_not_loaded)
  def noop(), do: :erlang.nif_error(:nif_not_loaded)
  def scale(_values, _factor), do: :erlang.nif_error(:nif_not_loaded)
  def tag(_label, _number), do: :erlang.nif_error(:nif_not_loaded)
  def status(_which), do: :erlang.nif_error(:nif_not_loaded)
  def echo_atom(_atom), do: :erlang.nif_error(:nif_not_loaded)
  def classify(_n), do: :erlang.nif_error(:nif_not_loaded)
  def heavy_sum(_values), do: :erlang.nif_error(:nif_not_loaded)
end
