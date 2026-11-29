defmodule Fulfillment.MixProject do
  use Mix.Project

  def project do
    [app: :fulfillment, version: "0.1.0", elixir: "~> 1.20", deps: []]
  end

  def application do
    [mod: {Fulfillment.Application, []}]
  end
end
