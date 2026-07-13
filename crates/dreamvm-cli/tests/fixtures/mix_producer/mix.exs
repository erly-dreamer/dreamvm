defmodule MixProducerProbe.MixProject do
  use Mix.Project

  def project do
    [
      app: :mix_producer_probe,
      version: "1.0.0",
      elixir: ">= 1.20.0-rc.0",
      start_permanent: true,
      deps: [{:mix_producer_dependency, path: "dependency"}]
    ]
  end

  def application do
    [extra_applications: [:logger, :mix_producer_dependency]]
  end
end
