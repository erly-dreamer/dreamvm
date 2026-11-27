defmodule PortedNif.MixProject do
  use Mix.Project

  def project do
    [
      app: :ported_nif,
      version: "0.1.0",
      elixir: "~> 1.19",
      deps: []
    ]
  end

  def application do
    [extra_applications: [:logger]]
  end
end
