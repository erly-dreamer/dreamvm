defmodule MixSingle.MixProject do
  use Mix.Project

  def project do
    [
      app: :mix_single,
      version: "0.1.0",
      elixir: "~> 1.14",
      deps: deps(),
    ]
  end

  defp deps do
    [
      {:phoenix, "~> 1.7"},
      {:jason, ">= 1.0.0 and < 2.0.0"},
      {:plug_cowboy, "~> 2.5", only: :prod},
      {:my_lib, path: "../my_lib"},
      {:gitdep, github: "example/gitdep"},
      {:gitdep_ref, git: "https://github.com/example/gitdep_ref.git", tag: "v1.2.3"},
      :ranch,
    ]
  end
end
