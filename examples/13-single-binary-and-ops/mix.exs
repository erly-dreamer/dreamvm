defmodule OpsDemo.MixProject do
  use Mix.Project

  def project do
    [
      app: :ops_demo,
      version: "0.1.0",
      elixir: "~> 1.20",
      start_permanent: Mix.env() == :prod,
      deps: []
    ]
  end

  # `OpsDemo.Application` starts the Rust token vault and registers the
  # session grain when the application starts.
  def application do
    [mod: {OpsDemo.Application, []}, extra_applications: [:logger]]
  end
end
