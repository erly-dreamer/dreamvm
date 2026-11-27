defmodule PortedNif.Native do
  @moduledoc false
  @on_load :load_nif
  @vsn "0.1.0"

  def load_nif do
    :erlang.load_nif(nif_path(), 73)
  end

  def reload_nif do
    :erlang.load_nif(nif_path(), 0)
  end

  def load_nif_via_apply do
    apply(:erlang, :load_nif, [nif_path(), 0])
  end

  defp nif_path do
    :ported_nif
    |> :code.priv_dir()
    |> :filename.join(~c"libported_nif")
  end

  def enabled(_tag, _state, _tracee), do: :erlang.nif_error(:nif_not_loaded)
  def trace(_tag, _state, _tracee, _message, _options), do: :erlang.nif_error(:nif_not_loaded)
  def enabled_send(_tag, _state, _tracee), do: :erlang.nif_error(:nif_not_loaded)

  def trace_send(_tag, _state, _tracee, _message, _options),
    do: :erlang.nif_error(:nif_not_loaded)

  def checksum(_binary), do: :erlang.nif_error(:nif_not_loaded)
  def noop(), do: :erlang.nif_error(:nif_not_loaded)
  def scale(_values, _factor), do: :erlang.nif_error(:nif_not_loaded)
  def tag(_label, _number), do: :erlang.nif_error(:nif_not_loaded)
  def status(_which), do: :erlang.nif_error(:nif_not_loaded)
  def echo_atom(_atom), do: :erlang.nif_error(:nif_not_loaded)
  def classify(_n), do: :erlang.nif_error(:nif_not_loaded)
  def heavy_sum(_values), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_io_triple(_n), do: :erlang.nif_error(:nif_not_loaded)
  def consume_full_timeslice(), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_consume_full_timeslice(), do: :erlang.nif_error(:nif_not_loaded)

  def dirty_semantic(_term, _binary, _borrowed, _reference, _mode),
    do: :erlang.nif_error(:nif_not_loaded)

  def dirty_serde_text(_value), do: :erlang.nif_error(:nif_not_loaded)

  def dirty_vm_values(_nested_atoms, _safe_etf, _trusted_etf, _serde_mode),
    do: :erlang.nif_error(:nif_not_loaded)

  def dirty_vm_error(_mode), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_vm_panic(), do: :erlang.nif_error(:nif_not_loaded)
  def scheduler_flags(), do: :erlang.nif_error(:nif_not_loaded)
  def init_report(), do: :erlang.nif_error(:nif_not_loaded)
  def scheduler_thread_normal(), do: :erlang.nif_error(:nif_not_loaded)
  def scheduler_thread_dirty_cpu(), do: :erlang.nif_error(:nif_not_loaded)
  def scheduler_thread_dirty_io(), do: :erlang.nif_error(:nif_not_loaded)
  def scheduler_thread_dirty_child(), do: :erlang.nif_error(:nif_not_loaded)
  def rustler_logger_emit(_value), do: :erlang.nif_error(:nif_not_loaded)
  def resource_destructor_new(_receiver), do: :erlang.nif_error(:nif_not_loaded)
  def gc_counted_new(), do: :erlang.nif_error(:nif_not_loaded)
  def gc_counted_destroyed(), do: :erlang.nif_error(:nif_not_loaded)

  def watched_buffer_open(_receiver, _target, _initial, _bytes),
    do: :erlang.nif_error(:nif_not_loaded)

  def watched_buffer_unwatched(_receiver, _initial, _bytes),
    do: :erlang.nif_error(:nif_not_loaded)

  def watched_buffer_add(_resource, _amount), do: :erlang.nif_error(:nif_not_loaded)
  def watched_buffer_snapshot(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def watched_buffer_allocation_geometry(), do: :erlang.nif_error(:nif_not_loaded)
  def watched_buffer_bytes(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def watched_buffer_watch(_resource, _target), do: :erlang.nif_error(:nif_not_loaded)
  def watched_buffer_cancel(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_new(_value), do: :erlang.nif_error(:nif_not_loaded)
  def resource_from(_value), do: :erlang.nif_error(:nif_not_loaded)
  def resource_etf_read(_external), do: :erlang.nif_error(:nif_not_loaded)
  def resource_etf_read_trusted(_external), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_cpu_resource_etf_read(_external), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_io_resource_etf_read(_external), do: :erlang.nif_error(:nif_not_loaded)
  def resource_etf_round_trip(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_send_named(_name, _resource), do: :erlang.nif_error(:nif_not_loaded)
  def destructor_resource_etf_shape(_external), do: :erlang.nif_error(:nif_not_loaded)
  def resource_read_owned(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_read_borrowed(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_add_borrowed(_resource, _amount), do: :erlang.nif_error(:nif_not_loaded)
  def resource_echo(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_binary(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_binary_windows(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_binary_selector_panic(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_resource_new(_value), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_resource_read_owned(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_resource_read_borrowed(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_resource_echo(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_resource_binary(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_clone_pair(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_shape(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_wrong_type(_resource), do: :erlang.nif_error(:nif_not_loaded)
  def resource_unregistered(), do: :erlang.nif_error(:nif_not_loaded)
  def big_double(_n), do: :erlang.nif_error(:nif_not_loaded)
  def subrange_sum(_binary, _offset, _length), do: :erlang.nif_error(:nif_not_loaded)
  def make_subbinary(_binary, _offset, _length), do: :erlang.nif_error(:nif_not_loaded)
  def build_bytes(_n), do: :erlang.nif_error(:nif_not_loaded)
  def build_new_binaries(), do: :erlang.nif_error(:nif_not_loaded)
  def echo_pid(_pid), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_pid_queries(_caller, _dead), do: :erlang.nif_error(:nif_not_loaded)
  def env_atom_helpers(_pid), do: :erlang.nif_error(:nif_not_loaded)
  def rustler_etf_probe(_compressed), do: :erlang.nif_error(:nif_not_loaded)
  def whereis_pid(_name_or_pid), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_whereis_pid(_name_or_pid), do: :erlang.nif_error(:nif_not_loaded)
  def send_message(_pid, _message), do: :erlang.nif_error(:nif_not_loaded)
  def dirty_send_message(_pid, _message), do: :erlang.nif_error(:nif_not_loaded)
  def local_pid_order(_left, _right), do: :erlang.nif_error(:nif_not_loaded)
  def echo_ref(_ref), do: :erlang.nif_error(:nif_not_loaded)
  def make_reference(), do: :erlang.nif_error(:nif_not_loaded)
  def echo_term(_term), do: :erlang.nif_error(:nif_not_loaded)
  def rustler_leaf_helpers(_term), do: :erlang.nif_error(:nif_not_loaded)
  def rustler_elixir_struct_edges(), do: :erlang.nif_error(:nif_not_loaded)
  def evaluated_atoms_report(), do: :erlang.nif_error(:nif_not_loaded)
  def invalid_atoms_attempt(), do: :erlang.nif_error(:nif_not_loaded)
  def invalid_atoms_counts(), do: :erlang.nif_error(:nif_not_loaded)
  def custom_codec(_value), do: :erlang.nif_error(:nif_not_loaded)
  def derived_map_echo(_value), do: :erlang.nif_error(:nif_not_loaded)
  def derived_tuple_echo(_value), do: :erlang.nif_error(:nif_not_loaded)
  def derived_record_echo(_value), do: :erlang.nif_error(:nif_not_loaded)
  def derived_struct_echo(_value), do: :erlang.nif_error(:nif_not_loaded)
  def derived_exception_echo(_value), do: :erlang.nif_error(:nif_not_loaded)
  def derived_unit_echo(_value), do: :erlang.nif_error(:nif_not_loaded)
  def derived_tagged_echo(_value), do: :erlang.nif_error(:nif_not_loaded)
  def derived_untagged_select(_value), do: :erlang.nif_error(:nif_not_loaded)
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
  def option_atom_is_some(_value), do: :erlang.nif_error(:nif_not_loaded)
  def option_none(), do: :erlang.nif_error(:nif_not_loaded)
  def tagged_result(_value), do: :erlang.nif_error(:nif_not_loaded)
  def map_codec(_value), do: :erlang.nif_error(:nif_not_loaded)
  def map_helpers(_value), do: :erlang.nif_error(:nif_not_loaded)
  def map_duplicate_arrays(), do: :erlang.nif_error(:nif_not_loaded)
  def map_duplicate_term_arrays(), do: :erlang.nif_error(:nif_not_loaded)
  def map_duplicate_pairs(), do: :erlang.nif_error(:nif_not_loaded)
  def range_bounds(_value), do: :erlang.nif_error(:nif_not_loaded)
  def path_from_iolist(_value), do: :erlang.nif_error(:nif_not_loaded)
  def non_utf8_path(), do: :erlang.nif_error(:nif_not_loaded)
  def truthy(_value), do: :erlang.nif_error(:nif_not_loaded)
  def erl_option_atom_is_some(_value), do: :erlang.nif_error(:nif_not_loaded)
  def erl_option_none(), do: :erlang.nif_error(:nif_not_loaded)
  def list_helpers(_value), do: :erlang.nif_error(:nif_not_loaded)
  def list_iterator_sum(_value), do: :erlang.nif_error(:nif_not_loaded)
  def map_iterator_decode_count(_value), do: :erlang.nif_error(:nif_not_loaded)
  def map_iterator_paths(_value), do: :erlang.nif_error(:nif_not_loaded)
  def tuple_helpers(_value), do: :erlang.nif_error(:nif_not_loaded)
  def binary_helpers(_iolist, _binary), do: :erlang.nif_error(:nif_not_loaded)
  def inspect_term(_value), do: :erlang.nif_error(:nif_not_loaded)
  def serde_profile_echo(_value), do: :erlang.nif_error(:nif_not_loaded)
  def serde_mode_echo(_value), do: :erlang.nif_error(:nif_not_loaded)
  def serde_direct_probe(_value), do: :erlang.nif_error(:nif_not_loaded)
  def serde_nonfinite_f32(_which), do: :erlang.nif_error(:nif_not_loaded)
  def serde_nonfinite_f64(_which), do: :erlang.nif_error(:nif_not_loaded)
  def serde_badarg_then_raise(), do: :erlang.nif_error(:nif_not_loaded)
end
