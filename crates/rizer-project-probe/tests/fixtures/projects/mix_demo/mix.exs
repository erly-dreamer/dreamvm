defmodule MixDemo.MixProject do
  use Mix.Project
  def project do
    [app: :mix_demo, version: "0.1.0", deps: deps()]
  end
  defp deps do
    [{:jason, "~> 1.4"}, {:plug, "~> 1.16"}]
  end
end
