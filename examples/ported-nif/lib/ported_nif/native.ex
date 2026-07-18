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
  def dirty_fallible(_n), do: :erlang.nif_error(:nif_not_loaded)
  def consume_full_timeslice(), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_consume_full_timeslice(), do: :erlang.nif_error(:nif_not_loaded)
  def big_double(_n), do: :erlang.nif_error(:nif_not_loaded)
  def subrange_sum(_binary, _offset, _length), do: :erlang.nif_error(:nif_not_loaded)
  def build_bytes(_n), do: :erlang.nif_error(:nif_not_loaded)
  def echo_pid(_pid), do: :erlang.nif_error(:nif_not_loaded)
  def echo_ref(_ref), do: :erlang.nif_error(:nif_not_loaded)
  def echo_term(_term), do: :erlang.nif_error(:nif_not_loaded)
  def custom_codec(_value), do: :erlang.nif_error(:nif_not_loaded)
  def alias_term(_term), do: :erlang.nif_error(:nif_not_loaded)
  def error_badarg(), do: :erlang.nif_error(:nif_not_loaded)
  def error_atom(), do: :erlang.nif_error(:nif_not_loaded)
  def error_raise_atom(), do: :erlang.nif_error(:nif_not_loaded)
  def error_raise_term(), do: :erlang.nif_error(:nif_not_loaded)
  def error_term(), do: :erlang.nif_error(:nif_not_loaded)
  def selected_return(_term, _fail), do: :erlang.nif_error(:nif_not_loaded)
  def panic_decode(_term), do: :erlang.nif_error(:nif_not_loaded)
  def panic_encode(), do: :erlang.nif_error(:nif_not_loaded)
  def panic_with_term(_term), do: :erlang.nif_error(:nif_not_loaded)
end
