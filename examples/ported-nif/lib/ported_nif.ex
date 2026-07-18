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
    heavy_sum: 10
  ]

  def corpus do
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
      heavy_sum: Native.heavy_sum([1, 2, 3, 4])
    ]
  end

  def verify! do
    corpus = corpus()

    if corpus != @expected do
      raise "native corpus mismatch: #{inspect(corpus)}"
    end

    corpus
  end
end
