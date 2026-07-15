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
    tagged: {"héllo:7", 5}
  ]

  def corpus do
    [
      checksum_empty: Native.checksum(<<>>),
      checksum_bytes: Native.checksum(<<0, 1, 2, 255>>),
      checksum_utf8: Native.checksum("héllo"),
      noop: Native.noop(),
      scaled: Native.scale([-3, 0, 4], -2),
      tagged: Native.tag("héllo", 7)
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
