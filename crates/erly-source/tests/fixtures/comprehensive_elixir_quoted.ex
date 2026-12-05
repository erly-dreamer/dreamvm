defmodule ComprehensiveElixirQuoted do
  use GenServer
  use Supervisor, strategy: :one_for_one

  import Enum
  import Map, only: [get: 2]

  alias MyApp.{Repo, Schema}
  alias MyApp.Web.Endpoint
  alias MyApp.Utils, as: U

  require Logger
  require Integer

  # All six kind x visibility spellings (three kinds, each public and private)

  def public_function(x) do
    x + 1
  end

  defp private_function(x), do: x * 2

  defmacro my_macro(x) do
    quote do
      unquote(x) + 1
    end
  end

  defmacrop private_macro(x), do: x

  defguard is_positive(x) when x > 0

  defguardp is_negative(x) when x < 0

  # Default arguments (arity 2, syntactic)
  def with_default(a, b \\ 0), do: a + b

  # Multi-arg long-form
  def add(a, b) do
    a + b
  end

  # Nested defmodule
  defmodule Helper do
    use Agent

    def start(), do: Agent.start(fn -> %{} end)

    defp internal(), do: :ok
  end

  defmodule Types do
    defmacro type_macro(x), do: x

    defguard is_valid(x) when is_integer(x)
  end
end
