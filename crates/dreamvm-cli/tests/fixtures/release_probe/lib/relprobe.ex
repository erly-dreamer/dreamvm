defmodule Relprobe do
  @moduledoc false

  # A released module function the boot probe calls to prove released-module
  # code is loadable and callable on the booted node.
  def ping, do: :pong

  # Reads the runtime-config value `Config.Provider` applies from
  # `config/runtime.exs`. Returns `:none` when no env was applied (the value
  # the probe would observe if Config.Provider never ran).
  def configured_greeting do
    Application.get_env(:relprobe, :greeting, :none)
  end
end
