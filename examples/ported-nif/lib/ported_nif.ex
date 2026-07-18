defmodule PortedNif do
  @moduledoc """
  A small corpus shared by the Rustler and DREAM-native implementations.
  """

  alias PortedNif.Native

  @expected [
    checksum_empty: 0,
    checksum_bytes: 1_410,
    checksum_utf8: 4_307_530_107,
    noop: {},
    scaled: [6, 0, -8],
    tagged: {"héllo:7", 5},
    status_ready: :ready,
    status_custom: :"custom.status",
    echoed_atom: :pong,
    classify_neg: :negative,
    classify_pos: 8,
    heavy_sum: 10,
    dirty_fallible_ok: 9,
    dirty_fallible_atom: :dirty_zero,
    dirty_fallible_raise: {:error, :dirty_negative},
    consume_full_timeslice: true,
    dirty_consume_full_timeslice: false,
    big_double: 24_691_357_802_469_135_780_246_913_578,
    subrange_sum: 90,
    built_bytes: <<0, 1, 2, 3>>,
    pid_roundtrip: true,
    ref_roundtrip: true,
    term_roundtrip: {%{1 => [<<1, 2, 3>>, {:ok, 4}], 2 => []}, :tail},
    custom_codec: 42,
    custom_badarg: {:error, :badarg},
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
    term_panic: {:error, :nif_panicked}
  ]

  def corpus do
    ref = make_ref()

    [
      checksum_empty: Native.checksum(<<>>),
      checksum_bytes: Native.checksum(<<0, 1, 2, 255>>),
      checksum_utf8: Native.checksum("héllo"),
      noop: Native.noop(),
      scaled: Native.scale([-3, 0, 4], -2),
      tagged: Native.tag("héllo", 7),
      status_ready: Native.status(0),
      status_custom: Native.status(1),
      echoed_atom: Native.echo_atom(:pong),
      classify_neg: Native.classify(-5),
      classify_pos: Native.classify(4),
      heavy_sum: Native.heavy_sum([1, 2, 3, 4]),
      dirty_fallible_ok: Native.dirty_fallible(3),
      dirty_fallible_atom: Native.dirty_fallible(0),
      dirty_fallible_raise: capture_error(fn -> Native.dirty_fallible(-1) end),
      consume_full_timeslice: Native.consume_full_timeslice(),
      dirty_consume_full_timeslice: Native.dirty_consume_full_timeslice(),
      big_double: Native.big_double(12_345_678_901_234_567_890_123_456_789),
      subrange_sum: Native.subrange_sum(<<10, 20, 30, 40, 50>>, 1, 3),
      built_bytes: Native.build_bytes(4),
      pid_roundtrip: Native.echo_pid(self()) == self(),
      ref_roundtrip: Native.echo_ref(ref) == ref,
      term_roundtrip: Native.echo_term({%{1 => [<<1, 2, 3>>, {:ok, 4}], 2 => []}, :tail}),
      custom_codec: Native.custom_codec(41),
      custom_badarg: capture_error(fn -> Native.custom_codec(:not_an_integer) end),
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
        end)
    ]
  end

  defp capture_error(fun) do
    try do
      fun.()
    catch
      :error, reason -> {:error, reason}
    end
  end

  def verify! do
    corpus = corpus()

    if corpus != @expected do
      raise "native corpus mismatch: #{inspect(corpus)}"
    end

    corpus
  end
end
