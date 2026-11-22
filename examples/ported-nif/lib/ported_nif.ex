defmodule PortedNif.DerivedStruct do
  @moduledoc false
  defstruct [:count, :label]
end

defmodule PortedNif.DerivedException do
  @moduledoc false
  defexception [:message, :code]
end

defmodule PortedNif.SerdeProfile do
  @moduledoc false
  defstruct [:name, :scores, :labels, :note]
end

defmodule PortedNif do
  @moduledoc """
  The stock OTP/Rustler corpus retained as an independent NIF oracle.
  """

  alias PortedNif.Native

  # Construct this while compiling the fixture. At runtime the NIF receives
  # the same ordinary BEAM binary literal, so the oracle measures
  # binary_to_term rather than binary:copy.
  @deep_tuple_prefix :binary.copy(<<104, 1>>, 1_025)
  @deep_external_term <<131, @deep_tuple_prefix::binary, 97, 42>>

  @expected [
    checksum_empty: 0,
    checksum_bytes: 1_410,
    checksum_utf8: 4_307_530_107,
    checksum_partial_copied: {:error, :badarg},
    checksum_partial_retained: {:error, :badarg},
    noop: {},
    scaled: [6, 0, -8],
    tagged: {"héllo:7", 5},
    status_ready: :ready,
    status_custom: :"custom.status",
    echoed_atom: :λ,
    classify_neg: :negative,
    classify_pos: 8,
    heavy_sum: 10,
    dirty_io_triple: 9,
    consume_full_timeslice: true,
    dirty_consume_full_timeslice: false,
    dirty_semantic: {{:kept, [1, 2]}, "beam", 8, true},
    dirty_semantic_badarg: {:error, :badarg},
    dirty_semantic_raise: {:error, 77},
    dirty_semantic_panic: {:error, :nif_panicked},
    dirty_serde_text: "BEAM",
    scheduler_flags: {0, 1, 2},
    big_double: 24_691_357_802_469_135_780_246_913_578,
    subrange_sum: 90,
    built_bytes: <<0, 1, 2, 3>>,
    built_new_binaries: {"beam", "term", <<>>},
    pid_roundtrip: true,
    remote_pid_badarg: {:error, :badarg},
    dirty_pid_queries: {true, true, false},
    env_atom_helpers: {{true, true}, {true, "é", true, true, true}, {:error, "reason"}},
    deep_binary_to_term: {true, true, true},
    rustler_etf:
      {3,
       [
         true,
         true,
         true,
         true,
         true,
         true,
         true,
         true,
         true,
         true,
         true,
         true,
         true,
         true,
         true,
         true
       ]},
    whereis_pid: {true, true, true, true, true, true, true, true, {:error, :nif_panicked}},
    dirty_whereis_pid: {true, true, true, true, true, true, true, true, {:error, :nif_panicked}},
    env_send: {true, true, true, true, true},
    dirty_env_send: {true, true, true, true, true},
    local_pid_serial_order: -1,
    ref_roundtrip: true,
    reference_helpers: {true, true, true},
    resource_values:
      {10, 20, 15, 15, true, true, {true, true, true}, {:error, :badarg}, {:error, :nif_panicked},
       15, 30, 30, true},
    resource_ref_identity: {true, true, true, true, true},
    term_roundtrip: {%{1 => [<<1, 2, 3>>, {:ok, 4}], 2 => []}, :tail},
    custom_codec: 42,
    custom_badarg: {:error, :badarg},
    derived_map: {2, "map", [:count, :label]},
    derived_map_field_error: {:error, "Could not decode field :count on %{}"},
    derived_tuple: {3, "tuple"},
    derived_tuple_field_error: {:error, "Could not decode field 0 on ProductTuple"},
    derived_record: {:product_record, 4, "record"},
    derived_record_tag_error: {:error, :invalid_record},
    derived_struct: {PortedNif.DerivedStruct, 5, "struct"},
    derived_struct_module_error: {:error, :invalid_struct},
    derived_exception: {PortedNif.DerivedException, true, "boom", 6},
    derived_unit: :http_ready,
    derived_unit_error: {:error, :invalid_variant},
    derived_tagged_unit: :idle,
    derived_tagged_tuple: {:pair, 7, "tagged"},
    derived_tagged_named: {:detail, 8, "named", [:code, :label]},
    derived_tagged_arity_error: {:error, "The tuple must have 3 elements, but it has 2"},
    derived_tagged_position_error: {:error, "Could not decode field on position 1"},
    derived_tagged_map_error: {:error, "The second element of the tuple must be a map"},
    derived_tagged_field_error: {:error, "Could not decode field 'code' on Enum 'ProductTagged'"},
    derived_tagged_variant_error: {:error, :invalid_variant},
    derived_untagged_signed: {:untagged_signed, 7},
    derived_untagged_unsigned: {:untagged_unsigned, 9_223_372_036_854_775_808},
    derived_untagged_text: {:untagged_text, "untagged"},
    derived_untagged_error: {:error, :invalid_variant},
    alias_term: {:aliased, [1, 2, 3]},
    error_badarg: {:error, :badarg},
    error_atom: :semantic_atom,
    error_raise_atom: {:error, :semantic_raise},
    error_raise_term: {:error, 77},
    error_term: {:error, 88},
    selected_term: {:selected, 9},
    selected_error: :selected_error,
    decode_panic: {:error, :nif_panicked},
    encode_panic: {:error, :nif_panicked},
    term_panic: {:error, :nif_panicked},
    option_atom_nil_is_some: true,
    option_none: nil,
    tagged_result_ok: {:ok, 5},
    tagged_result_error: {:error, "seen:bad"},
    tagged_result_bad_tag: {:error, :badarg},
    map_codec: %{1 => "one", 2 => "two", 3 => "three"},
    map_helpers:
      {{%{}, %{}, %{"a" => 1, "b" => 2}, %{"a" => 1, "b" => 2}, %{"a" => 1, "b" => 2}},
       {1, 2, %{"a" => 1, "b" => 2, "c" => 3}, %{"a" => 10, "b" => 2, "c" => 3},
        %{"a" => 10, "c" => 3}}},
    map_duplicate_arrays: {:error, :badarg},
    map_duplicate_term_arrays: {:error, :badarg},
    map_duplicate_pairs: {:error, :badarg},
    map_iterator_empty: {0, true, 0, true, true, true},
    map_iterator_singleton: {1, true, 1, true, true, true},
    map_iterator_odd: {3, true, 3, true, true, true},
    map_iterator_even: {4, true, 4, true, true, true},
    map_iterator_small_limit: {32, true, 32, true, true, true},
    map_iterator_hamt: {33, true, 33, true, true, true},
    map_iterator_exact_keys: {2, true, 2, true, true, true},
    map_iterator_compound: {2, true, 2, true, true, true},
    map_iterator_badarg: {:error, :badarg},
    range_bounds: {2, 5},
    range_without_step: {2, 5},
    descending_range: {:error, :badarg},
    path_from_iolist: "tmp/file",
    non_utf8_path: nil,
    truthy_nil: false,
    truthy_false: false,
    truthy_zero: true,
    erl_option_undefined_is_some: true,
    erl_option_none: :undefined,
    list_helpers: {[1, 2, 3], 3, 1, [2, 3], [3, 2, 1], [0, 1, 2, 3], []},
    list_iterator_sum: 6,
    improper_list_iterator: {:error, :nif_panicked},
    tuple_helpers: {:one, [2, 3]},
    binary_helpers: {"abcde", "abcde", "raw", "raw", "raw", "raw", {"xyz", "raw"}},
    inspect_atom:
      {"Atom", "Atom", {true, false, false, false, false, false},
       {false, false, false, false, false, false, false}},
    inspect_partial_bits:
      {"Binary", "Binary", {false, false, false, false, false, false},
       {false, false, false, false, false, false, false}}
  ]

  def corpus do
    # Keep this dynamic resource constructor as the first call into Native.
    # It proves a pre-registered wrapper still completes @on_load, retries the
    # apply, and installs the exact resource capability before native dispatch.
    resource_values = resource_report()
    ref = make_ref()
    native_ref = Native.make_reference()
    compressed = :erlang.term_to_binary(List.duplicate(:ok, 1_024), compressed: 9)
    <<131, 80, _::binary>> = compressed
    derived_map = Native.derived_map_echo(%{count: 2, label: "map", extra: :dropped})
    dirty_ref = make_ref()
    partial_parent = :binary.copy(<<0xA5>>, 1_024)
    <<_::5, copied_partial::bitstring-size(511), _::bitstring>> = partial_parent
    <<_::5, retained_partial::bitstring-size(513), _::bitstring>> = partial_parent

    {dirty_term, dirty_binary, dirty_borrowed_len, dirty_returned_ref} =
      Native.dirty_semantic({:kept, [1, 2]}, "beam", "borrowed", dirty_ref, 0)

    derived_struct =
      Native.derived_struct_echo(%PortedNif.DerivedStruct{count: 5, label: "struct"})

    derived_exception =
      Native.derived_exception_echo(%{
        __struct__: PortedNif.DerivedException,
        message: "boom",
        code: 6
      })

    {:detail, tagged_fields} =
      Native.derived_tagged_echo({:detail, %{code: 8, label: "named", extra: :dropped}})

    %{code: tagged_code, label: tagged_label} = tagged_fields
    tagged_keys = tagged_fields |> Map.keys() |> Enum.sort()
    small_limit_map = Map.new(1..32, &{&1, &1 * 10})
    hamt_map = Map.new(1..33, &{&1, &1 * 10})
    deep_binary_to_term = deep_binary_to_term_report()

    [
      checksum_empty: Native.checksum(<<>>),
      checksum_bytes: Native.checksum(<<0, 1, 2, 255>>),
      checksum_utf8: Native.checksum("héllo"),
      checksum_partial_copied: capture_error(fn -> Native.checksum(copied_partial) end),
      checksum_partial_retained: capture_error(fn -> Native.checksum(retained_partial) end),
      noop: Native.noop(),
      scaled: Native.scale([-3, 0, 4], -2),
      tagged: Native.tag("héllo", 7),
      status_ready: Native.status(0),
      status_custom: Native.status(1),
      echoed_atom: Native.echo_atom(:λ),
      classify_neg: Native.classify(-5),
      classify_pos: Native.classify(4),
      heavy_sum: Native.heavy_sum([1, 2, 3, 4]),
      dirty_io_triple: Native.dirty_io_triple(3),
      consume_full_timeslice: Native.consume_full_timeslice(),
      dirty_consume_full_timeslice: Native.dirty_consume_full_timeslice(),
      dirty_semantic:
        {dirty_term, dirty_binary, dirty_borrowed_len, dirty_returned_ref == dirty_ref},
      dirty_semantic_badarg:
        capture_error(fn ->
          Native.dirty_semantic(:ignored, <<>>, <<>>, dirty_ref, 1)
        end),
      dirty_semantic_raise:
        capture_error(fn ->
          Native.dirty_semantic(:ignored, <<>>, <<>>, dirty_ref, 2)
        end),
      dirty_semantic_panic:
        capture_error(fn ->
          Native.dirty_semantic(:ignored, <<>>, <<>>, dirty_ref, 3)
        end),
      dirty_serde_text: Native.dirty_serde_text("beam"),
      scheduler_flags: Native.scheduler_flags(),
      big_double: Native.big_double(12_345_678_901_234_567_890_123_456_789),
      subrange_sum: Native.subrange_sum(<<10, 20, 30, 40, 50>>, 1, 3),
      built_bytes: Native.build_bytes(4),
      built_new_binaries: Native.build_new_binaries(),
      pid_roundtrip: Native.echo_pid(self()) == self(),
      remote_pid_badarg: capture_error(fn -> Native.echo_pid(remote_pid()) end),
      dirty_pid_queries: dirty_pid_query_report(),
      env_atom_helpers: Native.env_atom_helpers(self()),
      deep_binary_to_term: deep_binary_to_term,
      rustler_etf: Native.rustler_etf_probe(compressed),
      whereis_pid: whereis_pid_report(),
      dirty_whereis_pid: whereis_pid_report(&Native.dirty_whereis_pid/1),
      env_send: env_send_report(),
      dirty_env_send: env_send_report(&Native.dirty_send_message/2),
      local_pid_serial_order:
        Native.local_pid_order(
          :erlang.list_to_pid(~c"<0.10.0>"),
          :erlang.list_to_pid(~c"<0.1.1>")
        ),
      ref_roundtrip: Native.echo_ref(ref) == ref,
      reference_helpers:
        {is_reference(native_ref), native_ref != ref, Native.echo_ref(native_ref) == native_ref},
      resource_values: resource_values,
      resource_ref_identity: resource_ref_identity(),
      term_roundtrip: Native.echo_term({%{1 => [<<1, 2, 3>>, {:ok, 4}], 2 => []}, :tail}),
      custom_codec: Native.custom_codec(41),
      custom_badarg: capture_error(fn -> Native.custom_codec(:not_an_integer) end),
      derived_map:
        {derived_map.count, derived_map.label, derived_map |> Map.keys() |> Enum.sort()},
      derived_map_field_error:
        capture_error(fn -> Native.derived_map_echo(%{count: "two", label: "map"}) end),
      derived_tuple: Native.derived_tuple_echo({3, "tuple"}),
      derived_tuple_field_error:
        capture_error(fn -> Native.derived_tuple_echo({"three", "tuple"}) end),
      derived_record: Native.derived_record_echo({:product_record, 4, "record"}),
      derived_record_tag_error:
        capture_error(fn -> Native.derived_record_echo({:wrong_record, 4, "record"}) end),
      derived_struct: {derived_struct.__struct__, derived_struct.count, derived_struct.label},
      derived_struct_module_error:
        capture_error(fn ->
          Native.derived_struct_echo(%{__struct__: Date.Range, count: 5, label: "struct"})
        end),
      derived_exception:
        {derived_exception.__struct__, derived_exception.__exception__, derived_exception.message,
         derived_exception.code},
      derived_unit: Native.derived_unit_echo(:http_ready),
      derived_unit_error: capture_error(fn -> Native.derived_unit_echo(:unknown_unit) end),
      derived_tagged_unit: Native.derived_tagged_echo(:idle),
      derived_tagged_tuple: Native.derived_tagged_echo({:pair, 7, "tagged"}),
      derived_tagged_named: {:detail, tagged_code, tagged_label, tagged_keys},
      derived_tagged_arity_error: capture_error(fn -> Native.derived_tagged_echo({:pair, 7}) end),
      derived_tagged_position_error:
        capture_error(fn -> Native.derived_tagged_echo({:pair, "seven", "tagged"}) end),
      derived_tagged_map_error:
        capture_error(fn -> Native.derived_tagged_echo({:detail, :not_a_map}) end),
      derived_tagged_field_error:
        capture_error(fn ->
          Native.derived_tagged_echo({:detail, %{code: "eight", label: "named"}})
        end),
      derived_tagged_variant_error:
        capture_error(fn -> Native.derived_tagged_echo({:unknown_tag, 1}) end),
      derived_untagged_signed: Native.derived_untagged_select(7),
      derived_untagged_unsigned: Native.derived_untagged_select(9_223_372_036_854_775_808),
      derived_untagged_text: Native.derived_untagged_select("untagged"),
      derived_untagged_error:
        capture_error(fn -> Native.derived_untagged_select([:no, :matching, :decoder]) end),
      alias_term: Native.alias_term({:aliased, [1, 2, 3]}),
      error_badarg: capture_error(fn -> Native.error_badarg() end),
      error_atom: Native.error_atom(),
      error_raise_atom: capture_error(fn -> Native.error_raise_atom() end),
      error_raise_term: capture_error(fn -> Native.error_raise_term() end),
      error_term: Native.error_term(),
      selected_term: Native.selected_return({:selected, 9}, false),
      selected_error: Native.selected_return(:ignored, true),
      decode_panic: capture_error(fn -> Native.panic_decode(:anything) end),
      encode_panic: capture_error(fn -> Native.panic_encode() end),
      term_panic:
        capture_error(fn ->
          Native.panic_with_term({:rooted, [<<9, 8>>, %{1 => :value}]})
        end),
      option_atom_nil_is_some: Native.option_atom_is_some(nil),
      option_none: Native.option_none(),
      tagged_result_ok: Native.tagged_result({:ok, 4}),
      tagged_result_error: Native.tagged_result({:error, "bad"}),
      tagged_result_bad_tag: capture_error(fn -> Native.tagged_result({:other, 4}) end),
      map_codec: Native.map_codec(%{1 => "one", 2 => "two"}),
      map_helpers: Native.map_helpers(%{"a" => 1, "b" => 2}),
      map_duplicate_arrays: capture_error(fn -> Native.map_duplicate_arrays() end),
      map_duplicate_term_arrays: capture_error(fn -> Native.map_duplicate_term_arrays() end),
      map_duplicate_pairs: capture_error(fn -> Native.map_duplicate_pairs() end),
      map_iterator_empty: map_iterator_report(%{}),
      map_iterator_singleton: map_iterator_report(%{only: 1}),
      map_iterator_odd: map_iterator_report(%{a: 1, b: 2, c: 3}),
      map_iterator_even: map_iterator_report(%{a: 1, b: 2, c: 3, d: 4}),
      map_iterator_small_limit: map_iterator_report(small_limit_map),
      map_iterator_hamt: map_iterator_report(hamt_map),
      map_iterator_exact_keys: map_iterator_report(%{1 => :integer, 1.0 => :float}),
      map_iterator_compound:
        map_iterator_report(%{{:tuple, [1, 2]} => %{nested: <<3, 4>>}, :atom => [5, 6]}),
      map_iterator_badarg: capture_error(fn -> Native.map_iterator_decode_count(:not_a_map) end),
      range_bounds: Native.range_bounds(2..5),
      range_without_step: Native.range_bounds(%{__struct__: Range, first: 2, last: 5}),
      descending_range: capture_error(fn -> Native.range_bounds(5..2//-1) end),
      path_from_iolist: Native.path_from_iolist([<<"tmp">> | <<"/file">>]),
      non_utf8_path: Native.non_utf8_path(),
      truthy_nil: Native.truthy(nil),
      truthy_false: Native.truthy(false),
      truthy_zero: Native.truthy(0),
      erl_option_undefined_is_some: Native.erl_option_atom_is_some(:undefined),
      erl_option_none: Native.erl_option_none(),
      list_helpers: Native.list_helpers([1, 2, 3]),
      list_iterator_sum: Native.list_iterator_sum([1, 2, 3]),
      improper_list_iterator: capture_error(fn -> Native.list_iterator_sum([1 | 2]) end),
      tuple_helpers: Native.tuple_helpers({:one, [2, 3]}),
      binary_helpers: Native.binary_helpers([<<"ab">>, 99 | <<"de">>], <<"raw">>),
      inspect_atom: Native.inspect_term(:hello),
      inspect_partial_bits: Native.inspect_term(<<1::1>>)
    ]
  end

  defp deep_binary_to_term_report do
    decoded = :erlang.binary_to_term(@deep_external_term)
    {decoded_with_used, used} = :erlang.binary_to_term(@deep_external_term, [:used])

    {is_tuple(decoded), is_tuple(decoded_with_used), used == byte_size(@deep_external_term)}
  end

  defp map_iterator_report(map) do
    {forward, reverse, mixed, exhausted} = Native.map_iterator_paths(map)
    mixed_pairs = Enum.map(mixed, fn {_front, key, value} -> {key, value} end)
    expected_sides = Enum.take(Stream.cycle([true, false]), map_size(map))

    contents_match =
      Enum.all?([forward, reverse, mixed_pairs], fn pairs ->
        length(pairs) == map_size(map) and Map.new(pairs) === map
      end)

    {
      Native.map_iterator_decode_count(map),
      reverse == Enum.reverse(forward),
      length(mixed),
      Enum.map(mixed, fn {front, _key, _value} -> front end) == expected_sides,
      contents_match,
      exhausted
    }
  end

  defp capture_error(fun) do
    try do
      fun.()
    catch
      :error, reason -> {:error, reason}
    end
  end

  defp resource_report do
    new_resource = apply(Native, :resource_new, [10])
    from_resource = Native.resource_from(20)
    dirty_resource = Native.dirty_resource_new(30)
    {first_clone, second_clone} = Native.resource_clone_pair(new_resource)

    {
      Native.resource_read_owned(new_resource),
      Native.resource_read_borrowed(from_resource),
      Native.resource_add_borrowed(new_resource, 5),
      Native.resource_read_owned(new_resource),
      first_clone === second_clone,
      Native.resource_echo(new_resource) === new_resource,
      Native.resource_shape(new_resource),
      capture_error(fn -> Native.resource_wrong_type(new_resource) end),
      capture_error(fn -> Native.resource_unregistered() end),
      resource_cross_process_read(new_resource),
      Native.dirty_resource_read_owned(dirty_resource),
      Native.dirty_resource_read_borrowed(dirty_resource),
      Native.dirty_resource_echo(dirty_resource) === dirty_resource
    }
  end

  # A resource is a magic reference: ref_to_list/1 and list_to_ref/1 name it
  # again, and phash/2 and phash2/1 hash it as any reference.
  defp resource_ref_identity do
    resource = Native.resource_new(40)
    copy = :erlang.binary_to_term(:erlang.term_to_binary(resource))

    {
      :erlang.list_to_ref(:erlang.ref_to_list(resource)) === resource,
      is_integer(:erlang.phash2(resource)),
      :erlang.phash2(copy) == :erlang.phash2(resource),
      # phash/2 is deprecated; apply/3 keeps the build free of warnings.
      is_integer(apply(:erlang, :phash, [resource, 1000])),
      Native.resource_read_owned(:erlang.list_to_ref(:erlang.ref_to_list(resource))) == 40
    }
  end

  defp resource_cross_process_read(resource) do
    parent = self()

    child =
      spawn(fn ->
        receive do
          {:read, child_resource} ->
            send(parent, {:resource_read, self(), Native.resource_read_owned(child_resource)})
        end
      end)

    send(child, {:read, resource})

    receive do
      {:resource_read, ^child, value} -> value
    after
      1_000 -> :timeout
    end
  end

  defp dirty_pid_query_report do
    dead = spawn(fn -> :ok end)
    monitor = Process.monitor(dead)

    receive do
      {:DOWN, ^monitor, :process, ^dead, _reason} -> :ok
    end

    {reported_caller, caller_alive, dead_alive} =
      Native.dirty_pid_queries(self(), dead)

    {reported_caller == self(), caller_alive, dead_alive}
  end

  defp whereis_pid_report do
    whereis_pid_report(&Native.whereis_pid/1)
  end

  defp whereis_pid_report(lookup) do
    registered =
      spawn(fn ->
        receive do
          :stop -> :ok
        end
      end)

    try do
      true = Process.register(registered, :ported_nif_whereis_live)
      whereis_pid_report_with_dead_process(lookup, registered)
    after
      unregister_if_owned(:ported_nif_whereis_live, registered)
      send(registered, :stop)
    end
  end

  defp env_send_report do
    env_send_report(&Native.send_message/2)
  end

  defp env_send_report(send_message) do
    parent = self()

    receiver =
      spawn(fn ->
        receive do
          message -> send(parent, {:ported_nif_delivered, self(), message})
        end
      end)

    live_result = send_message.(receiver, {:from_nif, 42})

    live_delivered =
      receive do
        {:ported_nif_delivered, ^receiver, {:from_nif, 42}} -> true
      after
        1_000 -> false
      end

    dead = spawn(fn -> :ok end)
    monitor = Process.monitor(dead)

    receive do
      {:DOWN, ^monitor, :process, ^dead, _reason} -> :ok
    end

    dead_rejected = send_message.(dead, :too_late) == false
    self_result = send_message.(self(), :ported_nif_self_send)

    self_delivered =
      receive do
        :ported_nif_self_send -> true
      after
        1_000 -> false
      end

    {live_result, live_delivered, dead_rejected, self_result, self_delivered}
  end

  defp whereis_pid_report_with_dead_process(lookup, registered) do
    dead =
      spawn(fn ->
        receive do
          :stop -> :ok
        end
      end)

    try do
      true = Process.register(dead, :ported_nif_whereis_dead)
      monitor = Process.monitor(dead)
      send(dead, :stop)

      receive do
        {:DOWN, ^monitor, :process, ^dead, _reason} -> :ok
      end

      whereis_pid_report_with_port(lookup, registered, dead)
    after
      unregister_if_owned(:ported_nif_whereis_dead, dead)
      send(dead, :stop)
    end
  end

  defp whereis_pid_report_with_port(lookup, registered, dead) do
    port = Port.open({:spawn_executable, "/bin/cat"}, [:binary, :use_stdio])

    try do
      true = Process.register(port, :ported_nif_whereis_port)

      {
        lookup.(self()) == self(),
        lookup.(:ported_nif_whereis_live) == registered,
        lookup.(:ported_nif_whereis_missing) == nil,
        lookup.(:ported_nif_whereis_dead) == nil,
        lookup.(dead) == dead,
        lookup.({:not, :a_pid_or_atom}) == nil,
        lookup.(port) == nil,
        lookup.(:ported_nif_whereis_port) == nil,
        capture_error(fn -> lookup.(remote_pid()) end)
      }
    after
      unregister_if_owned(:ported_nif_whereis_port, port)
      close_port_if_alive(port)
    end
  end

  defp unregister_if_owned(name, owner) do
    if Process.whereis(name) == owner do
      Process.unregister(name)
    end
  end

  defp close_port_if_alive(port) do
    if Port.info(port) != nil do
      Port.close(port)
    end
  end

  # NEW_PID_EXT for <remote@invalid.0.0>. The value is structurally a pid but
  # is not local to any runtime in the three-leg oracle.
  defp remote_pid do
    :erlang.binary_to_term(<<131, 88, 119, 14, "remote@invalid", 0::32, 0::32, 0::32>>)
  end

  @doc false
  def load_nif_lifecycle_probe do
    {
      normalize_load_nif_error(Native.reload_nif()),
      normalize_load_nif_error(Native.load_nif_via_apply())
    }
  end

  @doc false
  def rustler_resource_binary_probe do
    resource = Native.resource_new(81)
    dirty_resource = Native.dirty_resource_new(82)
    source = Native.resource_binary(resource)
    dirty_source = Native.dirty_resource_binary(dirty_resource)
    {field, interior, static, empty} = Native.resource_binary_windows(resource)

    <<_::5, copied_bits::bitstring-size(512), _::bitstring>> = source
    <<_::5, retained_bits::bitstring-size(513), _::bitstring>> = source
    copied_bytes = binary_part(source, 9, 64)
    retained_bytes = binary_part(source, 9, 65)
    nested_large = binary_part(retained_bytes, 0, 65)
    nested_small = binary_part(retained_bytes, 0, 64)
    copied = :binary.copy(source)
    etf = source |> :erlang.term_to_binary() |> :erlang.binary_to_term()
    expected_interior = binary_part(source, 17, 65)

    parent = self()

    child =
      spawn(fn ->
        receive do
          {:resource_binary, binary} ->
            send(parent, {:resource_binary_read, Native.resource_read_owned(binary)})
        end
      end)

    send(child, {:resource_binary, source})

    sent =
      receive do
        {:resource_binary_read, value} -> value
      after
        1_000 -> :timeout
      end

    source_ref = :binary.referenced_byte_size(source)

    report =
      {
        {source == :erlang.list_to_binary(Enum.to_list(0..191)), byte_size(source),
         source_ref > 0 and
           Enum.all?([field, interior, static, empty], &(:binary.referenced_byte_size(&1) >= 0))},
        {field, interior, static, empty},
        Enum.map([field, interior, static, empty], &Native.resource_read_owned/1),
        {
          capture_error(fn -> Native.resource_read_owned(copied_bits) end),
          Native.resource_read_owned(retained_bits),
          capture_error(fn -> Native.resource_read_owned(copied_bytes) end),
          Native.resource_read_owned(retained_bytes),
          Native.resource_read_owned(nested_large),
          capture_error(fn -> Native.resource_read_owned(nested_small) end)
        },
        {
          capture_error(fn -> Native.resource_read_owned(copied) end),
          capture_error(fn -> Native.resource_read_owned(etf) end)
        },
        {
          :binary.referenced_byte_size(copied_bytes),
          :binary.referenced_byte_size(retained_bytes) == source_ref,
          :binary.referenced_byte_size(nested_large) == source_ref,
          :binary.referenced_byte_size(nested_small),
          :binary.referenced_byte_size(copied),
          :binary.referenced_byte_size(etf)
        },
        resource_heap_probe(),
        {
          sent,
          Native.resource_read_owned(source),
          Native.dirty_resource_read_owned(source),
          Native.resource_read_owned(dirty_source),
          Native.dirty_resource_read_borrowed(dirty_source)
        },
        {
          source === copied,
          :erlang.phash2(source) == :erlang.phash2(copied),
          not (source < copied),
          not (source > copied)
        },
        capture_error(fn -> Native.resource_binary_selector_panic(resource) end)
      }

    {
      {true, 192, true},
      {<<1, 2>>, ^expected_interior, "static", <<>>},
      [81, 81, 81, 81],
      {{:error, :badarg}, 81, {:error, :badarg}, 81, 81, {:error, :badarg}},
      {{:error, :badarg}, {:error, :badarg}},
      {64, true, true, 64, 192, 192},
      {
        {true, {:survived, 2_000, 2_000}, :normal},
        {true, :killed},
        {true, {:survived, 1_000, 1_000}, :normal},
        {true, :killed}
      },
      {81, 81, 81, 82, 82},
      {true, true, true, true},
      {:error, :nif_panicked}
    } = report

    report
  end

  defp resource_heap_probe do
    {
      resource_heap_worker(2_000, false, false),
      resource_heap_worker(2_000, true, false),
      resource_heap_worker(1_000, false, true),
      resource_heap_worker(1_000, true, true)
    }
  end

  defp resource_heap_worker(count, include_shared, recover) do
    parent = self()

    {pid, monitor} =
      spawn_monitor(fn ->
        originals = Enum.map(1..count, &Native.resource_new/1)

        references =
          if recover do
            Enum.map(originals, fn resource ->
              resource |> :erlang.term_to_binary() |> :erlang.binary_to_term()
            end)
          else
            originals
          end

        :erlang.process_flag(:max_heap_size, %{
          size: 45_000,
          kill: true,
          error_logger: false,
          include_shared_binaries: include_shared
        })

        send(parent, {self(), :collecting})
        true = :erlang.garbage_collect()
        live = Enum.count(references, &(Native.resource_read_owned(&1) > 0))
        original_live = Enum.count(originals, &(Native.resource_read_owned(&1) > 0))
        send(parent, {self(), {:survived, live, original_live}})
      end)

    receive do
      {^pid, :collecting} ->
        receive do
          {^pid, {:survived, _, _} = result} ->
            receive do
              {:DOWN, ^monitor, :process, ^pid, reason} -> {true, result, reason}
            after
              15_000 -> raise "resource heap worker did not exit"
            end

          {:DOWN, ^monitor, :process, ^pid, reason} ->
            {true, reason}
        after
          15_000 -> raise "resource heap worker did not finish"
        end

      {:DOWN, ^monitor, :process, ^pid, reason} ->
        {false, reason}
    after
      15_000 -> raise "resource heap worker did not start collection"
    end
  end

  @doc false
  def rustler_resource_generation_probe do
    retained = Native.resource_new(41)
    retained_external = :erlang.term_to_binary(retained)
    retained_local_external = :erlang.term_to_binary(retained, [:local])
    retained_text = :erlang.ref_to_list(retained)
    retained_binary = Native.resource_binary(retained)

    live_identity =
      resource_magic_identity_report(retained, retained_external, retained_local_external)

    true = :code.delete(Native)
    # `code:purge/1` reports whether it killed a lingering process. There is no
    # such process here, so a successful purge returns false.
    false = :code.purge(Native)
    {:module, Native} = :code.load_file(Native)
    fresh = Native.resource_new(42)
    fresh_external = :erlang.term_to_binary(fresh)

    report =
      {
        live_identity,
        Native.resource_shape(retained),
        Native.resource_shape(retained_binary),
        capture_error(fn -> Native.resource_read_owned(retained) end),
        capture_error(fn -> Native.resource_read_owned(retained_binary) end),
        capture_error(fn -> Native.dirty_resource_read_owned(retained) end),
        {
          capture_error(fn -> Native.resource_etf_read(retained_external) end),
          capture_error(fn -> Native.resource_etf_read_trusted(retained_external) end),
          capture_error(fn -> Native.resource_etf_read(retained_local_external) end),
          capture_error(fn -> Native.resource_read_owned(:erlang.list_to_ref(retained_text)) end)
        },
        Native.resource_read_owned(fresh),
        Native.dirty_resource_read_borrowed(fresh),
        Native.dirty_resource_echo(fresh) === fresh,
        {
          Native.resource_etf_read(fresh_external),
          Native.resource_etf_read_trusted(fresh_external),
          Native.dirty_cpu_resource_etf_read(fresh_external),
          Native.dirty_io_resource_etf_read(fresh_external),
          Native.resource_etf_round_trip(fresh)
        }
      }

    {
      {
        {true, true, true, true, true},
        {41, 41, 41, 41, 41},
        {true, true, true},
        {true, 41},
        true
      },
      {true, true, false},
      {false, false, false},
      {:error, :badarg},
      {:error, :badarg},
      {:error, :badarg},
      {{:error, :badarg}, {:error, :badarg}, {:error, :badarg}, {:error, :badarg}},
      42,
      42,
      true,
      {42, 42, 42, 42, 42}
    } =
      report

    report
  end

  defp resource_magic_identity_report(resource, external, local_external) do
    clone = Native.resource_echo(resource)
    ordinary = :erlang.binary_to_term(external)
    local = :erlang.binary_to_term(local_external)
    textual = resource |> :erlang.ref_to_list() |> :erlang.list_to_ref()
    keyed = %{resource => 41}

    identity =
      {is_reference(resource), clone === resource, ordinary === resource, local === resource,
       textual === resource}

    recovery =
      {
        Native.resource_etf_read(external),
        Native.resource_etf_read_trusted(external),
        Native.resource_etf_read(local_external),
        Native.resource_etf_read_trusted(local_external),
        Native.resource_read_owned(textual)
      }

    hashing =
      {
        :erlang.phash2(clone) == :erlang.phash2(resource),
        :erlang.phash2(ordinary) == :erlang.phash2(resource),
        Map.fetch!(keyed, textual) == 41
      }

    expected_ref_size = resource |> Native.resource_binary() |> :binary.referenced_byte_size()

    recovered_sizes =
      expected_ref_size > 0 and
        Enum.all?([clone, ordinary, local, textual], fn recovered ->
          recovered |> Native.resource_binary() |> :binary.referenced_byte_size() ==
            expected_ref_size
        end)

    {identity, recovery, hashing, resource_magic_env_send_report(resource), recovered_sizes}
  end

  defp resource_magic_env_send_report(resource) do
    parent = self()

    receiver =
      spawn(fn ->
        receive do
          received ->
            send(parent, {:resource_magic_received, self(), Native.resource_read_owned(received)})
        end
      end)

    try do
      true = Process.register(receiver, :ported_nif_resource_magic_receiver)
      sent = Native.resource_send_named(:ported_nif_resource_magic_receiver, resource)

      received =
        receive do
          {:resource_magic_received, ^receiver, value} -> value
        after
          1_000 -> :timeout
        end

      {sent, received}
    after
      unregister_if_owned(:ported_nif_resource_magic_receiver, receiver)
      if Process.alive?(receiver), do: Process.exit(receiver, :kill)
    end
  end

  @doc false
  def rustler_init_report_probe, do: Native.init_report()

  # A NIF's send from the calling process is that process's signal, so it keeps
  # order with the signals the process sent before it: an exit signal, and the
  # trace flags `erlang:trace/3` set on the receiver.
  @doc false
  def rustler_signal_order_probe do
    caller = self()

    receiver =
      spawn(fn ->
        Process.flag(:trap_exit, true)
        send(caller, :signal_order_receiver_ready)
        seen = for _ <- 1..2, do: receive(do: (message -> message))
        send(caller, {:signal_order_received, seen})
      end)

    receive do
      :signal_order_receiver_ready -> :ok
    end

    true = Process.exit(receiver, :first)
    true = Native.send_message(receiver, :second)

    exit_then_send =
      receive do
        {:signal_order_received, [{:EXIT, from, reason}, second]} ->
          [{:EXIT, from == caller, reason}, second]

        {:signal_order_received, other} ->
          {:unexpected, length(other)}
      after
        5_000 -> :timeout
      end

    traced = spawn(fn -> receive(do: (:stop -> :ok)) end)
    1 = :erlang.trace(traced, true, [:receive, {:tracer, self()}])
    true = Native.send_message(traced, :one)
    true = Native.send_message(traced, :two)
    send(traced, :stop)
    trace_then_send = traced_receives(traced, [])

    result = {exit_then_send, trace_then_send}
    {[{:EXIT, true, :first}, :second], [:one, :two, :stop]} = result
    result
  end

  defp traced_receives(pid, seen) do
    receive do
      {:trace, ^pid, :receive, :stop} -> Enum.reverse([:stop | seen])
      {:trace, ^pid, :receive, message} -> traced_receives(pid, [message | seen])
    after
      5_000 -> {:timeout, Enum.reverse(seen)}
    end
  end

  @doc false
  def rustler_scheduler_thread_probe do
    normal = Native.scheduler_thread_normal()
    dirty_cpu = Native.scheduler_thread_dirty_cpu()
    dirty_io = Native.scheduler_thread_dirty_io()
    dirty_child = Native.scheduler_thread_dirty_child()
    true = normal
    true = dirty_cpu
    true = dirty_io
    {true, false} = dirty_child
    {normal, dirty_cpu, dirty_io, dirty_child}
  end

  @doc false
  def rustler_logger_dependency_probe do
    proxy = Process.whereis(:logger_proxy)
    true = is_pid(proxy)
    enabled = :erlang.trace(proxy, true, [:receive, {:tracer, self()}])

    try do
      true = Native.rustler_logger_emit(41)
      tuple = receive_rustler_logger_tuple(proxy, System.monotonic_time(:millisecond) + 1_000)
      disabled = :erlang.trace(proxy, false, [:receive])
      {enabled, disabled, tuple}
    after
      :erlang.trace(proxy, false, [:receive])
    end
  end

  defp receive_rustler_logger_tuple(proxy, deadline) do
    remaining = max(deadline - System.monotonic_time(:millisecond), 0)

    receive do
      {:trace, ^proxy, :receive, {:log, :info, "rustler_logger dependency ~p", [41], metadata}} ->
        {
          :info,
          "rustler_logger dependency ~p",
          [41],
          Map.fetch!(metadata, :component),
          metadata |> Map.keys() |> Enum.sort(),
          is_binary(Map.fetch!(metadata, :file)),
          is_integer(Map.fetch!(metadata, :line)),
          is_integer(Map.fetch!(metadata, :column))
        }

      {:trace, ^proxy, :receive, _other} ->
        receive_rustler_logger_tuple(proxy, deadline)
    after
      remaining -> raise "rustler_logger did not deliver its log tuple"
    end
  end

  @doc false
  def rustler_resource_destructor_probe do
    caller = self()

    receiver =
      spawn(fn ->
        receive do
          message -> send(caller, {:resource_destructor_message, message})
        end
      end)

    true = Process.register(receiver, :ported_nif_resource_destructor_receiver)

    {holder, monitor} =
      spawn_monitor(fn ->
        resource = Native.resource_destructor_new(receiver)
        send(caller, {:resource_destructor_external, :erlang.term_to_binary(resource)})
      end)

    try do
      {down, message, external} =
        await_resource_destructor(
          holder,
          monitor,
          System.monotonic_time(:millisecond) + 5_000,
          false,
          nil,
          nil
        )

      outcome = {down, message, Native.destructor_resource_etf_shape(external)}

      expected =
        {true, {:resource_destructor, true, true, true, true, true, {true, true}}, {true, false}}

      ^expected = outcome
      outcome
    after
      if Process.alive?(receiver), do: Process.exit(receiver, :kill)
    end
  end

  defp await_resource_destructor(_holder, _monitor, _deadline, true, message, external)
       when not is_nil(message) and not is_nil(external),
       do: {true, message, external}

  defp await_resource_destructor(holder, monitor, deadline, down, message, external) do
    remaining = max(deadline - System.monotonic_time(:millisecond), 0)

    receive do
      {:DOWN, ^monitor, :process, ^holder, :normal} ->
        await_resource_destructor(holder, monitor, deadline, true, message, external)

      {:resource_destructor_message,
       {:resource_destructor, _, _, _, _, _, _} = destructor_message} ->
        await_resource_destructor(holder, monitor, deadline, down, destructor_message, external)

      {:resource_destructor_external, encoded} ->
        await_resource_destructor(holder, monitor, deadline, down, message, encoded)
    after
      remaining -> raise "Rustler resource destructor did not complete"
    end
  end

  @doc false
  # A resource lives while any term names it: a process heap, a message in a
  # receiver's queue, an ETS row, or a persistent_term value. When the last one
  # lets go its destructor runs once. Each step allocates in a helper function so
  # no stale register or stack slot of the caller keeps the resource.
  def rustler_resource_gc_probe do
    base = Native.gc_counted_destroyed()

    :ok = drop_gc_counted()
    true = :erlang.garbage_collect()
    gc = released_once?(base + 1)

    caller = self()

    receiver =
      spawn(fn ->
        receive do
          :go ->
            receive do
              {:gc_counted, _resource} -> :ok
            end

            true = :erlang.garbage_collect()
            send(caller, :gc_counted_received)

            receive do
              :stop -> :ok
            end
        end
      end)

    :ok = send_gc_counted(receiver)
    true = :erlang.garbage_collect()
    message_kept = kept?(base + 1)
    send(receiver, :go)

    receive do
      :gc_counted_received -> :ok
    after
      5_000 -> raise "gc_counted receiver did not report"
    end

    message = {message_kept, released_once?(base + 2)}
    send(receiver, :stop)

    :ok = put_gc_counted()
    true = :erlang.garbage_collect()
    persistent_kept = kept?(base + 2)
    true = :persistent_term.erase({__MODULE__, :gc_counted})
    persistent_term = {persistent_kept, released_once?(base + 3)}

    # Every way a row or table leaves ETS lets go of the resource it held.
    ets =
      Enum.map(ets_release_paths(), fn {name, setup, release} ->
        {name, ets_releases?(setup, release)}
      end)

    outcome = {:resource_gc, gc, message, persistent_term, ets}

    expected =
      {:resource_gc, true, {true, true}, {true, true},
       Enum.map(ets, fn {name, _} -> {name, {true, true}} end)}

    ^expected = outcome
    outcome
  end

  defp ets_release_paths do
    row = fn type ->
      fn -> insert_gc_counted(:ets.new(:ported_nif_gc_counted, [type, :public])) end
    end

    object = fn table -> hd(:ets.lookup(table, :resource)) end

    [
      {:delete, row.(:set), &:ets.delete(&1, :resource)},
      {:delete_object, row.(:set), &:ets.delete_object(&1, object.(&1))},
      {:bag_delete_object, row.(:bag), &:ets.delete_object(&1, object.(&1))},
      {:ordered_set_delete, row.(:ordered_set), &:ets.delete(&1, :resource)},
      {:delete_all_objects, row.(:set), &:ets.delete_all_objects/1},
      {:select_delete, row.(:set),
       &(1 = :ets.select_delete(&1, [{{:resource, :_}, [], [true]}]))},
      {:take, row.(:set), &:ets.take(&1, :resource)},
      {:overwrite, row.(:set), &:ets.insert(&1, {:resource, :plain})},
      {:table_delete, row.(:set), &:ets.delete/1},
      {:owner_exit, &ets_owner_with_gc_counted/0, &stop_ets_owner/1}
    ]
  end

  # Whether the row `setup` made keeps its resource until `release` runs, and
  # then lets go of it exactly once.
  defp ets_releases?(setup, release) do
    base = Native.gc_counted_destroyed()
    held = setup.()
    true = :erlang.garbage_collect()
    kept = kept?(base)
    _ = release.(held)
    true = :erlang.garbage_collect()
    {kept, released_once?(base + 1)}
  end

  defp ets_owner_with_gc_counted do
    caller = self()

    owner =
      spawn(fn ->
        insert_gc_counted(:ets.new(:ported_nif_gc_counted, [:set, :public]))
        send(caller, {:ets_owner_ready, self()})

        receive do
          :stop -> :ok
        end
      end)

    receive do
      {:ets_owner_ready, ^owner} -> owner
    after
      5_000 -> raise "ETS owner did not start"
    end
  end

  defp stop_ets_owner(owner) do
    monitor = Process.monitor(owner)
    send(owner, :stop)

    receive do
      {:DOWN, ^monitor, :process, ^owner, :normal} -> :ok
    after
      5_000 -> raise "ETS owner did not exit"
    end
  end

  defp drop_gc_counted do
    _ = Native.gc_counted_new()
    :ok
  end

  defp send_gc_counted(pid) do
    send(pid, {:gc_counted, Native.gc_counted_new()})
    :ok
  end

  defp insert_gc_counted(table) do
    true = :ets.insert(table, {:resource, Native.gc_counted_new()})
    table
  end

  defp put_gc_counted do
    :persistent_term.put({__MODULE__, :gc_counted}, Native.gc_counted_new())
  end

  # Destructors run asynchronously after the last reference goes, so a held
  # resource is checked after a settling delay: the count must not move.
  defp kept?(destroyed_so_far) do
    Process.sleep(100)
    Native.gc_counted_destroyed() == destroyed_so_far
  end

  defp released_once?(expected) do
    if await_gc_counted(expected, System.monotonic_time(:millisecond) + 5_000) do
      Process.sleep(50)
      Native.gc_counted_destroyed() == expected
    else
      false
    end
  end

  defp await_gc_counted(expected, deadline) do
    cond do
      Native.gc_counted_destroyed() >= expected ->
        true

      System.monotonic_time(:millisecond) > deadline ->
        false

      true ->
        Process.sleep(5)
        await_gc_counted(expected, deadline)
    end
  end

  @doc false
  def rustler_stateful_resource_probe do
    caller = self()

    {holder, holder_monitor} =
      spawn_monitor(fn ->
        watched_buffer_holder(caller)
      end)

    {target, initial} =
      receive do
        {:watched_buffer_ready, ^holder, target, initial} -> {target, initial}
      after
        5_000 -> raise "watched buffer did not start"
      end

    target_monitor = Process.monitor(target)
    send(target, :stop)

    true =
      receive do
        {:DOWN, ^target_monitor, :process, ^target, :normal} -> true
      after
        5_000 -> raise "watched buffer target did not stop"
      end

    down =
      receive do
        {:watched_buffer_down, reported_pid, matched, value, count, scheduler_thread,
         resource_etf_ok} ->
          {reported_pid == target, matched, value, count, scheduler_thread, resource_etf_ok}
      after
        5_000 -> raise "watched buffer down callback did not complete"
      end

    send(holder, :down_observed)

    report =
      receive do
        {:watched_buffer_report, ^holder, report} -> report
      after
        5_000 -> raise "watched buffer holder did not report"
      end

    holder_down =
      receive do
        {:DOWN, ^holder_monitor, :process, ^holder, :normal} -> true
      after
        5_000 -> raise "watched buffer holder did not stop"
      end

    closed =
      receive do
        {:watched_buffer_closed, value, count, scheduler_thread} ->
          {value, count, scheduler_thread}
      after
        5_000 -> raise "watched buffer destructor did not complete"
      end

    outcome = {initial, down, report, holder_down, closed}

    {
      {{15, 0, true}, true, 120, true, true},
      {true, true, 15, 1, true, true},
      {{15, 1, false}, {true, true, false}, {15, 1, false}, true},
      true,
      {15, 1, true}
    } = outcome

    outcome
  end

  defp watched_buffer_holder(caller) do
    target =
      spawn_link(fn ->
        receive do
          :stop -> :ok
        end
      end)

    {binary, initial} = open_watched_buffer(caller, target)
    original_size = :binary.referenced_byte_size(binary)

    send(caller, {:watched_buffer_ready, self(), target, initial})

    receive do
      :down_observed -> :ok
    after
      5_000 -> raise "watched buffer down callback was not acknowledged"
    end

    after_down = Native.watched_buffer_snapshot(binary)

    cancelled_target =
      spawn_link(fn ->
        receive do
          :stop -> :ok
        end
      end)

    cancelled_monitor = Process.monitor(cancelled_target)
    watched = Native.watched_buffer_watch(binary, cancelled_target)
    cancelled = Native.watched_buffer_cancel(binary)
    cancelled_again = Native.watched_buffer_cancel(binary)
    send(cancelled_target, :stop)

    receive do
      {:DOWN, ^cancelled_monitor, :process, ^cancelled_target, :normal} -> :ok
    after
      5_000 -> raise "cancelled watched-buffer target did not stop"
    end

    report = {
      after_down,
      {watched, cancelled, cancelled_again},
      Native.watched_buffer_snapshot(binary),
      watched_buffer_size_matches?(binary) and
        :binary.referenced_byte_size(binary) == original_size
    }

    send(caller, {:watched_buffer_report, self(), report})
  end

  defp open_watched_buffer(receiver, target) do
    payload = :binary.copy("watched-buffer:", 8)
    resource = Native.watched_buffer_unwatched(receiver, 10, payload)
    {10, 0, false} = Native.watched_buffer_snapshot(resource)
    unwatched_binary = Native.watched_buffer_bytes(resource)
    unwatched_size_ok = watched_buffer_size_matches?(unwatched_binary)
    true = Native.watched_buffer_watch(resource, target)
    15 = Native.watched_buffer_add(resource, 5)
    binary = Native.watched_buffer_bytes(resource)

    {
      binary,
      {
        Native.watched_buffer_snapshot(binary),
        binary == payload,
        byte_size(binary),
        watched_buffer_size_matches?(binary),
        unwatched_size_ok and
          :binary.referenced_byte_size(unwatched_binary) == :binary.referenced_byte_size(binary)
      }
    }
  end

  defp watched_buffer_size_matches?(binary) do
    {userdata, alignment, trailer} = Native.watched_buffer_allocation_geometry()
    size = :binary.referenced_byte_size(binary)
    userdata > 0 and alignment >= 0 and trailer >= 0 and size > 0
  end

  @doc false
  def rustler_dirty_vm_probe do
    external_fun = &Native.dirty_vm_values/4

    calls = [
      dirty_vm_call(:direct, fn nested, safe, trusted, serde ->
        Native.dirty_vm_values(nested, safe, trusted, serde)
      end),
      dirty_vm_call(:external_fun, fn nested, safe, trusted, serde ->
        external_fun.(nested, safe, trusted, serde)
      end),
      dirty_vm_call(:apply2, fn nested, safe, trusted, serde ->
        apply(external_fun, [nested, safe, trusted, serde])
      end),
      dirty_vm_call(:apply3, fn nested, safe, trusted, serde ->
        apply(Native, :dirty_vm_values, [nested, safe, trusted, serde])
      end)
    ]

    {normalized_calls, references} = Enum.unzip(calls)

    higher_order =
      :maps.update_with(:value, &Native.dirty_vm_error/1, %{value: 1})

    %{value: :dirty_vm_atom_error} = higher_order

    errors =
      Enum.map(0..4, fn mode ->
        capture_error(fn -> Native.dirty_vm_error(mode) end)
      end)

    [
      {:error, :badarg},
      :dirty_vm_atom_error,
      {:error, :dirty_vm_raise_atom},
      {:error, 91},
      {:error, 92}
    ] = errors

    panic = capture_error(fn -> Native.dirty_vm_panic() end)
    {:error, :nif_panicked} = panic

    # A panic must unwind the call arena and its borrowed VM capability. The
    # next marked dispatch must reconstruct a fresh call-bounded view.
    {recovery, _reference} =
      dirty_vm_call(:after_panic, &Native.dirty_vm_values/4)

    references_are_unique = length(Enum.uniq(references)) == length(references)
    true = references_are_unique

    {normalized_calls, references_are_unique, higher_order, errors, panic, recovery}
  end

  defp dirty_vm_call(label, invoke) do
    name = "ported_nif_dirty_#{label}_7f43b691"
    nested_atoms = [{:outer, [:inner, label]}, nil]
    safe_etf = <<131, 119, 2, "ok">>
    trusted_etf = <<131, 119, byte_size(name), name::binary>>
    serde_mode = {:Named, Atom.to_string(label)}

    {{nested, safe, safe_used, trusted, trusted_used, trusted_is_safe_after, returned_mode},
     reference} = invoke.(nested_atoms, safe_etf, trusted_etf, serde_mode)

    normalized =
      {nested, safe, safe_used, Atom.to_string(trusted), trusted_used, trusted_is_safe_after,
       returned_mode, is_reference(reference)}

    expected =
      {nested_atoms, :ok, byte_size(safe_etf), name, byte_size(trusted_etf), true, serde_mode,
       true}

    ^expected = normalized
    {normalized, reference}
  end

  @doc false
  def rustler_serde_probe do
    # Ensure Rustler's existing-atom policy sees every enum tag. Unknown names
    # deliberately serialize as binaries instead of creating permanent atoms.
    _tags = [:Idle, :Named, :Pair, :Detail, :enabled]

    profile = %PortedNif.SerdeProfile{
      name: "Ada",
      scores: [3, 5, 8],
      labels: %{"left" => 1, "right" => 2},
      note: nil
    }

    echoed_profile = Native.serde_profile_echo(profile)

    echoed_modes =
      Enum.map(
        [:Idle, {:Named, "beam"}, {:Pair, 2, 3}, %{__struct__: :Detail, enabled: true}],
        &Native.serde_mode_echo/1
      )

    [idle, named, pair, %{__struct__: detail, enabled: enabled}] = echoed_modes

    nonfinite_f32 =
      Enum.map(0..2, fn which ->
        capture_error(fn -> Native.serde_nonfinite_f32(which) end)
      end)

    nonfinite_f64 =
      Enum.map(0..2, fn which ->
        capture_error(fn -> Native.serde_nonfinite_f64(which) end)
      end)

    [{:error, :badarg}, {:error, :badarg}, {:error, :badarg}] = nonfinite_f32

    [{:error, :nif_panicked}, {:error, :nif_panicked}, {:error, :nif_panicked}] =
      nonfinite_f64

    badarg_then_raise = capture_error(fn -> Native.serde_badarg_then_raise() end)
    {:error, :after_nonfinite} = badarg_then_raise

    # Normalize maps before the ETF comparison. C BEAM and DREAM may preserve
    # a different internal map order while exposing the same map semantics.
    {
      {echoed_profile.name, echoed_profile.scores, Enum.sort(echoed_profile.labels),
       echoed_profile.note},
      [idle, named, pair, {detail, enabled}],
      Native.serde_direct_probe("héllo"),
      {nonfinite_f32, nonfinite_f64, badarg_then_raise}
    }
  end

  @doc false
  def rustler_leaf_probe do
    ready = normalize_rustler_leaf(:ready)
    falsey = normalize_rustler_leaf(false)
    empty_list = normalize_rustler_leaf([])
    large_map = normalize_rustler_leaf(Map.new(1..33, &{&1, &1 * 10}))
    struct_edges = Native.rustler_elixir_struct_edges()
    evaluated_raw = Native.evaluated_atoms_report()
    {first_expression, second_expression, _, _} = evaluated_raw

    evaluated =
      {evaluated_raw,
       {:erlang.binary_to_existing_atom("first.expression") == first_expression,
        :erlang.binary_to_existing_atom("second.expression") == second_expression}}

    first_failure = capture_error(fn -> Native.invalid_atoms_attempt() end)
    second_failure = capture_error(fn -> Native.invalid_atoms_attempt() end)

    {
      ready,
      falsey,
      empty_list,
      large_map,
      struct_edges,
      evaluated,
      {first_failure, second_failure, Native.invalid_atoms_counts()}
    }
  end

  defp normalize_rustler_leaf(term) do
    {{builtins, ready_matches, truthy, structure, structure_name},
     {external, internal_repeat, hash_trait_matches, portable_hash}} =
      Native.rustler_leaf_helpers(term)

    {
      builtins,
      ready_matches,
      truthy,
      structure,
      structure_name,
      if(is_map(term),
        do: :erlang.binary_to_term(external) === term,
        else: external == :erlang.term_to_binary(term)
      ),
      internal_repeat,
      hash_trait_matches,
      portable_hash == :erlang.phash2(term)
    }
  end

  defp normalize_load_nif_error({:error, {reason, text}}), do: {reason, is_list(text)}
  defp normalize_load_nif_error(other), do: other

  @doc false
  def subbinary_representation_probe do
    parent = :binary.copy(<<0>>, 1024 * 1024)
    subbinary = Native.make_subbinary(parent, 123, 128)

    {
      byte_size(subbinary),
      :binary.referenced_byte_size(subbinary),
      subbinary |> :binary.copy() |> :binary.referenced_byte_size()
    }
  end

  @doc false
  def subbinary_threshold_probe do
    parent = :binary.copy(:erlang.list_to_binary(Enum.to_list(0..255)), 4096)

    thresholds =
      Enum.map([0, 1, 64, 65, 128], fn length ->
        subbinary = Native.make_subbinary(parent, 123, length)
        {length, byte_size(subbinary), :binary.referenced_byte_size(subbinary)}
      end)

    outer = Native.make_subbinary(parent, 123, 200)
    nested_large = Native.make_subbinary(outer, 10, 100)
    nested_small = Native.make_subbinary(outer, 10, 64)

    shifted = <<0::1, parent::binary>>
    <<_::1, unaligned::binary-size(200), _::bitstring>> = shifted
    unaligned_large = Native.make_subbinary(unaligned, 10, 100)
    unaligned_small = Native.make_subbinary(unaligned, 10, 64)

    {
      thresholds,
      {
        :binary.referenced_byte_size(outer),
        :binary.referenced_byte_size(nested_large),
        :binary.referenced_byte_size(nested_small)
      },
      {
        is_binary(unaligned),
        :binary.first(unaligned_large),
        :binary.last(unaligned_large),
        :binary.referenced_byte_size(unaligned),
        :binary.referenced_byte_size(unaligned_large),
        :binary.referenced_byte_size(unaligned_small),
        unaligned_large |> :binary.copy() |> :binary.referenced_byte_size()
      }
    }
  end

  def verify! do
    corpus = corpus()

    if corpus != @expected do
      raise "native corpus mismatch: #{inspect(corpus)}"
    end

    corpus
  end
end
