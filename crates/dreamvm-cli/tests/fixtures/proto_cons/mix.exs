defmodule ProtoCons.MixProject do
  use Mix.Project

  # A deliberately dependency-free mix project: the only purpose is to define a
  # project-local protocol (`ProtoCons.Summable`) so the protocol-consolidation
  # differential can assert that `mix`'s consolidation pass consolidates the
  # CURRENT project's own protocol -- not just protocols reachable through
  # dependency paths. Zero deps keeps the test hermetic (no hex cache).
  def project do
    [
      app: :proto_cons,
      version: "0.1.0",
      elixir: "~> 1.14",
      deps: []
    ]
  end

  def application, do: [extra_applications: [:logger]]
end
