defmodule MixProducerProbe do
  def probe do
    {:mix_producer_probe, MixProducerDependency.ready?()}
  end

  def full_probe do
    :ok = Application.load(:mix_producer_probe)
    {:ok, _started} = Application.ensure_all_started(:mix_producer_dependency)
    priv = :code.priv_dir(:mix_producer_probe)
    {:ok, message} = :file.read_file(priv ++ ~c"/message.txt")
    {:mix_producer_probe, message, MixProducerDependency.ready?()}
  end
end
