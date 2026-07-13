defmodule MixProducerProbe do
  def probe do
    {:mix_producer_probe, is_list(:telemetry.module_info(:exports))}
  end

  # Known-issue reproducer: each operation succeeds from Erlang eval, but this
  # combined Elixir execution path currently stalls when the module is loaded
  # from an embedded application archive. See the dedicated ignored regression.
  def full_probe do
    :ok = Application.load(:mix_producer_probe)
    {:ok, _started} = Application.ensure_all_started(:telemetry)
    priv = :code.priv_dir(:mix_producer_probe)
    {:ok, message} = :file.read_file(priv ++ ~c"/message.txt")
    {:mix_producer_probe, message, is_list(:telemetry.list_handlers([:dreamvm]))}
  end
end
